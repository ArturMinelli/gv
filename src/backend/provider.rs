//! The cloud behind gv. Each provider is a unit struct registered in [`all`]; [`active`] picks
//! one: the `GV_PROVIDER` env var, else the choice saved by `gv use` / `^g`, else the first
//! provider whose CLI is installed (`gcp` when none is).
use crate::backend::aws::Aws;
use crate::backend::errors::Friendly;
use crate::backend::gcloud::Gcp;
use crate::model::{GvError, Instance, Project, Usage};
use crate::tui::Banner;
use anyhow::Result;
use std::{process::Command, sync::atomic::AtomicU32};

/// Words the UI uses for a provider's concepts (`gcp`: project, ZONE, IAP, gcloud).
pub struct Labels {
    /// Cloud's full name, e.g. `Google Cloud`.
    pub cloud: &'static str,
    /// Cloud's short name, e.g. `GCP`.
    pub cloud_abbr: &'static str,
    /// Singular name of a listing scope, e.g. `project`.
    pub scope: &'static str,
    /// Plural of [`Labels::scope`].
    pub scope_plural: &'static str,
    /// Column header for an instance's location.
    pub region_col: &'static str,
    /// Command that signs the user in.
    pub auth_cmd: &'static str,
    /// Name of the alternate (proxied) ssh transport.
    pub transport: &'static str,
    /// One-line description of when to pick [`Labels::transport`].
    pub transport_desc: &'static str,
    /// Name of the provider's CLI.
    pub cli: &'static str,
    /// Full name of [`Labels::transport`], e.g. `Identity-Aware Proxy`.
    pub transport_long: &'static str,
    /// Where to install [`Labels::cli`].
    pub install_url: &'static str,
    /// Command that sets the default scope, e.g. `gcloud config set project ID`.
    pub set_scope_cmd: &'static str,
}

/// One cloud backend. Everything that talks to a cloud goes through this trait.
pub trait Provider: Sync {
    /// Stable id, also the `GV_PROVIDER` value and the cache subdirectory name.
    fn id(&self) -> &'static str;
    /// UI wording for this provider.
    fn labels(&self) -> &'static Labels;
    /// True when this provider's CLI is on `PATH` (what auto-detect looks at).
    fn installed(&self) -> bool {
        on_path(self.labels().cli)
    }
    /// Lists the projects the user can see.
    fn projects(&self) -> Result<Vec<Project>>;
    /// Lists the instances in `project`.
    fn instances(&self, project: &str) -> Result<Vec<Instance>>;
    /// The project the CLI is currently set to, if any.
    fn current_project(&self) -> Option<String>;
    /// Sets the CLI's current project to `id`.
    fn set_project(&self, id: &str) -> Result<()>;
    /// Makes sure the CLI is signed in, logging in on the tty when `interactive`.
    fn ensure_auth(&self, interactive: bool) -> Result<()>;
    /// Turns raw CLI stderr into a title and hint.
    fn friendly(&self, stderr: &str) -> Friendly;
    /// True when `stderr` says the user must sign in again.
    fn is_auth(&self, stderr: &str) -> bool;
    /// True when `s` is a safe project or instance name (never starts with `-`).
    fn name_ok(&self, s: &str) -> bool;
    /// Gate for the connect side: `Err` while the provider can only list. Connect call sites must check it first.
    fn connect_ok(&self) -> Result<(), GvError> {
        Ok(())
    }
    /// Asks the CLI for the ssh argv of VM `i` (`alt` = the proxied transport); Ok(None) = use the
    /// fallback flow. The result is not checked: the caller must run `argv_ok` before caching or running it.
    fn ssh_resolve(
        &self,
        _p: &str,
        _i: &Instance,
        _alt: bool,
        _pid: &AtomicU32,
    ) -> Result<Option<Vec<String>>, String> {
        Err(format!("not supported by {} yet", self.id()))
    }
    /// The CLI's interactive ssh command for VM `i`. Default is a no-op `false`: only reachable past [`Provider::connect_ok`].
    fn ssh_fallback(&self, _p: &str, _i: &Instance, _alt: bool) -> Command {
        Command::new("false")
    }
    /// [`Provider::ssh_fallback`] that attaches to the ssh master the preflight opened.
    fn ssh_attach(&self, _p: &str, _i: &Instance, _alt: bool) -> Command {
        Command::new("false")
    }
    /// [`Provider::ssh_fallback`] that opens the ssh master (non-interactive `true`).
    fn ssh_warm(&self, _p: &str, _i: &Instance, _alt: bool) -> Command {
        Command::new("false")
    }
    /// True when the ProxyCommand `words` is allowed. Fail-closed: a provider that declares nothing rejects all.
    fn proxy_ok(&self, _words: &[String]) -> bool {
        false
    }
    /// Runs `cmd` (one joined string) on VM `i` over non-interactive ssh. Default: no-op `false` (see [`Provider::ssh_fallback`]).
    fn exec_cmd(&self, _p: &str, _i: &Instance, _cmd: &str) -> Command {
        Command::new("false")
    }
    /// Copies `src` to `dst` (already fixed up by the caller; one side is `<vm>:<path>`). Default: no-op `false`.
    fn cp_cmd(&self, _p: &str, _i: &Instance, _src: &str, _dst: &str) -> Command {
        Command::new("false")
    }
    /// Shell command that starts the stopped VM `vm` in `zone`.
    fn start_hint(&self, _vm: &str, _zone: &str) -> String {
        String::new()
    }
    /// Forwards `local` to `remote` on VM `i`, staying in the foreground until killed. Default: no-op `false`.
    fn tunnel_cmd(
        &self,
        _p: &str,
        _i: &Instance,
        _local: u16,
        _remote: u16,
        _alt: bool,
    ) -> Command {
        Command::new("false")
    }
    /// The argument that identifies a forward's process; `is_alive` looks for it exactly.
    fn tunnel_marker(&self, _local: u16, _remote: u16) -> String {
        String::new()
    }
    /// Banner for a failed ssh session with exit `code`; None = not a failure.
    fn classify(
        &self,
        _i: &Instance,
        _alt: bool,
        _direct_ok: bool,
        _code: Option<i32>,
        _stderr: &str,
    ) -> Option<Banner> {
        None
    }
    /// True when `e` must not be retried with a fresh resolve.
    fn final_error(&self, _e: &str) -> bool {
        true
    }
    /// Stderr lines that `tail_detail` drops.
    fn noise(&self) -> &'static [&'static str] {
        &[]
    }
}

