//! Amazon Web Services: profile listing, EC2 instance listing and auth. The connect side is not
//! implemented yet; [`Provider::connect_ok`] gates it off.

use super::errors::{Friendly, clean_line, strip_controls};
use super::proc::{Cli, gv_err, run_capture, scrub_locale};
use super::provider::{Labels, Provider};
use crate::model::{GvError, Instance, Project};
use anyhow::Result;
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    process::{Command, Stdio},
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(60);

const CLI: Cli = Cli {
    bin: "aws",
    install: "Install the AWS CLI and make sure `aws` is in your PATH",
    cloud: "AWS",
};

/// Longest field read from the CLI output; AWS caps tags at 256 chars.
const MAX_FIELD: usize = 256;

/// Picks each instance's name and its state, IPs, AZ and type, as one JSON array.
const QUERY: &str = "Reservations[].Instances[].{n:Tags[?Key==`Name`]|[0].Value,id:InstanceId,az:Placement.AvailabilityZone,s:State.Name,ip:PublicIpAddress,pip:PrivateIpAddress,t:InstanceType}";

/// Lowercase phrases AWS prints when the SSO login or the credentials have expired.
const SSO_EXPIRED: [&str; 2] = [
    "token has expired and refresh failed",
    "the sso session associated with this profile has expired",
];

/// Lowercase phrases AWS prints when credentials are missing or rejected.
const AUTH: [&str; 6] = [
    "unable to locate credentials",
    "expiredtoken",
    "invalidclienttokenid",
    "invalidaccesskeyid",
    "signaturedoesnotmatch",
    "authfailure",
];

/// Amazon Web Services: every `aws` call, its error wording and its labels.
pub struct Aws;

static LABELS: Labels = Labels {
    cloud: "Amazon Web Services",
    cloud_abbr: "AWS",
    scope: "profile",
    scope_plural: "profiles",
    region_col: "AZ",
    auth_cmd: "aws sso login",
    transport: "SSM",
    transport_desc: "Connect without opening ssh to the internet",
    cli: "aws",
    transport_long: "Session Manager",
    install_url: "https://docs.aws.amazon.com/cli/latest/userguide/getting-started-install.html",
    set_scope_cmd: "export AWS_PROFILE=NAME",
};

impl Aws {
    /// Safe profile or instance name: `^[A-Za-z0-9][A-Za-z0-9._@+=,-]{0,127}$`. Being an allowlist,
    /// it rejects spaces, control and bidi chars, `/`, NUL and a leading `-`.
    pub fn name_ok(s: &str) -> bool {
        let b = s.as_bytes();
        (1..=128).contains(&b.len())
            && b[0].is_ascii_alphanumeric()
            && b.iter()
                .all(|c| c.is_ascii_alphanumeric() || b"._@+=,-".contains(c))
    }

    /// An `aws` [`Command`] with `args`, stdin closed, pager and auto-prompt off and the locale
    /// scrubbed. It never reads AWS credentials. Spawning is up to the caller.
    pub fn command(args: &[&str]) -> Command {
        let mut c = Command::new("aws");
        c.args(args)
            .env("AWS_PAGER", "")
            .env("AWS_CLI_AUTO_PROMPT", "off")
            .stdin(Stdio::null());
        scrub_locale(&mut c);
        c
    }
}

fn has(e: &str, ks: &[&str]) -> bool {
    let e = e.to_lowercase();
    ks.iter().any(|k| e.contains(k))
}

/// True when `e` says the SSO login expired (the only auth failure `gv` may log in for).
fn sso_expired(e: &str) -> bool {
    has(e, &SSO_EXPIRED)
}

/// Whether `ensure_auth` may spawn `aws sso login`: only a caller that allows prompts, on a tty,
/// facing an expired SSO session. Agent commands must never reauth interactively.
fn may_login(interactive: bool, tty: bool, err: &str) -> bool {
    interactive && tty && sso_expired(err)
}

fn f(title: &str, hint: &str) -> Friendly {
    Friendly {
        title: title.into(),
        hint: hint.into(),
    }
}

