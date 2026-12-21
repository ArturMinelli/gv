//! Allowlist for ssh argv that gv replays from the cache or runs straight from `gcloud --dry-run`.
//!
//! The shape is exactly what `gcloud compute ssh --dry-run` prints (direct or IAP); anything
//! else (`-F`, `-J`, `-o LocalCommand`, `StrictHostKeyChecking=no`, ...) is rejected.

use super::provider::Provider;

/// POSIX-shell-style word splitting: single quotes, double quotes (backslash escapes `"\$`` and itself), backslash.
pub fn split_shell(s: &str) -> Option<Vec<String>> {
    let (mut out, mut cur, mut inw) = (vec![], String::new(), false);
    let mut ch = s.chars();
    while let Some(c) = ch.next() {
        match c {
            c if c.is_whitespace() => {
                if inw {
                    out.push(std::mem::take(&mut cur));
                    inw = false;
                }
            }
            '\'' => {
                inw = true;
                loop {
                    match ch.next()? {
                        '\'' => break,
                        c => cur.push(c),
                    }
                }
            }
            '"' => {
                inw = true;
                loop {
                    match ch.next()? {
                        '"' => break,
                        '\\' => match ch.next()? {
                            c @ ('"' | '\\' | '$' | '`') => cur.push(c),
                            c => {
                                cur.push('\\');
                                cur.push(c);
                            }
                        },
                        c => cur.push(c),
                    }
                }
            }
            '\\' => {
                inw = true;
                cur.push(ch.next()?);
            }
            c => {
                inw = true;
                cur.push(c);
            }
        }
    }
    if inw {
        out.push(cur);
    }
    Some(out)
}

/// Seconds the ssh ControlMaster outlives the probe (used by the probe and the gcloud fallback flags).
pub const CONTROL_PERSIST: u32 = 60;

/// ssh ControlPath (dir is private to the user so the socket can't be hijacked); None = multiplexing off.
pub fn control_path() -> Option<String> {
    use std::os::unix::fs::DirBuilderExt;
    let uid = super::fsutil::my_uid();
    let dir = match std::env::var("XDG_RUNTIME_DIR") {
        Ok(d) if !d.is_empty() => format!("{d}/gv"),
        _ => format!("/tmp/gv-{}", std::env::var("USER").unwrap_or_default()),
    };
    let _ = std::fs::DirBuilder::new().mode(0o700).create(&dir);
    // no ControlPath if the dir isn't a real private dir of ours (just slower, no pre-warmed master)
    let own = std::fs::symlink_metadata(&dir).is_ok_and(|m| {
        use std::os::unix::fs::MetadataExt;
        m.is_dir() && m.mode() & 0o077 == 0 && m.uid() == uid
    });
    own.then(|| format!("{dir}/%C"))
}

const OPTS: [&str; 10] = [
    "CheckHostIP",
    "HashKnownHosts",
    "HostKeyAlias",
    "IdentitiesOnly",
    "IdentityFile",
    "StrictHostKeyChecking",
    "UserKnownHostsFile",
    "ProxyUseFdpass",
    "ServerAliveInterval",
    "ProxyCommand",
];
const META: [char; 9] = [';', '|', '&', '$', '`', '(', ')', '<', '>'];

pub(super) fn abs(s: &str) -> bool {
    s.starts_with('/') && !s.contains(META) && !s.contains(['\n', '\0'])
}

fn target_ok(s: &str) -> bool {
    let Some((u, h)) = s.split_once('@') else {
        return false;
    };
    let ok = |s: &str, extra: &[char]| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || ".-".contains(c) || extra.contains(&c))
    };
    ok(u, &['_']) && ok(h, &[':', '_'])
}

