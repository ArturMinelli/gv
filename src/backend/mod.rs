//! Everything that touches the outside world: `gcloud`, the cache and ssh.
//!
//! * cloud calls: [`fetch_projects`], [`fetch_instances`], [`current_project`],
//!   [`set_project`], [`ensure_auth`], forwarded to the [`active`] [`Provider`].
//! * cache: JSON files under the user's cache dir (projects, instances per project, and
//!   resolved ssh argv). Reads treat anything missing or malformed as a miss; writes are
//!   best-effort and never fail the caller.
//! * actions: [`run_action`] runs an interactive ssh session and summarizes failures.
//! * errors: [`errors`] holds the generic stderr helpers; each provider classifies its own stderr.
//! * tunnels: [`tunnel`] starts local port forwards (`gcloud compute ssh -N -L`) and tracks them in the cache.
//!
//! Fallible functions return [`anyhow::Result`]; user-facing failures carry a
//! [`GvError`](crate::model::GvError) that can be recovered with `downcast_ref`.

mod actions;
mod aws;
pub(crate) mod cache;
pub mod errors;
pub(crate) mod fsutil;
mod gcloud;
mod proc;
pub mod provider;
mod sshargv;
pub mod tunnel;

use crate::model::{Instance, Project};
use anyhow::Result;
pub use provider::{Labels, Provider, active};

pub use sshargv::{CONTROL_PERSIST, argv_ok, control_path, split_shell};
// actions
pub use actions::run_action;
pub use proc::{CANCELLED, capture, kill_group};
// cache
pub use cache::{
    cached_argv, cached_instances, cached_projects, drop_argv, last_project, mark_skill_hint,
    saved_enabled, saved_provider, skill_hint_version, start_project, store_argv, store_enabled,
    store_instances, store_last_project, store_projects, store_provider,
};
// cloud calls, forwarded to the active provider
pub use gcloud::secret_file_warning;
pub use proc::scrub_locale;

/// Projects from the active provider.
pub fn fetch_projects() -> Result<Vec<Project>> {
    active()?.projects()
}
/// Instances of `project` from the active provider.
pub fn fetch_instances(project: &str) -> Result<Vec<Instance>> {
    active()?.instances(project)
}
/// The active provider's current project.
pub fn current_project() -> Option<String> {
    active().ok()?.current_project()
}
/// Makes `id` the active provider's current project.
pub fn set_project(id: &str) -> Result<()> {
    active()?.set_project(id)
}
/// Makes sure the active provider is signed in.
pub fn ensure_auth(interactive: bool) -> Result<()> {
    active()?.ensure_auth(interactive)
}
/// Whether `s` is a safe name for the active provider.
pub fn name_ok(s: &str) -> bool {
    active().is_ok_and(|p| p.name_ok(s))
}
