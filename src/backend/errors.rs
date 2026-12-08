//! Turn raw gcloud stderr into a short title + actionable hint.

/// A classified failure: short `title` plus actionable `hint`.
#[derive(Debug, Clone, PartialEq)]
pub struct Friendly {
    /// One-line summary.
    pub title: String,
    /// Suggested fix; may be empty.
    pub hint: String,
}

/// Lowercase phrases gcloud prints when sign-in is needed; shared by [`friendly`] and [`is_auth`].
const SIGN_IN: [&str; 7] = [
    "reauthentication",
    "gcloud auth login",
    "no credentialed accounts",
    "do not currently have an active account",
    "invalid_grant",
    "token has been expired",
    "refresh token",
];

fn f(title: &str, hint: &str) -> Friendly {
    Friendly {
        title: title.into(),
        hint: hint.into(),
    }
}

/// True for lines that are Python traceback / numpy noise, not a message.
fn noise(l: &str) -> bool {
    let t = l.trim();
    t.is_empty()
        || l.starts_with(char::is_whitespace)
        || t.starts_with("Traceback")
        || t.starts_with("File \"")
        || t.contains("NumPy")
        || t.contains("numpy")
        || t.starts_with("A module that was compiled")
        || t.starts_with("If you are a user")
        || t.starts_with("Some module may need to")
        || t.starts_with("Updating project ssh metadata")
        || t.starts_with("Waiting for")
}

