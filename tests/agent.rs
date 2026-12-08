//! End-to-end tests of the `gv` agent CLI against a fake `gcloud` shell script.
//!
//! Each test gets its own sandbox under the system temp dir (`gv-it-<pid>-<name>`), removed on drop.
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{Duration, Instant},
};

const LIST_JSON: &str = r#"[{"name":"web","zone":"https://x/zones/us-central1-a","status":"RUNNING","machineType":"https://x/machineTypes/e2-medium","networkInterfaces":[{"networkIP":"10.0.0.2","accessConfigs":[{"natIP":"203.0.113.4"}]}]}]"#;

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("gv-it-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for d in ["bin", "home", "cache", "cfg"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        set_mode(&root.join("cache"), 0o700);
        Sandbox { root }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    /// Write `bin/gcloud` as a `#!/bin/sh` script with `body` (a `case "$*"` dispatch).
    fn gcloud(&self, body: &str) {
        let p = self.path("bin/gcloud");
        fs::write(&p, format!("#!/bin/sh\n{body}")).unwrap();
        set_mode(&p, 0o755);
    }

    /// Default fake gcloud: good auth, one VM, projects from `$CLOUDSDK_FOO`, ssh starts a grandchild sleeper and records its pid.
    fn happy_gcloud(&self, auth: &str) -> String {
        format!(
            r#"case "$*" in
  "auth print-access-token"*) {auth} ;;
  "compute instances list"*) printf '%s\n' '{LIST_JSON}' ;;
  "projects list"*) printf '[{{"projectId":"%s","name":"%s"}}]\n' "${{CLOUDSDK_FOO:-none}}" "${{OTHER:-unset}}" ;;
  "compute ssh"*) sleep 30 & echo $! > {pid}; wait ;;
  *) echo "unexpected: $*" >&2; exit 9 ;;
