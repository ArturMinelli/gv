//! Pure helpers around the ssh command line: ControlPath socket, argv rewrite, shell splitting, cache key.
//!
//! Must not spawn the connection itself (see `preflight` and `session`); `ssh_command` only builds a `Command`.
use crate::backend;
use crate::backend::CONTROL_PERSIST;
pub(super) use crate::backend::control_path;
use crate::model::{Action, Instance};
use std::process::Command;

/// Rewrite gcloud's ssh argv. `-o` options go first (ssh keeps the first value). probe: quiet master + `true`; else: attach, interactive.
pub(super) fn rewrite_ssh(argv: &[String], sock: Option<&str>, probe: bool) -> Vec<String> {
    let mut o: Vec<String> = vec![];
    if probe {
        o.extend(["-o", "BatchMode=yes", "-o", "ConnectTimeout=20"].map(String::from));
    }
    if let Some(sock) = sock {
        o.extend([
            "-o".into(),
            "ControlMaster=auto".into(),
            "-o".into(),
            format!("ControlPath={sock}"),
        ]);
        if probe {
            o.extend(["-o".into(), format!("ControlPersist={CONTROL_PERSIST}")]);
        }
    }
    let mut v = vec![argv[0].clone()];
    v.extend(o);
    v.extend(argv[1..].iter().map(|a| {
        if probe && a == "-t" {
            "-T".to_string()
        } else {
            a.clone()
        }
    }));
    if probe {
        v.push("true".into());
    }
    v
}

pub(in crate::tui) fn argv_key(a: Action, project: &str, i: &Instance) -> String {
    format!(
        "{project}|{}|{}|{}",
        i.name,
        i.zone,
        if a == Action::SshIap { "iap" } else { "ssh" }
    )
}

/// Direct ssh command with the same locale scrubbing gcloud gets (probe and handoff).
pub(in crate::tui) fn ssh_command(argv: &[String]) -> Command {
    let mut c = Command::new(&argv[0]);
    c.args(&argv[1..]);
    backend::scrub_locale(&mut c);
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::split_shell;
    use crate::tui::connect::testutil::vm;

    const IAP: &str = r#"/usr/bin/ssh -t -i /home/u/.ssh/k -o CheckHostIP=no -o StrictHostKeyChecking=yes -o "ProxyCommand /py/python3 /g/gcloud.py compute start-iap-tunnel vm %p --listen-on-stdin --project=p" -o ProxyUseFdpass=no u@compute.1"#;

    #[test]
    fn splits_shell() {
        let v = split_shell(IAP).unwrap();
        assert_eq!(v[0], "/usr/bin/ssh");
        assert_eq!(v[v.len() - 1], "u@compute.1");
        assert!(v.contains(&"ProxyCommand /py/python3 /g/gcloud.py compute start-iap-tunnel vm %p --listen-on-stdin --project=p".to_string()));
        assert_eq!(
            split_shell(r#"a 'b c' d\ e "f \"g\"" ''"#).unwrap(),
            ["a", "b c", "d e", "f \"g\"", ""]
        );
        assert!(split_shell("a 'b").is_none());
    }

    #[test]
    fn rewrites_argv() {
        let a = split_shell(IAP).unwrap();
        let p = rewrite_ssh(&a, Some("/s/%C"), true);
        assert_eq!(p[..3], ["/usr/bin/ssh", "-o", "BatchMode=yes"]);
        assert!(p.contains(&"-T".into()) && !p.contains(&"-t".into()));
        assert!(p.windows(2).any(|w| w == ["-o", "ControlPath=/s/%C"]));
        assert_eq!(p.last().unwrap(), "true");
        let first_o = p.iter().position(|x| x == "ControlPersist=60").unwrap();
        assert!(first_o < p.iter().position(|x| x == "CheckHostIP=no").unwrap());
        let h = rewrite_ssh(&a, Some("/s/%C"), false);
        assert!(
            h.contains(&"-t".into())
                && h.last().unwrap() == "u@compute.1"
                && !h.contains(&"BatchMode=yes".into())
        );
        assert_eq!(rewrite_ssh(&a, None, false), a);
    }

    #[test]
    fn locale_scrubbed_and_key() {
        let c = ssh_command(&["/usr/bin/ssh".into(), "h".into()]);
        let envs: Vec<_> = c.get_envs().collect();
        assert!(
            envs.iter()
                .any(|(k, v)| *k == "LANG" && *v == Some(std::ffi::OsStr::new("C.UTF-8")))
        );
        assert_eq!(argv_key(Action::SshIap, "p", &vm(None)), "p|web|z|iap");
    }
}
