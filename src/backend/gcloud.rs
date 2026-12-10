use crate::backend::errors::friendly;
use crate::model::{GvError, Instance, Project};
use anyhow::Result;
use serde::Deserialize;
use std::{
    io::Read,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
}

/// `project` from the [core] section of a gcloud config file.
pub fn parse_config_project(text: &str) -> Option<String> {
    let mut in_core = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_core = line == "[core]";
        } else if in_core && let Some((k, v)) = line.split_once('=') {
            let v = v.trim();
            if k.trim() == "project" && !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// The active gcloud project, read straight from the gcloud config files (no process spawned;
/// honors `CLOUDSDK_CONFIG` and `CLOUDSDK_ACTIVE_CONFIG_NAME`). `None` if unset or not a valid id.
pub fn current_project() -> Option<String> {
    let dir = std::env::var_os("CLOUDSDK_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config/gcloud"));
    let name = std::env::var("CLOUDSDK_ACTIVE_CONFIG_NAME")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let s = std::fs::read_to_string(dir.join("active_config")).ok()?;
            Some(s.trim().to_string()).filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "default".into());
    parse_config_project(
        &std::fs::read_to_string(dir.join(format!("configurations/config_{name}"))).ok()?,
    )
    .filter(|p| name_ok(p))
}

/// Names safe to pass as gcloud argv (project ids, VM names, zones): `[a-z0-9][a-z0-9._-]*`, at most 128 bytes.
pub fn name_ok(s: &str) -> bool {
    s.len() <= 128
        && s.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
}

fn secret_path() -> PathBuf {
    home().join(".gcloud/secret")
}

/// `Some(true)` = trusted, `Some(false)` = exists but untrusted, `None` = absent.
fn secret_trusted() -> Option<bool> {
    let meta = std::fs::metadata(secret_path()).ok()?;
    Some(crate::backend::fsutil::private_file(
        &meta,
        crate::backend::fsutil::my_uid(),
    ))
}

/// One-line warning if `~/.gcloud/secret` exists but is being ignored. Print it before the TUI
/// starts (never while the alternate screen is up).
pub fn secret_file_warning() -> Option<String> {
    (secret_trusted() == Some(false)).then(|| {
        format!(
            "gv: ignoring {} (must be a regular file owned by you with mode 600)",
            secret_path().display()
        )
    })
}

/// KEY=VALUE lines of ~/.gcloud/secret (like `set -a; source`), only CLOUDSDK_/GOOGLE_ keys. Never printed.
///
/// # Security
/// The file is ignored (silently; see [`secret_file_warning`]) unless it is a regular file owned
/// by our real uid with no group/other permission bits (mode 600).
pub fn secret_env() -> Vec<(String, String)> {
    if secret_trusted() != Some(true) {
        return vec![];
    }
    let path = secret_path();
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let l = l.trim().strip_prefix("export ").unwrap_or(l.trim());
            let (k, v) = l.split_once('=')?;
            let v = v.trim();
            let v = ["\"", "'"]
                .iter()
                .find_map(|q| v.strip_prefix(q)?.strip_suffix(q))
                .unwrap_or(v);
            let k = k.trim();
            (k.starts_with("CLOUDSDK_") || k.starts_with("GOOGLE_"))
                .then(|| (k.to_string(), v.to_string()))
        })
        .collect()
}

/// ssh forwards LANG/LC_* (SendEnv); VMs often lack pt_BR, so bash spams setlocale warnings. A CLI -o can't clear it (config wins), so scrub the env.
pub fn scrub_locale(c: &mut Command) {
    for (k, _) in std::env::vars_os().filter(|(k, _)| k.to_string_lossy().starts_with("LC_")) {
        c.env_remove(k);
    }
    c.env("LANG", "C.UTF-8");
}

/// A `gcloud` [`Command`] with `args`, the secret env applied (from `~/.gcloud/secret`, mode 600 only), stdin closed
/// and the locale scrubbed. Args are passed as argv (no shell), but callers must still reject
/// option-looking user input. Spawning is up to the caller.
pub fn command(args: &[&str]) -> Command {
    let mut c = Command::new("gcloud");
    c.args(args).envs(secret_env()).stdin(Stdio::null());
    scrub_locale(&mut c);
    c
}

/// Most bytes read from each gcloud pipe.
const MAX_OUT: u64 = 32 << 20;

const TIMEOUT: Duration = Duration::from_secs(60);

fn gv_err(title: &str, hint: &str) -> anyhow::Error {
    GvError {
        title: title.into(),
        hint: hint.into(),
    }
    .into()
}

fn friendly_err(stderr: &str) -> anyhow::Error {
    let f = friendly(stderr);
    gv_err(&f.title, &f.hint)
}

/// Spawn failure -> friendly error (gcloud not installed gets its own message).
fn spawn_err(e: std::io::Error) -> anyhow::Error {
    if e.kind() == std::io::ErrorKind::NotFound {
        gv_err(
            "gcloud not found",
            "Install the Google Cloud CLI and make sure `gcloud` is in your PATH",
        )
    } else {
        gv_err("Could not run gcloud", &e.to_string())
    }
}

