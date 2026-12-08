use super::{errors, gcloud};
use crate::model::{Action, Instance};
use anyhow::{Result, bail};
use std::{
    io::{BufRead, BufReader, Write},
    process::Stdio,
};

/// Lines worth showing live (ssh/remote warnings); gcloud's own errors are held back and summarized.
fn live(l: &str) -> bool {
    let t = l.trim_start();
    !(t.starts_with("ERROR")
        || t.starts_with("Traceback")
        || l.starts_with(char::is_whitespace)
        || errors::clean_line(l).is_empty()
        || t.contains("NumPy")
        || t.contains("numpy"))
}

/// Run `a` against VM `i` in `project` through `gcloud compute ssh`, interactively.
///
/// Side effects: spawns gcloud with inherited stdin; stderr is tee'd (ssh-level warnings live,
/// gcloud errors summarized via [`errors`] on failure, printed to stderr).
///
/// Returns `Ok(code)`, the exit code to propagate (a friendly message is already printed).
///
/// # Errors
/// If gcloud is not installed or cannot be spawned.
pub fn run_action(a: Action, project: &str, i: &Instance) -> Result<i32> {
    match a {
        Action::Ssh | Action::SshIap => {
            let iap = a == Action::SshIap;
            let mut args = vec![
                "compute",
                "ssh",
                &i.name,
                "--zone",
                &i.zone,
                "--project",
                project,
                "--quiet",
            ];
            if iap {
                args.push("--tunnel-through-iap");
            }
            let mut child = match gcloud::command(&args)
                .stdin(Stdio::inherit())
                .stderr(Stdio::piped())
                .spawn()
            {
                Ok(c) => c,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    let f = errors::friendly("gcloud: command not found");
                    bail!("{}\n  {}", f.title, f.hint)
                }
                Err(e) => bail!("could not start gcloud: {e}"),
            };

            // tee stderr: show ssh-level lines live, keep everything for a summary on failure
            let mut all = String::new();
            let mut held = String::new();
            let mut rd = BufReader::new(child.stderr.take().expect("piped"));
            let mut buf = Vec::new();
            while rd.read_until(b'\n', &mut buf).unwrap_or(0) > 0 {
                let l = String::from_utf8_lossy(&buf).into_owned();
                buf.clear();
                all.push_str(&l);
                if live(&l) {
                    let _ = std::io::stderr().write_all(errors::strip_controls(&l).as_bytes());
                } else {
                    held.push_str(&l);
                }
            }
            let code = child.wait()?.code().unwrap_or(1);
            if code == 0 {
                return Ok(0);
            }

            // 255 = ssh transport failure; other codes are the remote command's own status
            let f = errors::friendly(&all);
            if code == 255 || !held.trim().is_empty() {
                let extra: Vec<String> = if iap && all.contains("4033") {
                    vec![format!("Retry without IAP: gv ssh {}", i.name)]
                } else {
                    vec![]
                };
                eprint!("{}", errors::render(&f.title, &f.hint, &extra));
            }
            Ok(code)
        }
    }
}