fn opt_ok(kv: &str, p: &dyn Provider) -> bool {
    let Some((k, v)) = kv.split_once(['=', ' ']) else {
        return false;
    };
    if !OPTS.contains(&k) || v.contains('\0') {
        return false;
    }
    match k {
        "StrictHostKeyChecking" => matches!(v, "yes" | "accept-new" | "ask"),
        "ProxyCommand" => {
            !v.contains(META)
                && !v.contains(['\n', '\0'])
                && split_shell(v).is_some_and(|w| p.proxy_ok(&w))
        }
        "IdentityFile" | "UserKnownHostsFile" => abs(v),
        _ => !v.contains(['\n']) && !v.contains(META),
    }
}

/// True if `v` is an ssh command line of the exact shape gcloud emits (see module docs).
pub fn argv_ok(v: &[String], p: &dyn Provider) -> bool {
    if v.len() < 2
        || v.len() > 128
        || !abs(&v[0])
        || !std::path::Path::new(&v[0])
            .file_name()
            .is_some_and(|n| n == "ssh")
        || v.iter().any(|a| a.len() > 1024)
        || !target_ok(&v[v.len() - 1])
    {
        return false;
    }
    let mut it = v[1..v.len() - 1].iter();
    while let Some(a) = it.next() {
        let ok = match a.as_str() {
            "-t" | "-T" => true,
            "-i" => it.next().is_some_and(|x| abs(x)),
            "-p" => it
                .next()
                .is_some_and(|x| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit())),
            "-l" => it.next().is_some_and(|x| target_ok(&format!("{x}@h"))),
            "-o" => it.next().is_some_and(|x| opt_ok(x, p)),
            s => s.strip_prefix("-o").is_some_and(|kv| opt_ok(kv, p)),
        };
        if !ok {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::gcloud::Gcp;

    fn v(s: &str) -> Vec<String> {
        split_shell(s).unwrap()
    }
    const BASE: &str = "/usr/bin/ssh -t -i /home/u/.ssh/google_compute_engine -o CheckHostIP=no -o HashKnownHosts=no -o HostKeyAlias=compute.1 -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile=/home/u/.ssh/google_compute_known_hosts";

    #[test]
    fn real_lines_pass() {
        assert!(argv_ok(&v(&format!("{BASE} u@203.0.113.7")), &Gcp));
        let iap = format!(
            "{BASE} -o \"ProxyCommand /usr/bin/python3 /opt/gcloud/lib/gcloud.py compute start-iap-tunnel web-1 %p --listen-on-stdin --project=p --zone=z --verbosity=warning\" -o ProxyUseFdpass=no u@compute.1"
        );
        assert!(argv_ok(&v(&iap), &Gcp));
        assert!(argv_ok(
            &v("/usr/bin/ssh -T -oStrictHostKeyChecking=accept-new -p 22 -l me me@h"),
            &Gcp
        ));
    }

    #[test]
    fn rejects() {
        let pc = |p: &str| format!("{BASE} -o \"ProxyCommand {p}\" u@h");
        for bad in [
            "ssh -t u@h".to_string(),
            "/usr/bin/scp -t u@h".into(),
            "/usr/bin/ssh".into(),
            format!("{BASE} -F /tmp/c u@h"),
            format!("{BASE} -J x u@h"),
            format!("{BASE} -S /tmp/s u@h"),
            format!("{BASE} -v u@h"),
            format!("{BASE} -o LocalCommand=id u@h"),
            format!("{BASE} -o PermitLocalCommand=yes u@h"),
            format!("{BASE} -o Include=/x u@h"),
            format!("{BASE} -o StrictHostKeyChecking=no u@h"),
            format!("{BASE} -oStrictHostKeyChecking=off u@h"),
            format!("{BASE} -i rel/key u@h"),
            format!("{BASE} -p 2x u@h"),
            format!("{BASE} -t"),
            format!("{BASE} -t -x"),
            format!("{BASE} u@h extra"),
            format!("{BASE} u@h;id"),
            format!("{BASE} -o HostKeyAlias=a;b u@h"),
            pc("sh -c id"),
            pc("/bin/sh compute start-iap-tunnel v %p; id"),
            pc("/usr/bin/python3 rel.py compute start-iap-tunnel v %p"),
            pc("/usr/bin/python3 /x/g.py compute start-iap-tunnel v %p `id`"),
            pc("/usr/bin/python3 /x/g.py compute start-iap-tunnel"),
        ] {
            assert!(!argv_ok(&v(&bad), &Gcp), "{bad}");
        }
        assert!(!argv_ok(&["/usr/bin/ssh".into(), "a\nb@h".into()], &Gcp));
    }

    struct Bare;

    impl Provider for Bare {
        fn id(&self) -> &'static str {
            "bare"
        }
        fn labels(&self) -> &'static crate::backend::Labels {
            unimplemented!()
        }
        fn start_hint(&self, _vm: &str, _zone: &str) -> String {
            unimplemented!()
        }
        fn proxy_ok(&self, _: &[String]) -> bool {
            false
        }
        fn projects(&self) -> anyhow::Result<Vec<crate::model::Project>> {
            unimplemented!()
        }
        fn instances(&self, _: &str) -> anyhow::Result<Vec<crate::model::Instance>> {
            unimplemented!()
        }
        fn current_project(&self) -> Option<String> {
            unimplemented!()
        }
        fn set_project(&self, _: &str) -> anyhow::Result<()> {
            unimplemented!()
        }
        fn ensure_auth(&self, _: bool) -> anyhow::Result<()> {
            unimplemented!()
        }
        fn friendly(&self, _: &str) -> crate::backend::errors::Friendly {
            unimplemented!()
        }
        fn is_auth(&self, _: &str) -> bool {
            unimplemented!()
        }
        fn name_ok(&self, _: &str) -> bool {
            unimplemented!()
        }
        fn ssh_resolve(
            &self,
            _: &str,
            _: &crate::model::Instance,
            _: bool,
            _: &std::sync::atomic::AtomicU32,
        ) -> Result<Option<Vec<String>>, String> {
            unimplemented!()
        }
        fn ssh_fallback(
            &self,
            _: &str,
            _: &crate::model::Instance,
            _: bool,
        ) -> std::process::Command {
            unimplemented!()
        }
        fn ssh_attach(
            &self,
            _: &str,
            _: &crate::model::Instance,
            _: bool,
        ) -> std::process::Command {
            unimplemented!()
        }
        fn ssh_warm(&self, _: &str, _: &crate::model::Instance, _: bool) -> std::process::Command {
            unimplemented!()
        }
        fn exec_cmd(&self, _: &str, _: &crate::model::Instance, _: &str) -> std::process::Command {
            unimplemented!()
        }
        fn cp_cmd(
            &self,
            _: &str,
            _: &crate::model::Instance,
            _: &str,
            _: &str,
        ) -> std::process::Command {
            unimplemented!()
        }
        fn tunnel_cmd(
            &self,
            _: &str,
            _: &crate::model::Instance,
            _: u16,
            _: u16,
            _: bool,
        ) -> std::process::Command {
            unimplemented!()
        }
        fn tunnel_marker(&self, _: u16, _: u16) -> String {
            unimplemented!()
        }
        fn classify(
            &self,
            _: &crate::model::Instance,
            _: bool,
            _: bool,
            _: Option<i32>,
            _: &str,
        ) -> Option<crate::tui::Banner> {
            unimplemented!()
        }
        fn final_error(&self, _: &str) -> bool {
            unimplemented!()
        }
        fn noise(&self) -> &'static [&'static str] {
            unimplemented!()
        }
    }

    #[test]
    fn provider_default_rejects_every_proxy() {
        let line = format!(
            r#"{BASE} -o "ProxyCommand /usr/bin/python3 /opt/gcloud/lib/gcloud.py compute start-iap-tunnel web-1 %p --listen-on-stdin" u@compute.1"#
        );
        assert!(argv_ok(&v(&line), &Gcp));
        assert!(!argv_ok(&v(&line), &Bare)); // default proxy_ok is fail-closed
        assert!(argv_ok(&v(&format!("{BASE} u@203.0.113.7")), &Bare));
    }
}