fn friendly_err(stderr: &str) -> anyhow::Error {
    let f = Aws.friendly(stderr);
    gv_err(&f.title, &f.hint)
}

/// Non-interactive `aws` call. Failures become `GvError` (friendly title + hint).
fn run(args: &[&str]) -> Result<String> {
    let (ok, out, err) = run_capture(Aws::command(args), TIMEOUT, &CLI)?;
    if !ok {
        return Err(friendly_err(&err));
    }
    Ok(out)
}

/// Profile names from `aws configure list-profiles`. Config-file input also works: `[profile x]`
/// and `[default]` headers give their names, and `[sso-session ..]`/`[services ..]` sections and
/// their key lines are dropped. Names that fail [`Aws::name_ok`] are dropped; duplicates keep the first.
pub fn parse_profiles(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut in_section = false;
    let mut out = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        let name = match line.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
            Some(h) => {
                in_section = true;
                let h = h.trim();
                if h.starts_with("sso-session") || h.starts_with("services") {
                    continue;
                }
                h.strip_prefix("profile ").unwrap_or(h).trim()
            }
            None if in_section => continue, // key = value line of a config section
            None => line,
        };
        if Aws::name_ok(name) && seen.insert(name) {
            out.push(name.to_string());
        }
    }
    out
}

/// Listed profiles, `id` == `name` == the profile name.
fn fetch_profiles() -> Result<Vec<Project>> {
    let out = run(&["configure", "list-profiles", "--no-cli-pager"])?;
    Ok(parse_profiles(&out)
        .into_iter()
        .map(|n| Project {
            id: n.clone(),
            name: n,
        })
        .collect())
}

#[derive(Deserialize)]
struct RawInstance {
    n: Option<String>,
    id: Option<String>,
    az: Option<String>,
    s: Option<String>,
    ip: Option<String>,
    pip: Option<String>,
    t: Option<String>,
}

