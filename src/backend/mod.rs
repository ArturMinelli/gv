//! Everything that touches the outside world: `gcloud`, the cache and ssh.
//!
//! * gcloud calls: [`fetch_projects`], [`fetch_instances`], [`current_project`],
//!   [`set_project`], [`ensure_auth`], plus [`gcloud_command`] to build a hardened
//!   [`std::process::Command`] for any other gcloud invocation.
//! * cache: JSON files under the user's cache dir (projects, instances per project, and
//!   resolved ssh argv). Reads treat anything missing or malformed as a miss; writes are
//!   best-effort and never fail the caller.
//! * actions: [`run_action`] runs an interactive ssh session and summarizes failures.
//! * errors: [`errors`] maps raw gcloud stderr to a title + hint.
//! * tunnels: [`tunnel`] starts local port forwards (`gcloud compute ssh -N -L`) and tracks them in the cache.
//!
//! Fallible functions return [`anyhow::Result`]; user-facing failures carry a
//! [`GvError`](crate::model::GvError) that can be recovered with `downcast_ref`.

mod actions;
mod cache;
pub mod errors;
pub(crate) mod fsutil;
mod gcloud;
mod proc;
mod sshargv;
pub mod tunnel;

pub use sshargv::{argv_ok, split_shell};
// actions
pub use actions::run_action;
pub use proc::kill_group;
// cache
pub use cache::{
    cached_argv, cached_instances, cached_projects, drop_argv, last_project, mark_skill_hint,
    skill_hint_version, start_project, store_argv, store_instances, store_last_project,
    store_projects,
};
// gcloud calls
pub use gcloud::{
    command as gcloud_command, current_project, ensure_auth, fetch_instances, fetch_projects,
    name_ok, scrub_locale, secret_file_warning, set_project,
};