/// Drain a child pipe on a thread so a chatty gcloud can't deadlock on a full pipe.
fn drain(pipe: impl Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut b = Vec::new();
        let mut r = pipe.take(MAX_OUT);
        let _ = r.read_to_end(&mut b);
        let _ = std::io::copy(&mut r.into_inner(), &mut std::io::sink()); // keep draining so the child never blocks
        b
    })
}

/// Run a non-interactive gcloud: never prompts, killed after `timeout`. Returns (success, stdout, stderr).
fn run_capture(args: &[&str], timeout: Duration) -> Result<(bool, String, String)> {
    let mut c = command(args);
    c.env("CLOUDSDK_CORE_DISABLE_PROMPTS", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = c.spawn().map_err(spawn_err)?;
    let (ho, he) = (
        drain(child.stdout.take().unwrap()),
        drain(child.stderr.take().unwrap()),
    );
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(gv_err(
                "gcloud timed out",
                "No response from Google Cloud. Check your network/VPN and try again",
            ));
        }
        std::thread::sleep(Duration::from_millis(30));
    };
    let out = String::from_utf8_lossy(&ho.join().unwrap_or_default()).into_owned();
    let err = String::from_utf8_lossy(&he.join().unwrap_or_default()).into_owned();
    Ok((status.success(), out, err))
}

/// Run gcloud capturing stdout; failures become `GvError` (friendly title + hint).
pub fn run(args: &[&str]) -> Result<String> {
    let mut a = args.to_vec();
    a.push("--quiet");
    let (ok, out, err) = run_capture(&a, TIMEOUT)?;
    if !ok {
        return Err(friendly_err(&err));
    }
    Ok(out)
}

/// Check that gcloud has usable credentials.
///
/// # Errors
/// A [`GvError`] if not logged in. With `interactive` on a real terminal and an expired login,
/// it first runs `gcloud auth login` (spawns a process, may open a browser) and succeeds if that does.
pub fn ensure_auth(interactive: bool) -> Result<()> {
    let (ok, _, err) = run_capture(&["auth", "print-access-token", "--quiet"], TIMEOUT)?;
    if ok {
        return Ok(());
    }
    let tty = std::io::IsTerminal::is_terminal(&std::io::stdin());
    if may_login(interactive, tty, &err) {
        eprintln!("gv: gcloud login expired; opening login...");
        if command(&["auth", "login"])
            .status()
            .is_ok_and(|s| s.success())
        {
            return Ok(());
        }
    }
    Err(friendly_err(&err))
}

/// Whether `ensure_auth` may spawn `gcloud auth login`: only a caller that allows prompts, on a tty,
/// facing an auth error. Agent commands must never reauth interactively.
fn may_login(interactive: bool, tty: bool, err: &str) -> bool {
    interactive && tty && crate::backend::errors::is_auth(err)
}

/// Make `id` gcloud's active project (`gcloud config set project`; modifies gcloud's config).
///
/// # Errors
/// A [`GvError`] if gcloud fails.
pub fn set_project(id: &str) -> Result<()> {
    run(&["config", "set", "project", id]).map(|_| ())
}

#[derive(Deserialize)]
struct RawProject {
    #[serde(rename = "projectId")]
    id: String,
    #[serde(default)]
    name: String,
}

fn parse_list<T: serde::de::DeserializeOwned>(json: &str) -> Result<Vec<T>> {
    if json.trim().is_empty() {
        return Ok(vec![]); // gcloud prints nothing for empty results with some versions
    }
    serde_json::from_str(json).map_err(|_| {
        gv_err(
            "Unexpected response from gcloud",
            "Update the Google Cloud CLI (`gcloud components update`) and retry",
        )
    })
}

pub fn parse_projects(json: &str) -> Result<Vec<Project>> {
    let raw: Vec<RawProject> = parse_list(json)?;
    Ok(raw
        .into_iter()
        .map(|p| Project {
            name: if p.name.is_empty() {
                p.id.clone()
            } else {
                p.name
            },
            id: p.id,
        })
        .collect())
}

/// List projects via `gcloud projects list` (spawns gcloud, up to 60s).
///
/// # Errors
/// A [`GvError`] with a friendly title/hint on gcloud failure or unparseable output.
pub fn fetch_projects() -> Result<Vec<Project>> {
    parse_projects(&run(&["projects", "list", "--format=json"])?)
}

#[derive(Deserialize)]
struct Access {
    #[serde(rename = "natIP")]
    nat_ip: Option<String>,
}
#[derive(Deserialize)]
struct Nic {
    #[serde(rename = "networkIP")]
    network_ip: Option<String>,
    #[serde(rename = "accessConfigs", default)]
    access: Vec<Access>,
}
#[derive(Deserialize)]
struct RawInstance {
    name: String,
    #[serde(default)]
    zone: String,
    #[serde(default)]
    status: String,
    #[serde(rename = "machineType", default)]
    machine_type: String,
    #[serde(rename = "networkInterfaces", default)]
    nics: Vec<Nic>,
}

