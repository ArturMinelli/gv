//! End-to-end tests of the `gv` agent CLI with `GV_PROVIDER=aws`, against a fake `aws` shell script.
//! A fake `gcloud` writes a marker file and exits 99, so any gcloud call shows up as a failure.
//!
//! Each test gets its own sandbox under the system temp dir (`gv-aws-<pid>-<name>`), removed on drop.
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

/// Happy-path arms of the fake `aws`; a test puts its override arms in front of these.
const HAPPY: &str = r#"  "configure list-profiles"*) printf 'default\ndev\n' ;;
  "sts get-caller-identity"*) echo '{"Account":"1"}' ;;
  "ec2 describe-instances"*) echo '[{"n":"web","id":"i-0abc","az":"us-west-2a","s":"running","ip":"34.1.2.3","pip":"10.0.0.5","t":"t3.nano"}]' ;;"#;

const SSO_EXPIRED: &str = "The SSO session associated with this profile has expired or is otherwise invalid. To refresh this SSO session run aws sso login with the corresponding profile.";

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("gv-aws-{}-{name}", std::process::id()));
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

    /// Argv log of the fake `aws`: one arg per line, `--` after each call.
    fn log(&self) -> String {
        fs::read_to_string(self.path("aws.log")).unwrap_or_default()
    }

    /// Write `bin/aws`: logs its argv, then dispatches on `"$*"`. `arms` go first, then [`HAPPY`].
    fn aws(&self, arms: &str) {
        let body = format!(
            r#"#!/bin/sh
{{ printf '%s\n' "$@"; echo --; }} >> {log}
case "$*" in
{arms}
{HAPPY}
  *) echo "unexpected: $*" >&2; exit 9 ;;
esac
"#,
            log = self.path("aws.log").display()
        );
        self.write_bin("aws", &body);
    }

    /// Write `bin/gcloud`: any call leaves a marker and exits 99.
    fn gcloud(&self) {
        let body = format!(
            "#!/bin/sh\necho \"$*\" > {m}\nexit 99\n",
            m = self.marker().display()
        );
        self.write_bin("gcloud", &body);
    }

    fn marker(&self) -> PathBuf {
        self.path("gcloud-called")
    }

    fn write_bin(&self, name: &str, body: &str) {
        let p = self.path("bin").join(name);
        fs::write(&p, body).unwrap();
        set_mode(&p, 0o755);
    }

    /// `gv` with a cleared environment and only the variables the harness allows.
    fn gv(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_gv"));
        c.env_clear()
            .env("PATH", format!("{}/bin:/usr/bin:/bin", self.root.display()))
            .env("HOME", self.path("home"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .env("AWS_CONFIG_FILE", self.path("cfg/config"))
            .env("AWS_SHARED_CREDENTIALS_FILE", self.path("cfg/credentials"))
            .env("GV_PROVIDER", "aws")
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

/// The argv of every fake-`aws` call, each as its own list of args.
fn calls(log: &str) -> Vec<Vec<String>> {
    log.split("--\n")
        .map(|c| c.lines().map(str::to_string).collect::<Vec<_>>())
        .filter(|c| !c.is_empty())
        .collect()
}

#[test]
fn aws_list_ok() {
    let sb = Sandbox::new("list");
    sb.aws("");
    sb.gcloud();

    let out = sb.run(&["list", "--project", "dev", "--refresh"]);
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", text(&out.stderr));

    let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect("stdout is JSON");
    let vms = v.as_array().expect("JSON array");
    assert_eq!(vms.len(), 1, "{stdout}");
    let keys: Vec<&str> = {
        let mut k: Vec<&str> = vms[0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        k.sort_unstable();
        k
    };
    assert_eq!(
        keys,
        [
            "internal_ip",
            "ip",
            "machine_type",
            "name",
            "status",
            "zone"
        ]
    );
    assert_eq!(vms[0]["name"], "web");
    assert_eq!(vms[0]["ip"], "34.1.2.3");

    let log = sb.log();
    let ec2 = calls(&log)
        .into_iter()
        .find(|c| c.first().map(String::as_str) == Some("ec2"))
        .expect("ec2 call logged");
    assert!(
        ec2.windows(2).any(|w| w == ["--profile", "dev"]),
        "argv: {ec2:?}"
    );
    assert!(
        ec2.windows(2).any(|w| w == ["--output", "json"]),
        "argv: {ec2:?}"
    );
}

#[test]
fn aws_projects() {
    let sb = Sandbox::new("projects");
    sb.aws("");
    sb.gcloud();

    let out = sb.run(&["projects", "--refresh"]);
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", text(&out.stderr));
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect("stdout is JSON");
    let ids: Vec<&str> = v
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["default", "dev"], "{stdout}");
}

#[test]
fn aws_expired_sso_is_exit_5() {
    let sb = Sandbox::new("sso");
    sb.aws(&format!(
        r#"  "ec2 describe-instances"*) echo '{SSO_EXPIRED}' >&2; exit 255 ;;"#
    ));
    sb.gcloud();

    let out = sb.run(&["list", "--project", "dev", "--refresh"]);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(5), "stderr: {stderr}");
    assert!(stderr.contains("aws sso login"), "{stderr}");
    assert!(!stderr.to_lowercase().contains("gcloud"), "{stderr}");
    // agent mode never reauths: the login command must not have run
    assert!(
        !calls(&sb.log())
            .iter()
            .any(|c| c.iter().any(|a| a == "sso")),
        "aws sso login ran: {}",
        sb.log()
    );
}

#[test]
fn aws_no_credentials_is_exit_5() {
    let sb = Sandbox::new("creds");
    sb.aws(
        r#"  "ec2 describe-instances"*) echo 'Unable to locate credentials. You can configure credentials by running "aws login".' >&2; exit 255 ;;"#,
    );
    sb.gcloud();

    let out = sb.run(&["list", "--project", "dev", "--refresh"]);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(5), "stderr: {stderr}");
    assert!(!stderr.to_lowercase().contains("gcloud"), "{stderr}");
}

#[test]
fn aws_profile_not_found_is_not_auth() {
    let sb = Sandbox::new("noprofile");
    sb.aws(
        r#"  "ec2 describe-instances"*) echo 'The config profile (nope) could not be found' >&2; exit 255 ;;"#,
    );
    sb.gcloud();

    let out = sb.run(&["list", "--project", "nope", "--refresh"]);
    let stderr = text(&out.stderr);
    assert_ne!(out.status.code(), Some(5), "stderr: {stderr}");
    assert!(stderr.to_lowercase().contains("profile"), "{stderr}");
}

#[test]
fn aws_binary_missing() {
    let sb = Sandbox::new("missing");
    sb.gcloud();
    // no aws in the bin dir; PATH is narrowed so a system-wide aws cannot satisfy the test
    let out = sb
        .gv(&["list", "--project", "dev", "--refresh"])
        .env("PATH", sb.path("bin"))
        .output()
        .unwrap();
    let stderr = text(&out.stderr);
    assert_ne!(out.status.code(), Some(0), "stderr: {stderr}");
    assert!(stderr.contains("aws not found"), "{stderr}");
}

#[test]
fn aws_exec_cp_tunnel_are_gated() {
    let sb = Sandbox::new("gated");
    sb.aws("");
    sb.gcloud();

    let cases: [&[&str]; 3] = [
        &["exec", "web", "--project", "dev", "--", "true"],
        &["cp", "a.txt", "web:/tmp/a.txt", "--project", "dev"],
        &["tunnel", "web", "5433:5432", "--project", "dev"],
    ];
    for args in cases {
        let out = sb.run(args);
        let stderr = text(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{args:?} stderr: {stderr}");
        assert!(
            stderr.contains("not supported"),
            "{args:?} stderr: {stderr}"
        );
        assert!(!stderr.contains("panicked"), "{args:?} stderr: {stderr}");
    }
    // the gate runs before any resolve, so no VM lookup reached the aws CLI
    assert!(
        !calls(&sb.log())
            .iter()
            .any(|c| c.first().map(String::as_str) == Some("ec2")),
        "{}",
        sb.log()
    );
    assert!(!sb.marker().exists());
}

#[test]
fn aws_never_calls_gcloud() {
    let sb = Sandbox::new("nogcloud");
    sb.aws("");
    sb.gcloud();

    let list = sb.run(&["list", "--project", "dev", "--refresh"]);
    let projects = sb.run(&["projects", "--refresh"]);
    for out in [list, projects] {
        assert_eq!(out.status.code(), Some(0), "stderr: {}", text(&out.stderr));
        for s in [text(&out.stdout), text(&out.stderr)] {
            assert!(!s.contains("gcloud"), "{s}");
        }
    }
    assert!(!sb.marker().exists(), "gcloud was called");
}

#[test]
fn unknown_provider_is_rejected() {
    let sb = Sandbox::new("unknown");
    sb.aws("");
    sb.gcloud();

    let out = sb
        .gv(&["list", "--project", "dev", "--refresh"])
        .env("GV_PROVIDER", "nope")
        .output()
        .unwrap();
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr: {stderr}");
    assert!(stderr.contains(r#""error":"usage""#), "{stderr}");
    assert!(stderr.contains("unknown provider"), "{stderr}");
    assert!(!sb.marker().exists());
}

/// Saved choice enabled=[aws], active=aws (what the setup screen writes after unticking Google):
/// no command may touch `gcloud`, even though it is installed.
#[test]
fn gcp_disabled_in_setup_never_spawns_gcloud() {
    let sb = Sandbox::new("gcp-off");
    sb.aws("");
    sb.gcloud();
    let d = sb.path("cache/gv");
    fs::create_dir_all(&d).unwrap();
    set_mode(&d, 0o700);
    for (f, v) in [
        ("providers.json", r#"["aws"]"#),
        ("provider.json", r#""aws""#),
    ] {
        fs::write(d.join(f), v).unwrap();
        set_mode(&d.join(f), 0o600);
    }
    for args in [
        &["list"][..],
        &["projects"],
        &["refresh"],
        &["tunnel", "list"],
    ] {
        let out = sb.gv(args).env_remove("GV_PROVIDER").output().unwrap();
        assert!(
            !sb.marker().exists(),
            "{args:?} ran gcloud: {}",
            text(&out.stderr)
        );
    }
}

/// `gv refresh` reports an expired gcloud login; it never starts `gcloud auth login`.
#[test]
fn refresh_does_not_open_a_login() {
    let sb = Sandbox::new("no-login");
    sb.write_bin(
        "gcloud",
        &format!(
            "#!/bin/sh\necho \"$*\" >> {}\necho 'Reauthentication required' >&2\nexit 1\n",
            sb.path("gcloud.log").display()
        ),
    );
    let out = sb
        .gv(&["refresh"])
        .env("GV_PROVIDER", "gcp")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("gcloud auth login"),
        "{}",
        text(&out.stderr)
    );
    let log = fs::read_to_string(sb.path("gcloud.log")).unwrap_or_default();
    assert!(!log.contains("auth login"), "{log}");
}
