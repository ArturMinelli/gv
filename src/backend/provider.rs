//! The cloud behind gv. Each provider is a unit struct registered in [`all`]; [`active`] picks
//! one by the `GV_PROVIDER` env var (default `gcp`).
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
    /// Command that sets the default scope, e.g. `gcloud config set project ID`.
    pub set_scope_cmd: &'static str,
}

/// One cloud backend. Everything that talks to a cloud goes through this trait.
pub trait Provider: Sync {
    /// Stable id, also the `GV_PROVIDER` value and the cache subdirectory name.
    fn id(&self) -> &'static str;
    /// UI wording for this provider.
    fn labels(&self) -> &'static Labels;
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

/// The provider named by `GV_PROVIDER` (default `gcp`); an unknown id is a [`Usage`] error.
pub fn active() -> Result<&'static dyn Provider> {
    let id = std::env::var("GV_PROVIDER")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "gcp".into());
    get(&id).ok_or_else(|| {
        let ids: Vec<_> = all().iter().map(|p| p.id()).collect();
        Usage(format!(
            "unknown provider {id:?} in GV_PROVIDER; valid: {}",
            ids.join(", ")
        ))
        .into()
    })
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
    fn old_instance_json_still_deserializes() {
        let json = r#"{"name":"web-1","zone":"us-east1-b","status":"RUNNING","ip":null,"internal_ip":"10.0.0.2","machine_type":"e2-medium"}"#;
        let i: Instance = serde_json::from_str(json).unwrap();
        assert_eq!(i.zone, "us-east1-b");
        assert_eq!(i.ip, None);
    }
}
