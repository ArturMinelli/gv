//! Canned VMs, projects and tunnels for `gv --demo` (no gcloud needed).
use crate::backend::tunnel::Tunnel;
use crate::model::{Instance, Project};
use std::time::{SystemTime, UNIX_EPOCH};

/// Sample instances.
pub(super) fn demo_vms() -> Vec<Instance> {
    let v = |n: &str, z: &str, s: &str, ip: Option<&str>, m: &str| Instance {
        name: n.into(),
        zone: z.into(),
        status: s.into(),
        ip: ip.map(Into::into),
        internal_ip: None,
        machine_type: m.into(),
    };

    vec![
        v(
            "api-prod-1",
            "us-east1-b",
            "RUNNING",
            Some("203.0.113.21"),
            "e2-standard-4",
        ),
        v(
            "api-prod-2",
            "us-east1-c",
            "RUNNING",
            Some("203.0.113.22"),
            "e2-standard-4",
        ),
        v("db-primary", "us-east1-b", "RUNNING", None, "n2-highmem-8"),
        v(
            "worker-batch",
            "europe-west1-b",
            "TERMINATED",
            Some("198.51.100.9"),
            "e2-medium",
        ),
        v(
            "bastion",
            "southamerica-east1-a",
            "RUNNING",
            Some("198.51.100.7"),
            "e2-micro",
        ),
        v(
            "staging-web",
            "us-central1-a",
            "SUSPENDED",
            None,
            "e2-small",
        ),
    ]
}

/// Sample registry: one live forward on db-primary and one dead one. Kept in memory, never written.
pub(super) fn demo_tunnels() -> Vec<(Tunnel, bool)> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let t = |vm: &str, local: u16| Tunnel {
        vm: vm.into(),
        zone: "us-east1-b".into(),
        project: "demo-project".into(),
        local,
        remote: local,
        iap: false,
        pid: 0,
        started: now.saturating_sub(180),
        detached: true,
        provider: "gcp".into(),
    };
    vec![
        (t("db-primary", 5432), true),
        (t("api-prod-1", 8080), false),
    ]
}

/// Sample projects.
pub(super) fn demo_projects() -> Vec<Project> {
    ["demo-project", "acme-staging", "acme-prod", "data-lake"]
        .map(|i| Project {
            id: i.into(),
            name: i.replace('-', " "),
        })
        .to_vec()
}