fn base(s: &str) -> String {
    s.rsplit('/').next().unwrap_or(s).to_string()
}

pub fn parse_instances(json: &str) -> Result<Vec<Instance>> {
    let raw: Vec<RawInstance> = parse_list(json)?;
    Ok(raw
        .into_iter()
        .map(|r| {
            let nic = r.nics.first();
            Instance {
                name: r.name,
                zone: base(&r.zone),
                status: r.status,
                ip: nic
                    .and_then(|n| n.access.first())
                    .and_then(|a| a.nat_ip.clone()),
                internal_ip: nic.and_then(|n| n.network_ip.clone()),
                machine_type: base(&r.machine_type),
            }
        })
        .collect())
}

/// List `project`'s VMs via `gcloud compute instances list` (spawns gcloud, up to 60s).
///
/// # Errors
/// A [`GvError`] with a friendly title/hint on gcloud failure or unparseable output.
pub fn fetch_instances(project: &str) -> Result<Vec<Instance>> {
    parse_instances(&run(&[
        "compute",
        "instances",
        "list",
        "--project",
        project,
        "--format=json",
    ])?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_only_when_interactive_on_a_tty() {
        let auth = "Reauthentication failed. cannot prompt during non-interactive execution.";
        assert!(may_login(true, true, auth));
        assert!(!may_login(false, true, auth)); // agent commands
        assert!(!may_login(true, false, auth)); // no terminal to log in on
        assert!(!may_login(true, true, "quota exceeded"));
    }

    #[test]
    fn config_parser() {
        let t = "[compute]\nproject = no\n\n[core]\naccount = a@b\nproject = my-project\n";
        assert_eq!(parse_config_project(t).as_deref(), Some("my-project"));
        assert_eq!(parse_config_project("[core]\naccount=x\n"), None);
        assert_eq!(parse_config_project("[other]\nproject=x\n"), None);
    }

    #[test]
    fn instances_json() {
        let j = r#"[{"name":"web","id":"123","zone":"https://x/zones/us-central1-a","status":"RUNNING",
          "machineType":"https://x/machineTypes/e2-medium",
          "networkInterfaces":[{"networkIP":"10.0.0.2","accessConfigs":[{"natIP":"203.0.113.4"}]}]},
          {"name":"b","zone":"z/eu-1","status":"TERMINATED","machineType":"m/n1","networkInterfaces":[{"networkIP":"10.0.0.3"}]}]"#;
        let v = parse_instances(j).unwrap();
        assert_eq!(
            v[0],
            Instance {
                name: "web".into(),
                zone: "us-central1-a".into(),
                status: "RUNNING".into(),
                ip: Some("203.0.113.4".into()),
                internal_ip: Some("10.0.0.2".into()),
                machine_type: "e2-medium".into()
            }
        );
        assert_eq!(v[1].ip, None);
        assert!(
            parse_instances("nope")
                .unwrap_err()
                .downcast_ref::<GvError>()
                .is_some()
        );
        assert!(parse_instances("  ").unwrap().is_empty());
        assert!(parse_instances("[]").unwrap().is_empty());
    }

    #[test]
    fn gcloud_missing_is_friendly() {
        let e = spawn_err(std::io::Error::from(std::io::ErrorKind::NotFound));
        assert_eq!(
            e.downcast_ref::<GvError>().unwrap().title,
            "gcloud not found"
        );
    }

    #[test]
    fn stderr_maps_to_gverror() {
        let e = friendly_err(
            "ERROR: (gcloud.compute.instances.list) Reauthentication failed. cannot prompt during non-interactive execution.\nTraceback (most recent call last):",
        );
        let g = e.downcast_ref::<GvError>().unwrap();
        assert!(!g.title.is_empty());
        assert!(!format!("{e:#}").contains("Traceback"));
    }

    #[test]
    fn projects_json() {
        let p = parse_projects(r#"[{"projectId":"p1","name":"One","x":1}]"#).unwrap();
        assert_eq!(
            p,
            vec![Project {
                id: "p1".into(),
                name: "One".into()
            }]
        );
    }

    #[test]
    fn names_are_validated() {
        for ok in ["my-proj.1", "web-1.a_b", "0x", "0a"] {
            assert!(name_ok(ok), "{ok}");
        }
        for bad in [
            "",
            "-x",
            ".x",
            "_x",
            "--project=x",
            "A",
            "a b",
            "a/b",
            "a:b",
            "a;b",
            "a\n",
            "a\u{e9}",
            "a\u{202e}",
        ] {
            assert!(!name_ok(bad), "{bad:?}");
        }
        assert!(name_ok(&"a".repeat(128)));
        assert!(!name_ok(&"a".repeat(129)));
    }
}
