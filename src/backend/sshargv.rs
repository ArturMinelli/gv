//! Allowlist for ssh argv that gv replays from the cache or runs straight from `gcloud --dry-run`.
//!
//! The shape is exactly what `gcloud compute ssh --dry-run` prints (direct or IAP); anything
//! else (`-F`, `-J`, `-o LocalCommand`, `StrictHostKeyChecking=no`, ...) is rejected.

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

fn abs(s: &str) -> bool {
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

fn proxy_ok(v: &str) -> bool {
    if v.contains(META) || v.contains(['\n', '\0']) {
        return false;
    }
    let Some(w) = split_shell(v) else {
        return false;
    };
    // <abs exe> [<abs script>.py] compute start-iap-tunnel <name> %p ...
    let Some(k) = w.iter().position(|x| x == "compute") else {
        return false;
    };
    (k == 1 || (k == 2 && w[1].ends_with(".py") && abs(&w[1])))
        && abs(&w[0])
        && w.get(k + 1).is_some_and(|x| x == "start-iap-tunnel")
        && w.get(k + 2).is_some_and(|n| !n.starts_with('-'))
        && w.get(k + 3).is_some_and(|x| x == "%p")
}

fn opt_ok(kv: &str) -> bool {
    let Some((k, v)) = kv.split_once(['=', ' ']) else {
        return false;
    };
    if !OPTS.contains(&k) || v.contains('\0') {
        return false;
    }
    match k {
        "StrictHostKeyChecking" => matches!(v, "yes" | "accept-new" | "ask"),
        "ProxyCommand" => proxy_ok(v),
        "IdentityFile" | "UserKnownHostsFile" => abs(v),
        _ => !v.contains(['\n']) && !v.contains(META),
    }
}

/// True if `v` is an ssh command line of the exact shape gcloud emits (see module docs).
pub fn argv_ok(v: &[String]) -> bool {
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
            "-o" => it.next().is_some_and(|x| opt_ok(x)),
            s => s.strip_prefix("-o").is_some_and(opt_ok),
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

    fn v(s: &str) -> Vec<String> {
        split_shell(s).unwrap()
    }
    const BASE: &str = "/usr/bin/ssh -t -i /home/u/.ssh/google_compute_engine -o CheckHostIP=no -o HashKnownHosts=no -o HostKeyAlias=compute.1 -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile=/home/u/.ssh/google_compute_known_hosts";

    #[test]
    fn real_lines_pass() {
        assert!(argv_ok(&v(&format!("{BASE} u@203.0.113.7"))));
        let iap = format!(
            "{BASE} -o \"ProxyCommand /usr/bin/python3 /opt/gcloud/lib/gcloud.py compute start-iap-tunnel web-1 %p --listen-on-stdin --project=p --zone=z --verbosity=warning\" -o ProxyUseFdpass=no u@compute.1"
        );
        assert!(argv_ok(&v(&iap)));
        assert!(argv_ok(&v(
            "/usr/bin/ssh -T -oStrictHostKeyChecking=accept-new -p 22 -l me me@h"
        )));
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
            assert!(!argv_ok(&v(&bad)), "{bad}");
        }
        assert!(!argv_ok(&["/usr/bin/ssh".into(), "a\nb@h".into()]));
    }
}