esac
"#,
            pid = self.path("pid").display()
        )
    }

    /// `gv` with a cleared environment and only the variables the harness allows.
    fn gv(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_gv"));
        c.env_clear()
            .env("PATH", format!("{}/bin:/usr/bin:/bin", self.root.display()))
            .env("HOME", self.path("home"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .env("CLOUDSDK_CONFIG", self.path("cfg"))
            .stdin(std::process::Stdio::null())
            .args(args);
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.gv(args).output().expect("spawn gv")
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn set_mode(p: &Path, mode: u32) {
    fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap();
}

fn text(out: &[u8]) -> String {
    String::from_utf8_lossy(out).into_owned()
}

#[test]
fn list_prints_json() {
    let sb = Sandbox::new("list");
    let body = sb.happy_gcloud("echo tok");
    sb.gcloud(&body);

    let out = sb.run(&["list", "--project", "p1", "--refresh"]);
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", text(&out.stderr));
    let t = stdout.trim();
    assert!(
        t.starts_with('[') && t.ends_with(']'),
        "not a JSON array: {t}"
    );
    assert!(t.contains(r#""name":"web""#), "{t}");
    assert!(t.contains(r#""zone":"us-central1-a""#), "{t}");
    assert!(t.contains(r#""ip":"203.0.113.4""#), "{t}");
}

#[test]
fn auth_failure_is_exit_5() {
    let sb = Sandbox::new("auth");
    let body = sb.happy_gcloud(
        "echo 'ERROR: Reauthentication failed. cannot prompt during non-interactive execution.' >&2; exit 1",
    );
    sb.gcloud(&body);

    let out = sb.run(&["exec", "web", "--project", "p1", "--", "true"]);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(5), "stderr: {stderr}");
    assert!(stderr.contains(r#""error":"auth""#), "{stderr}");
}

#[test]
fn non_utf8_argument_is_exit_1_not_panic() {
    use std::os::unix::ffi::OsStrExt as _;
    let sb = Sandbox::new("utf8");
    sb.gcloud(&sb.happy_gcloud("echo tok"));

    let out = sb
        .gv(&["list"])
        .arg(std::ffi::OsStr::from_bytes(b"\xff"))
        .output()
        .unwrap();
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "stderr: {stderr}");
    assert!(stderr.contains("UTF-8"), "{stderr}");
}

#[test]
fn unknown_flag_is_usage_exit_2() {
    let sb = Sandbox::new("usage");
    sb.gcloud(&sb.happy_gcloud("echo tok"));

    let out = sb.run(&["list", "--bogus"]);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr: {stderr}");
    assert!(stderr.contains(r#""error":"usage""#), "{stderr}");
}

#[test]
fn exec_timeout_kills_process_group() {
    let sb = Sandbox::new("timeout");
    sb.gcloud(&sb.happy_gcloud("echo tok"));

    let start = Instant::now();
    let out = sb.run(&[
        "exec",
        "web",
        "--project",
        "p1",
        "--timeout",
        "1",
        "--",
        "true",
    ]);
    let elapsed = start.elapsed();
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "stderr: {stderr}");
    assert!(stderr.contains(r#""error":"timeout""#), "{stderr}");
    assert!(elapsed < Duration::from_secs(15), "took {elapsed:?}");

    // the fake ssh left a grandchild `sleep`; only a process-group kill can reap it
    let pid = fs::read_to_string(sb.path("pid")).expect("fake ssh did not run");
    let proc_dir = PathBuf::from(format!("/proc/{}", pid.trim()));
    let deadline = Instant::now() + Duration::from_secs(2);
    while proc_dir.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!proc_dir.exists(), "process {} still alive", pid.trim());
}

#[test]
fn secret_file_env_filtering() {
    let sb = Sandbox::new("secret");
    sb.gcloud(&sb.happy_gcloud("echo tok"));
    let dir = sb.path("home/.gcloud");
    fs::create_dir_all(&dir).unwrap();
    set_mode(&dir, 0o700);
    let secret = dir.join("secret");
    fs::write(&secret, "export CLOUDSDK_FOO=\"bar\"\nOTHER=leak\n").unwrap();
    set_mode(&secret, 0o600);

    let out = sb.run(&["projects", "--refresh"]);
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", text(&out.stderr));
    assert!(stdout.contains(r#""id":"bar""#), "{stdout}");
    assert!(
        stdout.contains(r#""name":"unset""#),
        "OTHER leaked: {stdout}"
    );

    // a group/world-readable secret file is untrusted and must be ignored entirely
    set_mode(&secret, 0o644);
    let out = sb.run(&["projects", "--refresh"]);
    let stdout = text(&out.stdout);
    assert!(
        stdout.contains(r#""id":"none""#) && !stdout.contains("bar"),
        "untrusted secret was used: {stdout}"
    );
}

#[test]
fn flag_not_applicable_to_command_is_usage() {
    let sb = Sandbox::new("notapplicable");
    sb.gcloud(&sb.happy_gcloud("echo tok"));

    let out = sb.run(&["list", "--timeout", "3"]);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr: {stderr}");
    assert!(stderr.contains(r#""error":"usage""#), "{stderr}");
}

#[test]
fn exec_without_command_is_usage() {
    let sb = Sandbox::new("nocmd");
    sb.gcloud(&sb.happy_gcloud("echo tok"));

    let out = sb.run(&["exec", "web", "--project", "p1"]);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr: {stderr}");
    assert!(stderr.contains(r#""error":"usage""#), "{stderr}");
}

#[test]
fn equals_form_matches_two_token_form() {
    let sb = Sandbox::new("equals");
    sb.gcloud(&sb.happy_gcloud("echo tok"));

    let out = sb.run(&["list", "--project=p1", "--refresh"]);
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", text(&out.stderr));
    let t = stdout.trim();
    assert!(
        t.starts_with('[') && t.ends_with(']'),
        "not a JSON array: {t}"
    );
    assert!(t.contains(r#""name":"web""#), "{t}");
}

#[test]
fn resolve_without_query_is_usage() {
    let sb = Sandbox::new("noquery");
    sb.gcloud(&sb.happy_gcloud("echo tok"));

    let out = sb.run(&["resolve"]);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr: {stderr}");
    assert!(stderr.contains(r#""error":"usage""#), "{stderr}");
    assert!(stderr.to_lowercase().contains("query"), "{stderr}");
}