/// Replaces terminal control chars (ESC, BEL, ...) and invisible/bidi formatting chars
/// (zero-width, bidi overrides, line/paragraph separators, BOM) so remote text can't drive the
/// terminal or visually reorder what the user reads. Keeps \n and \t.
pub fn strip_controls(s: &str) -> String {
    s.chars()
        .map(|c| {
            let hidden = matches!(c, '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}');
            if (c.is_control() && c != '\n' && c != '\t') || hidden {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// Last meaningful (non-traceback) line, with a leading "ERROR: " dropped.
pub fn clean_line(stderr: &str) -> String {
    stderr
        .lines()
        .rfind(|l| !noise(l))
        .map(|l| {
            strip_controls(l)
                .trim()
                .trim_start_matches("ERROR:")
                .trim()
                .trim_start_matches("(gcloud.compute.ssh)")
                .trim()
                .to_string()
        })
        .unwrap_or_default()
}

/// Classify raw gcloud/ssh stderr into a [`Friendly`] message. Pure; unknown errors fall back
/// to the last meaningful line ([`clean_line`]).
pub fn friendly(stderr: &str) -> Friendly {
    let s = stderr.to_lowercase();
    let has = |ks: &[&str]| ks.iter().any(|k| s.contains(k));

    if has(&[
        "gcloud: command not found",
        "gcloud: not found",
        "no such file or directory (os error 2)",
    ]) {
        f(
            "gcloud isn't installed",
            "install the Google Cloud CLI: https://cloud.google.com/sdk/docs/install",
        )
    } else if has(&SIGN_IN) {
        f("Sign-in needed", "run `gcloud auth login`, then try again")
    } else if has(&["4033"]) {
        f(
            "IAP isn't authorized for this VM",
            "you need roles/iap.tunnelResourceAccessor on the project; if the VM has a public IP, direct ssh may work without IAP",
        )
    } else if has(&["4003", "failed to connect to backend"]) {
        f(
            "IAP couldn't reach the VM",
            "allow firewall ingress from 35.235.240.0/20 on tcp:22 and make sure the VM is running",
        )
    } else if has(&[
        "permission denied (publickey",
        "permission denied (public key",
    ]) {
        f(
            "SSH key was rejected",
            "your key isn't on the VM (OS Login or metadata); check roles/compute.osLogin",
        )
    } else if has(&[
        "connection timed out",
        "connection refused",
        "operation timed out",
    ]) {
        f(
            "Couldn't connect to the VM",
            "check that the VM is running, port 22 is open in the firewall and the IP is reachable, or try via IAP",
        )
    } else if has(&[
        "has not been used in project",
        "api has not been enabled",
        "it is disabled",
        "service_disabled",
    ]) {
        f(
            "A required Google Cloud API isn't enabled",
            "enable the Compute Engine API for this project with `gcloud services enable compute.googleapis.com`",
        )
    } else if has(&["quota", "rate limit exceeded", "resource_exhausted"]) {
        f(
            "Google Cloud quota exceeded",
            "wait a moment and retry, or request a quota increase",
        )
    } else if has(&[
        "could not resolve",
        "name or service not known",
        "network is unreachable",
        "temporary failure in name resolution",
        "failed to establish a new connection",
        "connection reset",
        "unable to reach",
    ]) {
        f(
            "Network unreachable",
            "check your internet or VPN connection and retry",
        )
    } else if has(&[
        "project not found",
        "was not found",
        "does not have permission",
        "403",
        "forbidden",
        "permission_denied",
        "not authorized to",
    ]) {
        f(
            "Project not found or no permission",
            "check the project id and that your account has access",
        )
    } else {
        let l = clean_line(stderr);
        f(
            if l.is_empty() {
                "Something went wrong"
            } else {
                &l
            },
            "run again; if it keeps failing, check your account with `gcloud auth list`",
        )
    }
}

/// Pretty, colored (tty only, honors NO_COLOR) failure block for the plain terminal.
///
/// # Security
/// `title`, `hint` and `extra` are passed through [`strip_controls`], so remote-controlled
/// text cannot inject terminal escape sequences.
pub fn render(title: &str, hint: &str, extra: &[String]) -> String {
    let c = std::io::IsTerminal::is_terminal(&std::io::stderr())
        && std::env::var_os("NO_COLOR").is_none();
    let p = |code: &str, t: &str| {
        if c {
            format!("\x1b[{code}m{t}\x1b[0m")
        } else {
            t.to_string()
        }
    };
    // strip before adding our own color escapes, which are control chars too
    let title = &strip_controls(title);
    let hint = &strip_controls(hint);
    let mut o = format!("\n  {} {}\n", p("1;31", "✕"), p("1", title));
    if !hint.is_empty() {
        o += &format!("    {} {}\n", p("36", "→"), hint);
    }
    for e in extra {
        o += &format!("    {} {}\n", p("36", "→"), strip_controls(e));
    }
    o
}

/// True when `e` matches gcloud's sign-in failure phrases, same list `friendly` uses.
pub fn is_auth(e: &str) -> bool {
    let e = e.to_lowercase();
    SIGN_IN.iter().any(|k| e.contains(k))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_controls_keeps_newline_and_tab() {
        assert_eq!(strip_controls("a\x1b[31mb\x07\tc\nd"), "a [31mb \tc\nd");
    }

    #[test]
    fn iap_4033() {
        let e = "ERROR: [0] Error during local connection to [stdin]: Error while connecting [4033: 'not authorized'].\nConnection closed by UNKNOWN port 65535";
        let r = friendly(e);
        assert!(r.title.contains("IAP") && r.hint.contains("iap.tunnelResourceAccessor"));
    }

    #[test]
    fn iap_4003() {
        assert!(
            friendly("Error while connecting [4003: 'failed to connect to backend'].")
                .hint
                .contains("35.235.240.0/20")
        );
    }

    #[test]
    fn publickey_beats_timeout() {
        assert!(
            friendly("user@203.0.113.4: Permission denied (publickey).")
                .title
                .contains("key")
        );
        assert!(
            friendly("ssh: connect to host 203.0.113.4 port 22: Connection timed out")
                .title
                .contains("connect")
        );
    }

    #[test]
    fn reauth() {
        let e = "ERROR: (gcloud.compute.ssh) There was a problem refreshing your current auth tokens: Reauthentication failed. cannot prompt during non-interactive execution.";
        assert!(friendly(e).hint.contains("gcloud auth login"));
    }

    #[test]
    fn traceback_stripped_unknown() {
        let e = "A module that was compiled using NumPy 1.x cannot be run in\nNumPy 2.0.2 as it may crash.\nTraceback (most recent call last):\n  File \"/x/y.py\", line 1, in <module>\n    import foo\nERROR: (gcloud.compute.ssh) boom happened";
        let r = friendly(e);
        assert_eq!(r.title, "boom happened");
    }

    #[test]
    fn api_and_project() {
        assert!(
            friendly(
                "Compute Engine API has not been used in project 123 before or it is disabled."
            )
            .title
            .contains("API")
        );
        assert!(
            friendly("ERROR: (gcloud.compute.ssh) The resource 'projects/x' was not found")
                .title
                .contains("Project")
        );
    }

    #[test]
    fn is_auth_is_specific() {
        assert!(is_auth(
            "Reauthentication failed. cannot prompt during non-interactive execution."
        ));
        assert!(is_auth(
            "ERROR: (gcloud.auth.print-access-token) You do not currently have an active account selected."
        ));
        assert!(is_auth(
            "Sign-in needed: run `gcloud auth login`, then try again"
        ));
        assert!(!is_auth("Error while connecting [4033: 'not authorized']"));
        assert!(!is_auth("ERROR: project 'auth-portal' was not found"));
        assert!(!is_auth("Invalid value for field 'token'"));
        let f = friendly("ERROR: something odd happened");
        assert!(!is_auth(&format!("{}: {}", f.title, f.hint)));
    }

    #[test]
    fn strips_bidi_and_zero_width() {
        assert_eq!(
            strip_controls("a\u{202E}b\u{200B}c\u{2066}d\u{FEFF}e\u{2028}f"),
            "a b c d e f"
        );
        assert_eq!(
            strip_controls("ok \u{4e2d}\u{6587}\n\t"),
            "ok \u{4e2d}\u{6587}\n\t"
        );
    }
}