static ALL: &[&dyn Provider] = &[&Gcp, &Aws];

/// Every registered provider.
pub fn all() -> &'static [&'static dyn Provider] {
    ALL
}

/// The provider with this id, if registered.
pub fn get(id: &str) -> Option<&'static dyn Provider> {
    all().iter().copied().find(|p| p.id() == id)
}

/// True when an executable file named `bin` is in a `PATH` directory.
fn on_path(bin: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).any(|d| {
        std::fs::metadata(d.join(bin))
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

/// Providers whose CLI is installed, in registry order.
pub fn installed() -> Vec<&'static dyn Provider> {
    all().iter().copied().filter(|p| p.installed()).collect()
}

/// The provider `GV_PROVIDER` forces, if it is set.
pub fn forced() -> Option<String> {
    std::env::var("GV_PROVIDER").ok().filter(|s| !s.is_empty())
}

/// The clouds the user enabled (registry order), else the installed ones.
pub fn enabled() -> Vec<&'static dyn Provider> {
    match super::cache::saved_enabled() {
        Some(ids) => all()
            .iter()
            .copied()
            .filter(|p| ids.iter().any(|i| i == p.id()))
            .collect(),
        None => installed(),
    }
}

/// True on first run: nothing forced by env and no enabled set saved yet.
pub fn needs_setup() -> bool {
    forced().is_none() && super::cache::saved_enabled().is_none()
}

/// The provider to use: `GV_PROVIDER` (unknown id is a [`Usage`] error), else the saved choice if
/// still enabled, else the first enabled, else the first installed, else `gcp`.
pub fn active() -> Result<&'static dyn Provider> {
    if let Some(id) = forced() {
        return get(&id).ok_or_else(|| {
            let ids: Vec<_> = all().iter().map(|p| p.id()).collect();
            Usage(format!(
                "unknown provider {id:?} in GV_PROVIDER; valid: {}",
                ids.join(", ")
            ))
            .into()
        });
    }
    let on = enabled();
    Ok(super::cache::saved_provider()
        .and_then(|id| on.iter().copied().find(|p| p.id() == id))
        .or_else(|| on.first().copied())
        .or_else(|| installed().first().copied())
        .unwrap_or(all()[0]))
}

/// The provider a switch from the active one lands on: the next enabled one, wrapping.
pub fn next() -> Option<&'static dyn Provider> {
    let cur = current().id();
    let v = enabled();
    let at = v.iter().position(|p| p.id() == cur);
    v.get(at.map_or(0, |i| i + 1) % v.len().max(1))
        .copied()
        .filter(|p| p.id() != cur)
}

