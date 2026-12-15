//! Maps a failed ssh/gcloud attempt (exit code + raw stderr) to a friendly `Banner` and a short detail block.
//!
//! Pure string classification: no I/O, no terminal. Add new known failures to `ssh_failure`.
use crate::backend;
use crate::model::{Action, Instance};
use crate::tui::app::Banner;

/// Turn a finished ssh into a friendly banner; None = the session itself was fine. The active
/// provider classifies the failure.
pub(super) fn ssh_failure(
    a: Action,
    i: &Instance,
    direct_ok: bool,
    code: Option<i32>,
    stderr: &str,
) -> Option<Banner> {
    let Ok(prov) = backend::provider::active() else {
        let f = backend::provider::friendly(stderr);
        return (code != Some(0)).then(|| Banner::new(f.title, f.hint));
    };
    prov.classify(i, a == Action::SshIap, direct_ok, code, stderr)
}

/// Banner for a failed connection attempt (raw stderr).
pub(in crate::tui) fn fail_banner(a: Action, i: &Instance, direct_ok: bool, err: &str) -> Banner {
    ssh_failure(a, i, direct_ok, Some(255), err).unwrap_or_else(|| {
        let f = backend::provider::friendly(err);
        Banner::new(f.title, f.hint)
    })
}

/// Last 3 informative stderr lines for the detail block: noise (tracebacks, python/gcloud chatter, URLs) dropped,
/// dotted exception prefixes stripped, control-stripped and capped.
pub(in crate::tui) fn tail_detail(err: &str) -> String {
    let noise = backend::provider::active().map_or(&[][..], |p| p.noise());
    let clean = backend::errors::strip_controls(err);
    let keep = |l: &&str| {
        let t = l.trim();
        let low = t.to_lowercase();
        !t.is_empty()
            && !l.starts_with("  ")
            && !t.starts_with("File \"")
            && !t.starts_with("Traceback")
            && !t.chars().all(|c| "^~ ".contains(c))
            && !t.trim_end_matches(':').eq_ignore_ascii_case("warning")
            && !noise.iter().any(|n| low.contains(n))
    };
    let lines: Vec<String> = clean
        .lines()
        .filter(keep)
        .map(|l| {
            let t = l.trim();
            match t.split_once(": ") {
                Some((pre, msg))
                    if !pre.contains(char::is_whitespace)
                        && (pre.contains('.')
                            || pre.ends_with("Error")
                            || pre.ends_with("Exception")) =>
                {
                    msg
                }
                _ => t,
            }
            .chars()
            .take(120)
            .collect()
        })
        .collect();
    lines[lines.len().saturating_sub(3)..].join("\n")
}

/// True when the stderr is too generic to classify (ssh swallowed the real cause).
pub(super) fn generic_failure(e: &str) -> bool {
    let vm = Instance {
        name: String::new(),
        zone: String::new(),
        status: String::new(),
        ip: None,
        internal_ip: None,
        machine_type: String::new(),
    };
    ssh_failure(Action::Ssh, &vm, false, Some(255), e)
        .is_some_and(|b| b.title.starts_with("Couldn't connect"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::connect::testutil::{NOISY, TRACE, vm};

    #[test]
    fn ssh_failures() {
        let v = vm(Some("192.0.2.1"));
        let iap = "ERROR: (gcloud.compute.start-iap-tunnel) Error while connecting [4033: 'not authorized'].";
        let b = ssh_failure(Action::SshIap, &v, true, Some(255), iap).unwrap();
        assert!(b.direct);
        assert!(
            !ssh_failure(Action::SshIap, &vm(None), true, Some(255), iap)
                .unwrap()
                .direct
        );
        assert!(ssh_failure(Action::Ssh, &v, true, Some(0), "").is_none());
        assert!(ssh_failure(Action::Ssh, &v, true, Some(1), "bye").is_none()); // remote shell exit code
        assert!(
            ssh_failure(Action::Ssh, &v, true, Some(255), "Connection timed out")
                .unwrap()
                .hint
                .contains("^t")
        );
    }

    #[test]
    fn detail_tail() {
        let e = format!(
            "\x1b[31mone\x1b[0m\n\n{}\n",
            (2..9).map(|n| n.to_string()).collect::<Vec<_>>().join("\n")
        );
        assert_eq!(tail_detail(&e).lines().count(), 3);
        assert_eq!(tail_detail(&"x".repeat(300)).len(), 120);
    }

    #[test]
    fn iap_traceback_classified() {
        let v = vm(Some("192.0.2.1"));
        let b = ssh_failure(Action::SshIap, &v, true, Some(255), TRACE).unwrap();
        assert_eq!(b.title, "IAP isn't authorized for this VM");
        assert!(b.direct);
        assert!(
            ssh_failure(Action::SshIap, &vm(None), true, Some(255), TRACE)
                .unwrap()
                .hint
                .contains("Tunnel User")
        );
        assert_eq!(
            tail_detail(TRACE),
            "Error while connecting [4033: 'not authorized']."
        );
        let t = |e| {
            ssh_failure(Action::Ssh, &v, true, Some(255), e)
                .unwrap()
                .title
        };
        assert!(t("Permission denied (publickey).").contains("key"));
        assert!(t("@@@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @@@").contains("Host key"));
        assert_eq!(
            t("Connection closed by UNKNOWN port 65535"),
            "Couldn't connect to web"
        );
    }

    #[test]
    fn noisy_detail_is_one_line() {
        assert_eq!(
            tail_detail(NOISY),
            "Error while connecting [4033: 'not authorized']."
        );
        assert_eq!(tail_detail("Connection closed by UNKNOWN port 1\n"), "");
    }
}
