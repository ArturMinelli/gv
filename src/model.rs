//! Plain data types shared by `backend`, `tui` and `agent`. No I/O lives here.
use serde::{Deserialize, Serialize};

/// A project as listed by the active provider (GCP: `gcloud projects list`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Project {
    /// Project id (e.g. `my-app-123`); what gcloud's `--project` takes.
    pub id: String,
    /// Display name; falls back to the id when gcloud returns none.
    pub name: String,
}

/// A VM instance (GCP: Compute Engine). Also the JSON shape printed by `gv list`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Instance {
    /// Instance name.
    pub name: String,
    /// Location name, a zone for GCP (e.g. `us-central1-a`).
    pub zone: String,
    /// GCE status: `RUNNING`, `TERMINATED`, ...
    pub status: String,
    /// External NAT ip, if any.
    pub ip: Option<String>,
    /// Internal network ip, if any.
    pub internal_ip: Option<String>,
    /// Short machine type, e.g. `e2-medium`.
    pub machine_type: String,
}

/// What to do with a chosen VM.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    /// Plain ssh to the VM.
    Ssh,
    /// Ssh through the provider's alternate transport (GCP: IAP).
    SshIap,
}

/// Friendly failure: short `title` plus actionable `hint`. Travels inside `anyhow::Error`
/// (downcast with `e.downcast_ref::<GvError>()`); Display is "title: hint" so `{e:#}` stays readable.
#[derive(Clone, Debug, PartialEq)]
pub struct GvError {
    /// What went wrong, one line.
    pub title: String,
    /// What to do about it; may be empty.
    pub hint: String,
}

impl std::fmt::Display for GvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.hint.is_empty() {
            write!(f, "{}", self.title)
        } else {
            write!(f, "{}: {}", self.title, self.hint)
        }
    }
}
impl std::error::Error for GvError {}

/// Bad invocation (missing or wrong arguments). Travels inside `anyhow::Error` (downcast with
/// `e.downcast_ref::<Usage>()`); `main` prints it as `gv: <text>` instead of the friendly rendering.
#[derive(Clone, Debug, PartialEq)]
pub struct Usage(pub String);

impl std::fmt::Display for Usage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Usage {}