/// Persists the enabled set and the active cloud; `active` must be in `enabled`, invalid ids are ignored.
pub fn apply(enabled: &[&str], active: &str) {
    let ids: Vec<_> = enabled
        .iter()
        .copied()
        .filter(|i| get(i).is_some())
        .collect();
    if ids.contains(&active) {
        super::cache::store_enabled(&ids);
        super::cache::store_provider(active);
    }
}

/// Remembers `id` as the active cloud (`""` = follow the enabled set); also enables it once a set is saved.
pub fn save(id: &str) {
    if let Some(mut ids) = super::cache::saved_enabled()
        && get(id).is_some()
        && !ids.iter().any(|i| i == id)
    {
        ids.push(id.to_string());
        super::cache::store_enabled(&ids.iter().map(String::as_str).collect::<Vec<_>>());
    }
    super::cache::store_provider(id);
}

/// `Err` with install and sign-in help when the active provider's CLI is missing.
pub fn ready() -> Result<(), Usage> {
    let Ok(p) = active() else { return Ok(()) };
    if p.installed() {
        return Ok(());
    }
    let l = p.labels();
    let mut m = format!(
        "{} needs the `{}` CLI and it is not installed.\n  install: {}",
        l.cloud, l.cli, l.install_url
    );
    for o in all().iter().filter(|o| o.installed()) {
        m += &format!("\n  or use {}: gv use {}", o.labels().cloud, o.id());
    }
    m += "\n  just looking around? try `gv --demo`";
    Err(Usage(m))
}

/// The active provider, or the first registered one when `GV_PROVIDER` is unknown (UI wording only;
/// `gv` and the agent commands reject an unknown provider up front).
pub fn current() -> &'static dyn Provider {
    active().unwrap_or_else(|_| all()[0])
}

/// [`Provider::labels`] of [`current`].
pub fn labels() -> &'static Labels {
    current().labels()
}

/// [`Provider::friendly`] for the active provider. An unknown provider is reported as the title.
pub fn friendly(stderr: &str) -> Friendly {
    match active() {
        Ok(p) => p.friendly(stderr),
        Err(e) => Friendly {
            title: format!("{e:#}"),
            hint: String::new(),
        },
    }
}

/// [`Provider::is_auth`] for the active provider; an unknown provider is never an auth error.
pub fn is_auth(stderr: &str) -> bool {
    active().is_ok_and(|p| p.is_auth(stderr))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_ids_are_unique_and_gcp_resolves() {
        let ids: Vec<_> = all().iter().map(|p| p.id()).collect();
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len());
        assert_eq!(get("gcp").map(|p| p.id()), Some("gcp"));
        assert_eq!(get("aws").map(|p| p.id()), Some("aws"));
        assert_eq!(all()[0].id(), "gcp"); // gcp stays the default
        assert!(get("nope").is_none());
    }

    #[test]
    fn setup_enabled_apply_next() {
        let _g = crate::backend::cache::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let d = std::env::temp_dir().join(format!("gv-prov-{}", std::process::id()));
        unsafe {
            std::env::set_var("XDG_CACHE_HOME", &d);
            std::env::remove_var("GV_PROVIDER");
        }
        assert!(needs_setup());
        apply(&["aws", "gcp"], "gcp");
        assert!(!needs_setup());
        let ids = |v: Vec<&dyn Provider>| v.iter().map(|p| p.id()).collect::<Vec<_>>();
        assert_eq!(ids(enabled()), ["gcp", "aws"]); // registry order
        assert_eq!(active().unwrap().id(), "gcp");
        assert_eq!(next().unwrap().id(), "aws");
        // never make aws active here: label-dependent tests in other threads read the same env
        apply(&["gcp"], "aws"); // active outside the set: ignored
        assert_eq!(active().unwrap().id(), "gcp");
        apply(&["gcp"], "gcp");
        assert_eq!(ids(enabled()), ["gcp"]);
        assert!(next().is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn on_path_finds_executables_only() {
        assert!(on_path("sh"));
        assert!(!on_path("gv-no-such-binary"));
    }

    #[test]
    fn old_instance_json_still_deserializes() {
        let json = r#"{"name":"web-1","zone":"us-east1-b","status":"RUNNING","ip":null,"internal_ip":"10.0.0.2","machine_type":"e2-medium"}"#;
        let i: Instance = serde_json::from_str(json).unwrap();
        assert_eq!(i.zone, "us-east1-b");
        assert_eq!(i.ip, None);
    }
}