/// Strips control and bidi chars from `s`, caps its length, and drops it when nothing is left.
fn tidy(s: Option<String>) -> Option<String> {
    let head: String = s?.chars().take(MAX_FIELD).collect();
    let clean = strip_controls(&head);
    let t = clean.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// Instances from the [`QUERY`] JSON. The name is the Name tag, else the instance id; a name shared
/// by several instances becomes `<name>-<id without i->`. Instances without a usable id are skipped.
pub fn parse_instances(json: &str) -> Result<Vec<Instance>> {
    if json.trim().is_empty() {
        return Ok(vec![]);
    }
    let raw: Vec<RawInstance> = serde_json::from_str(json).map_err(|_| {
        gv_err(
            "Unexpected response from AWS",
            "Update the AWS CLI (`aws --version`) and retry",
        )
    })?;
    let rows: Vec<(String, Option<String>, Instance)> = raw
        .into_iter()
        .filter_map(|r| {
            let id = tidy(r.id).filter(|id| Aws::name_ok(id))?;
            let tag = tidy(r.n).filter(|n| Aws::name_ok(n));
            let inst = Instance {
                name: tag.clone().unwrap_or_else(|| id.clone()),
                zone: tidy(r.az).unwrap_or_default(),
                status: tidy(r.s).unwrap_or_default().to_uppercase(),
                ip: tidy(r.ip),
                internal_ip: tidy(r.pip),
                machine_type: tidy(r.t).unwrap_or_default(),
            };
            Some((id, tag, inst))
        })
        .collect();
    let mut count: HashMap<&str, usize> = HashMap::new();
    for (_, tag, _) in &rows {
        if let Some(t) = tag {
            *count.entry(t.as_str()).or_default() += 1;
        }
    }
    let dup: HashSet<String> = count
        .into_iter()
        .filter(|(_, c)| *c > 1)
        .map(|(n, _)| n.to_string())
        .collect();
    Ok(rows
        .into_iter()
        .map(|(id, tag, mut i)| {
            if let Some(t) = tag.filter(|t| dup.contains(t)) {
                let named = format!("{t}-{}", id.trim_start_matches("i-"));
                if Aws::name_ok(&named) {
                    i.name = named;
                }
            }
            i
        })
        .collect())
}

/// Lists the EC2 instances of `project` (an AWS profile). Validates the name before spawning.
fn fetch_instances(project: &str) -> Result<Vec<Instance>> {
    if !Aws::name_ok(project) {
        return Err(gv_err(
            "Invalid profile name",
            "profile names use letters, digits and . _ @ + = , - and can't start with -",
        ));
    }
    parse_instances(&run(&[
        "ec2",
        "describe-instances",
        "--profile",
        project,
        "--output",
        "json",
        "--no-cli-pager",
        "--filters",
        "Name=instance-state-name,Values=pending,running,stopping,stopped,shutting-down",
        "--query",
        QUERY,
    ])?)
}

/// `AWS_PROFILE` when it is a safe name. Read from the environment only.
fn current_project() -> Option<String> {
    std::env::var("AWS_PROFILE")
        .ok()
        .filter(|p| Aws::name_ok(p))
}

/// Checks that `aws` has usable credentials for the current or last profile. With `interactive` on a
/// tty and an expired SSO session, it runs `aws sso login --profile P` first.
fn ensure_auth(interactive: bool) -> Result<()> {
    // same order the TUI uses to pick its project, so a login renews the profile being listed
    let profile = crate::backend::start_project();
    let mut args = vec!["sts", "get-caller-identity"];
    if let Some(p) = profile.as_deref() {
        args.extend(["--profile", p]);
    }
    args.extend(["--output", "json", "--no-cli-pager"]);
    let (ok, _, err) = run_capture(Aws::command(&args), TIMEOUT, &CLI)?;
    if ok {
        return Ok(());
    }
    let tty = std::io::IsTerminal::is_terminal(&std::io::stdin());
    if let Some(p) = profile.as_deref()
        && may_login(interactive, tty, &err)
    {
        eprintln!("gv: AWS SSO login expired; opening login...");
        if Aws::command(&["sso", "login", "--profile", p])
            .status()
            .is_ok_and(|s| s.success())
        {
            return Ok(());
        }
    }
    Err(friendly_err(&err))
}

/// Also matches the friendly `aws sso login` hint, so an error that was already classified still reads as auth.
fn is_auth(e: &str) -> bool {
    sso_expired(e) || has(e, &AUTH) || has(e, &["aws sso login"])
}

impl Provider for Aws {
    fn id(&self) -> &'static str {
        "aws"
    }

    fn labels(&self) -> &'static Labels {
        &LABELS
    }

    fn projects(&self) -> Result<Vec<Project>> {
        fetch_profiles()
    }

    fn instances(&self, project: &str) -> Result<Vec<Instance>> {
        fetch_instances(project)
    }

    fn current_project(&self) -> Option<String> {
        current_project()
    }

    /// No-op: gv keeps its last project in its own cache and never writes `~/.aws`.
    fn set_project(&self, _id: &str) -> Result<()> {
        Ok(())
    }

    fn ensure_auth(&self, interactive: bool) -> Result<()> {
        ensure_auth(interactive)
    }

    /// Classify raw `aws` stderr into a [`Friendly`] message. Pure; unknown errors fall back to the
    /// last meaningful line, with control chars stripped and the length capped.
    fn friendly(&self, stderr: &str) -> Friendly {
        if has(
            stderr,
            &[
                "aws: command not found",
                "aws: not found",
                "no such file or directory (os error 2)",
            ],
        ) {
            f(
                "aws isn't installed",
                "install the AWS CLI: https://docs.aws.amazon.com/cli/latest/userguide/getting-started-install.html",
            )
        } else if has(stderr, &["the config profile ("]) && has(stderr, &["could not be found"]) {
            f(
                "Profile not found",
                "run `aws configure list-profiles` to see the profiles you have",
            )
        } else if is_auth(stderr) {
            f(
                "Sign-in needed",
                "run `aws sso login`, or fix the credentials with `aws configure`",
            )
        } else if has(stderr, &["you must specify a region"]) {
            f(
                "No region set",
                "set a region in the profile or in AWS_REGION",
            )
        } else if has(stderr, &["unauthorizedoperation", "accessdenied"]) {
            f(
                "Permission denied",
                "the profile lacks ec2:DescribeInstances; check its IAM policy",
            )
        } else if has(stderr, &["requestlimitexceeded", "throttling"]) {
            f("AWS is rate limiting requests", "wait a moment and retry")
        } else if has(stderr, &["could not connect to the endpoint url"]) {
            f(
                "Network unreachable",
                "check your internet or VPN connection and retry",
            )
        } else {
            let l: String = clean_line(stderr).chars().take(200).collect();
            f(
                if l.is_empty() {
                    "Something went wrong"
                } else {
                    &l
                },
                "run again; if it keeps failing, check your account with `aws sts get-caller-identity`",
            )
        }
    }

    /// True when `e` says the user must sign in again (expired SSO or rejected credentials).
    fn is_auth(&self, e: &str) -> bool {
        is_auth(e)
    }

    fn name_ok(&self, s: &str) -> bool {
        Aws::name_ok(s)
    }

    fn connect_ok(&self) -> Result<(), GvError> {
        Err(GvError {
            title: "Connect not supported by AWS yet".into(),
            hint: "listing only: use gv list or the picker".into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::gcloud::Gcp;
    use crate::backend::proc::spawn_err;
    use std::ffi::OsStr;

    #[test]
    fn profiles_from_config_sections() {
        let t = "[default]\nregion = us-west-2\n\n[profile dev]\nsso_start_url = https://x.awsapps.com/start\n\
                 [sso-session corp]\nsso_region = us-east-1\n[services s1]\nendpoint_url = https://x\n[prod]\n";
        assert_eq!(parse_profiles(t), vec!["default", "dev", "prod"]);
    }

    #[test]
    fn profiles_from_list_output() {
        let t = "  dev  \n\n   \nprod\r\n# comment\n; other\ndev\n";
        assert_eq!(parse_profiles(t), vec!["dev", "prod"]);
    }

    #[test]
    fn profiles_empty_and_comments() {
        assert!(parse_profiles("").is_empty());
        assert!(parse_profiles("\n  \n# only\n; comments\n").is_empty());
    }

    #[test]
    fn profiles_odd_names_dropped() {
        let long = "a".repeat(129);
        let t = format!("-x\na b\n{long}\nok\nbad\u{1b}[31m\ndev\0x\n\u{202e}rtl\n");
        assert_eq!(parse_profiles(&t), vec!["ok"]);
    }

    #[test]
    fn profiles_dedupe_keeps_order() {
        assert_eq!(parse_profiles("b\na\nb\nc\na\n"), vec!["b", "a", "c"]);
    }

    #[test]
    fn profiles_never_leak_secrets() {
        let t = "[profile dev]\naws_access_key_id = AKIAEXAMPLE\naws_secret_access_key = secret123\n\
                 sso_start_url = https://example.awsapps.com/start\n";
        let names = parse_profiles(t);
        assert_eq!(names, vec!["dev"]);
        for n in &names {
            assert!(!n.contains("AKIA") && !n.contains("secret") && !n.contains("sso_start_url"));
        }
    }

    #[test]
    fn instances_full_struct() {
        let j = r#"[{"n":"web","id":"i-0abc","az":"us-west-2a","s":"running","ip":"34.1.2.3","pip":"10.0.0.5","t":"t3.nano"}]"#;
        assert_eq!(
            parse_instances(j).unwrap(),
            vec![Instance {
                name: "web".into(),
                zone: "us-west-2a".into(),
                status: "RUNNING".into(),
                ip: Some("34.1.2.3".into()),
                internal_ip: Some("10.0.0.5".into()),
                machine_type: "t3.nano".into(),
            }]
        );
    }

    #[test]
    fn instances_no_name_tag_uses_id() {
        let j = r#"[{"n":null,"id":"i-0abc","az":"us-west-2a","s":"stopped","ip":null,"pip":"10.0.0.5","t":"t3.nano"},
                    {"n":"","id":"i-0def","az":"us-west-2b","s":"running","ip":null,"pip":null,"t":"m5.large"}]"#;
        let v = parse_instances(j).unwrap();
        assert_eq!(v[0].name, "i-0abc");
        assert_eq!(v[1].name, "i-0def");
        assert_eq!(v[0].status, "STOPPED");
    }

    #[test]
    fn instances_duplicate_names_get_id_suffix() {
        let j = r#"[{"n":"web","id":"i-0abc","az":"a"},{"n":"web","id":"i-0def","az":"a"},{"n":"db","id":"i-0999","az":"a"}]"#;
        let v = parse_instances(j).unwrap();
        assert_eq!(v[0].name, "web-0abc");
        assert_eq!(v[1].name, "web-0def");
        assert_eq!(v[2].name, "db");
    }

    #[test]
    fn instances_null_ips_are_none_not_text() {
        let j = r#"[{"n":"a","id":"i-1","az":"z","ip":null,"pip":null,"t":"t"}]"#;
        let v = parse_instances(j).unwrap();
        assert_eq!(v[0].ip, None);
        assert_eq!(v[0].internal_ip, None);
    }

    #[test]
    fn instances_empty_and_bad_input() {
        assert!(parse_instances("").unwrap().is_empty());
        assert!(parse_instances("  \n").unwrap().is_empty());
        assert!(parse_instances("[]").unwrap().is_empty());
        let e = parse_instances("{not json").unwrap_err();
        assert!(e.downcast_ref::<GvError>().is_some());
        assert!(parse_instances("[1,2]").is_err());
    }

    #[test]
    fn instances_control_and_bidi_in_name_fall_back_to_id() {
        let j = r#"[{"n":"we\u001b[31mb","id":"i-1","az":"z"},{"n":"gn\u202ep","id":"i-2","az":"z"},{"n":"ok\u202e","id":"i-3","az":"z"}]"#;
        let v = parse_instances(j).unwrap();
        assert_eq!(v[0].name, "i-1");
        assert_eq!(v[1].name, "i-2");
        assert_eq!(v[2].name, "ok"); // trailing bidi char stripped
    }

    #[test]
    fn instances_huge_name_is_bounded() {
        let big = "x".repeat(100_000);
        let j = format!(r#"[{{"n":"{big}","id":"i-9","az":"z"}}]"#);
        let v = parse_instances(&j).unwrap();
        assert_eq!(v[0].name, "i-9");
    }

    #[test]
    fn instances_skip_missing_id() {
        let v = parse_instances(r#"[{"n":"x","id":null,"az":"z"}]"#).unwrap();
        assert!(v.is_empty());
    }

    #[test]
    fn friendly_table() {
        let cases = [
            (
                "The config profile (dev) could not be found",
                "Profile not found",
                false,
            ),
            (
                "Unable to locate credentials. You can configure credentials by running \"aws login\".",
                "Sign-in needed",
                true,
            ),
            (
                "Token has expired and refresh failed",
                "Sign-in needed",
                true,
            ),
            (
                "The SSO session associated with this profile has expired",
                "Sign-in needed",
                true,
            ),
            (
                "An error occurred (ExpiredToken) when calling the GetCallerIdentity operation",
                "Sign-in needed",
                true,
            ),
            (
                "An error occurred (InvalidClientTokenId) when calling",
                "Sign-in needed",
                true,
            ),
            (
                "An error occurred (InvalidAccessKeyId) when calling",
                "Sign-in needed",
                true,
            ),
            (
                "An error occurred (SignatureDoesNotMatch) when calling",
                "Sign-in needed",
                true,
            ),
            ("An error occurred (AuthFailure)", "Sign-in needed", true),
            ("You must specify a region.", "No region set", false),
            (
                "An error occurred (UnauthorizedOperation) when calling the DescribeInstances operation",
                "Permission denied",
                false,
            ),
            (
                "An error occurred (AccessDenied) when calling",
                "Permission denied",
                false,
            ),
            (
                "An error occurred (RequestLimitExceeded)",
                "AWS is rate limiting requests",
                false,
            ),
            (
                "An error occurred (Throttling)",
                "AWS is rate limiting requests",
                false,
            ),
            (
                "Could not connect to the endpoint URL: https://ec2.x",
                "Network unreachable",
                false,
            ),
        ];
        for (stderr, title, auth) in cases {
            let got = Aws.friendly(stderr);
            assert_eq!(got.title, title, "{stderr}");
            assert!(!got.hint.is_empty(), "{stderr}");
            assert_eq!(Aws.is_auth(stderr), auth, "{stderr}");
        }
    }

    #[test]
    fn friendly_profile_hint_and_permission_hint() {
        assert!(
            Aws.friendly("The config profile (x) could not be found")
                .hint
                .contains("list-profiles")
        );
        assert!(
            Aws.friendly("AccessDenied")
                .hint
                .contains("ec2:DescribeInstances")
        );
        assert!(
            Aws.friendly("You must specify a region")
                .hint
                .contains("AWS_REGION")
        );
    }

    #[test]
    fn friendly_fallback_strips_escapes_and_caps() {
        let f = Aws.friendly("boom \u{1b}[31mred\u{1b}[0m");
        assert!(!f.title.contains('\u{1b}'));
        let f = Aws.friendly(&"e".repeat(5000));
        assert_eq!(f.title.chars().count(), 200);
        assert_eq!(Aws.friendly("").title, "Something went wrong");
    }

    #[test]
    fn auth_is_specific() {
        assert!(!Aws.is_auth("quota"));
        assert!(!Aws.is_auth("AccessDenied"));
        assert!(!Aws.is_auth("Throttling"));
        assert!(!Aws.is_auth("The config profile (x) could not be found"));
    }

    #[test]
    fn name_ok_table() {
        for good in [
            "default",
            "Dev-1",
            "corp@acct",
            "my.prof_1",
            "a",
            &"a".repeat(128),
        ] {
            assert!(Aws::name_ok(good), "{good:?}");
        }
        for bad in [
            "",
            "-x",
            "--profile=x",
            "a\n",
            "a\0",
            "a;b",
            "$(x)",
            "a b",
            "a/b",
            &"a".repeat(129),
            "a\u{202e}",
            ".x",
        ] {
            assert!(!Aws::name_ok(bad), "{bad:?}");
        }
    }

    #[test]
    fn command_is_hardened() {
        let c = Aws::command(&["ec2", "describe-instances", "--profile", "dev"]);
        assert_eq!(c.get_program(), OsStr::new("aws"));
        let args: Vec<_> = c.get_args().collect();
        let k = args
            .iter()
            .position(|a| *a == OsStr::new("--profile"))
            .unwrap();
        assert_eq!(args[k + 1], OsStr::new("dev"));
        let env = |key: &str| {
            c.get_envs()
                .find(|(k, _)| *k == OsStr::new(key))
                .and_then(|(_, v)| v.map(|v| v.to_os_string()))
        };
        assert_eq!(env("AWS_PAGER"), Some("".into()));
        assert_eq!(env("AWS_CLI_AUTO_PROMPT"), Some("off".into()));
        assert_eq!(env("LANG"), Some("C.UTF-8".into()));
    }

    #[test]
    fn invalid_profile_never_spawns() {
        for bad in ["--x", "a\nb"] {
            let e = Aws.instances(bad).unwrap_err();
            let g = e.downcast_ref::<GvError>().unwrap();
            assert_eq!(g.title, "Invalid profile name");
        }
    }

    #[test]
    fn missing_binary_is_friendly() {
        let e = spawn_err(std::io::Error::from(std::io::ErrorKind::NotFound), &CLI);
        let g = e.downcast_ref::<GvError>().unwrap();
        assert_eq!(g.title, "aws not found");
        assert!(g.hint.contains("AWS CLI"));
    }

    #[test]
    fn may_login_truth_table() {
        let sso = "The SSO session associated with this profile has expired";
        assert!(may_login(true, true, sso));
        assert!(!may_login(false, true, sso)); // agent commands
        assert!(!may_login(true, false, sso)); // no terminal
        assert!(!may_login(true, true, "Unable to locate credentials"));
        assert!(!may_login(true, true, "quota exceeded"));
    }

    #[test]
    fn connect_is_gated_for_aws_only() {
        assert!(Aws.connect_ok().is_err());
        assert!(Gcp.connect_ok().is_ok());
    }
}
