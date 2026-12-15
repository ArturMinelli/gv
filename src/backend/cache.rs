//! On-disk cache of projects, instances and resolved ssh argv.
//!
//! Lives in `$XDG_CACHE_HOME/gv` (or `~/.cache/gv`); the directory is created `0700` and files
//! `0600`, written atomically (unique temp file + rename). The directory is re-verified on every use
//! (real dir, our uid, not group/other writable) and each file must be a regular, non-symlink
//! file of ours with mode `0600`, else the cache is skipped. An `XDG_CACHE_HOME` not owned by us
//! is ignored. Reads are untrusted input: oversized files are skipped and
//! entries with names that are not plain `[a-z0-9._-]` identifiers are dropped. Writes are
//! best-effort and silently ignore I/O errors.

use crate::backend::{fsutil, name_ok, provider, sshargv::argv_ok};
use crate::model::{Instance, Project};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

const MAX_FILE: u64 = 4 << 20;
const MAX_ENTRIES: usize = 5000;
const MAX_FIELD: usize = 128;

/// The cache directory, created `0700` if missing and re-verified on every call: it must be a
/// real directory (not a symlink) owned by our real uid and not group/other writable (a laxer
/// mode of our own directory is repaired to `0700`). `None` (cache disabled) otherwise.
fn dir() -> Option<PathBuf> {
    let d = base()?;
    let _ = fs::DirBuilder::new().recursive(true).mode(0o700).create(&d);
    fsutil::private_dir(&d, fsutil::my_uid()).then_some(d)
}

/// [`dir`]'s path without creating anything.
fn base() -> Option<PathBuf> {
    let uid = fsutil::my_uid();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let xdg = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| fs::metadata(p).ok().is_none_or(|m| m.uid() == uid)); // missing: created by `dir`
    Some(xdg.or_else(|| home.map(|h| h.join(".cache")))?.join("gv"))
}

/// [`dir`] for pure reads (the saved cloud is read on every `active()`): never creates the cache.
fn existing_dir() -> Option<PathBuf> {
    base()?.exists().then(dir)?
}

/// `<cache>/gv/tunnels` for tunnel registry and log files; created and trust-checked like [`dir`].
pub(super) fn tunnels_dir() -> Option<PathBuf> {
    let d = dir()?.join("tunnels");
    let _ = fs::DirBuilder::new().mode(0o700).create(&d);
    fsutil::private_dir(&d, fsutil::my_uid()).then_some(d)
}

/// Per-provider cache dir: `gcp` keeps the top level (where earlier releases wrote), others get
/// `<cache>/gv/<id>`; created and trust-checked like [`tunnels_dir`].
fn pdir(id: &str) -> Option<PathBuf> {
    let d = dir()?;
    if id == "gcp" {
        return Some(d);
    }
    let d = d.join(id);
    let _ = fs::DirBuilder::new().mode(0o700).create(&d);
    fsutil::private_dir(&d, fsutil::my_uid()).then_some(d)
}

/// [`pdir`] for the active provider.
fn here() -> Option<PathBuf> {
    pdir(provider::active().ok()?.id())
}

/// Serializes tests that set the process-global `XDG_CACHE_HOME`.
#[cfg(test)]
pub(crate) static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Test guard: holds [`ENV_LOCK`] and forces `GV_PROVIDER=gcp`, so wording/rules can't depend on a parallel test's saved cloud.
#[cfg(test)]
pub(crate) struct PinGcp(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);
#[cfg(test)]
impl PinGcp {
    pub(crate) fn new() -> Self {
        let g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe { std::env::set_var("GV_PROVIDER", "gcp") };
        PinGcp(g)
    }
}
#[cfg(test)]
impl Drop for PinGcp {
    fn drop(&mut self) {
        unsafe { std::env::remove_var("GV_PROVIDER") };
    }
}

pub(super) fn load<T: DeserializeOwned>(path: &Path) -> Option<(T, Duration)> {
    let (bytes, meta) = fsutil::read_private(path, MAX_FILE)?;
    let age = meta.modified().ok()?.elapsed().unwrap_or_default();
    Some((serde_json::from_slice(&bytes).ok()?, age))
}

static TMP: AtomicU64 = AtomicU64::new(0);

/// Atomic best-effort write; `true` if the file was written.
pub(super) fn store<T: Serialize + ?Sized>(path: &Path, v: &T) -> bool {
    (|| -> Option<()> {
        dir()?; // re-verify trust right before writing
        let bytes = serde_json::to_vec(v).ok()?;
        // unique per pid and call; on a name collision just take the next number
        for _ in 0..8 {
            let mut t = path.as_os_str().to_owned();
            t.push(format!(
                ".tmp{}-{}",
                std::process::id(),
                TMP.fetch_add(1, Ordering::Relaxed)
            ));
            let tmp = PathBuf::from(t);
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)
            {
                Ok(mut f) => {
                    if f.write_all(&bytes).is_err() || fs::rename(&tmp, path).is_err() {
                        let _ = fs::remove_file(&tmp);
                    }
                    return Some(());
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => return None,
            }
        }
        None
    })()
    .is_some()
}

fn short(s: &str) -> bool {
    s.len() <= MAX_FIELD && !s.chars().any(char::is_control)
}

fn keep<T>(mut v: Vec<T>, ok: impl Fn(&T) -> bool) -> Vec<T> {
    v.retain(ok);
    v.truncate(MAX_ENTRIES);
    v
}

fn inst_file(project: &str) -> Option<PathBuf> {
    let safe: String = project
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                c.to_string()
            } else {
                // hex, not `_`: AWS profiles `a@b` and `a+b` must not share one cache file
                format!("~{:02x}", c as u32)
            }
        })
        .collect();
    Some(here()?.join(format!("instances-{safe}.json")))
}

/// Cached projects and the cache file's age, or `None` on a miss or unreadable file.
pub fn cached_projects() -> Option<(Vec<Project>, Duration)> {
    let a = provider::active().ok()?;
    let (p, age) = load::<Vec<Project>>(&here()?.join("projects.json"))?;
    Some((keep(p, |p| a.name_ok(&p.id) && short(&p.name)), age))
}
/// Cached instances of `project` and the cache file's age; invalid entries are filtered out.
pub fn cached_instances(project: &str) -> Option<(Vec<Instance>, Duration)> {
    let a = provider::active().ok()?;
    let (i, age) = load::<Vec<Instance>>(&inst_file(project)?)?;
    let ok = |i: &Instance| {
        a.name_ok(&i.name)
            && a.name_ok(&i.zone)
            && [&i.status, &i.machine_type].iter().all(|s| short(s))
            && [&i.ip, &i.internal_ip]
                .iter()
                .all(|s| s.as_deref().is_none_or(short))
    };
    Some((keep(i, ok), age))
}
/// Write the project list to the cache (best-effort; writes `projects.json`).
pub fn store_projects(p: &[Project]) {
    if let Some(d) = here() {
        store(&d.join("projects.json"), p);
    }
}
/// Write `project`'s instance list to the cache (best-effort; writes `instances-<project>.json`).
pub fn store_instances(project: &str, i: &[Instance]) {
    if let Some(f) = inst_file(project) {
        store(&f, i);
    }
}

/// The project last opened in the TUI (`last-project.json`), if it is still a valid name.
pub fn last_project() -> Option<String> {
    let a = provider::active().ok()?;
    load::<String>(&here()?.join("last-project.json"))
        .map(|(p, _)| p)
        .filter(|p| a.name_ok(p))
}
/// Remember `id` as the project to reopen next time (best-effort).
pub fn store_last_project(id: &str) {
    if let (Some(d), true) = (here(), name_ok(id)) {
        store(&d.join("last-project.json"), id);
    }
}
/// The cloud chosen with `gv use` or `^g` (`provider.json` at the cache root, shared by all clouds).
pub fn saved_provider() -> Option<String> {
    load::<String>(&existing_dir()?.join("provider.json"))
        .map(|(p, _)| p)
        .filter(|p| provider::get(p).is_some())
}
/// Remember `id` as the cloud to use (`""` = auto-detect); best-effort.
pub fn store_provider(id: &str) {
    if let (Some(d), true) = (dir(), id.is_empty() || provider::get(id).is_some()) {
        store(&d.join("provider.json"), id);
    }
}
/// The clouds the user enabled (`providers.json` at the cache root): registered ids, deduped; `None` = never set up.
pub fn saved_enabled() -> Option<Vec<String>> {
    let (v, _) = load::<Vec<String>>(&existing_dir()?.join("providers.json"))?;
    let mut out: Vec<String> = vec![];
    for id in v {
        if provider::get(&id).is_some() && !out.contains(&id) {
            out.push(id);
        }
    }
    (!out.is_empty()).then_some(out)
}
/// Remember the enabled clouds (best-effort); unknown ids are dropped.
pub fn store_enabled(ids: &[&str]) {
    if let Some(d) = dir() {
        let v: Vec<_> = ids.iter().filter(|i| provider::get(i).is_some()).collect();
        store(&d.join("providers.json"), &v);
    }
}
/// Where to start: the last project used in gv, else gcloud's active project.
pub fn start_project() -> Option<String> {
    last_project().or_else(crate::backend::current_project)
}

const MAX_ARGV: usize = 200;

// shortcut: read-modify-write is not locked, so two gv processes can drop each other's entry (writes stay atomic, worst case is one extra dry-run); add a lock file if it ever matters.
fn load_argv() -> Vec<(String, Vec<String>)> {
    let Some((mut v, _)) =
        here().and_then(|d| load::<Vec<(String, Vec<String>)>>(&d.join("ssh-argv.json")))
    else {
        return vec![];
    };
    let Ok(p) = provider::active() else {
        return vec![];
    };
    v.retain(|(k, a)| short(k) && argv_ok(a, p));
    v.truncate(MAX_ARGV);
    v
}

fn put_argv(
    mut v: Vec<(String, Vec<String>)>,
    key: &str,
    argv: Option<Vec<String>>,
) -> Vec<(String, Vec<String>)> {
    v.retain(|(k, _)| k != key);
    if let Some(a) = argv {
        v.insert(0, (key.into(), a));
    }
    v.truncate(MAX_ARGV);
    v
}

fn save_argv(v: &[(String, Vec<String>)]) {
    if let Some(d) = here() {
        store(&d.join("ssh-argv.json"), v);
    }
}

/// Cached ssh argv for a "project|vm|zone|action" key.
pub fn cached_argv(key: &str) -> Option<Vec<String>> {
    load_argv()
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, a)| a)
}
/// Remember the ssh argv for `key`. Ignored unless the argv passes the safety check
/// (see [`argv_ok`]); this is what makes replaying it safe.
pub fn store_argv(key: &str, argv: &[String]) {
    if short(key) && provider::active().is_ok_and(|p| argv_ok(argv, p)) {
        save_argv(&put_argv(load_argv(), key, Some(argv.to_vec())))
    }
}
/// Forget the cached argv for `key` (e.g. after it stopped working).
pub fn drop_argv(key: &str) {
    save_argv(&put_argv(load_argv(), key, None))
}

/// The gv version the outdated-skill hint was last shown for (`skill-hint`), if readable.
pub fn skill_hint_version() -> Option<String> {
    load::<String>(&dir()?.join("skill-hint"))
        .map(|(v, _)| v)
        .filter(|v| short(v))
}
/// Record that the skill hint was shown for `version`; `false` when the cache is unusable.
pub fn mark_skill_hint(version: &str) -> bool {
    dir().is_some_and(|d| store(&d.join("skill-hint"), version))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn roundtrip_and_corruption() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::env::temp_dir().join(format!("gv-test-{}", std::process::id()));
        // XDG_CACHE_HOME is process-global: every test that sets it holds ENV_LOCK
        unsafe { std::env::set_var("XDG_CACHE_HOME", &d) };
        assert!(cached_projects().is_none());
        let p = vec![Project {
            id: "a".into(),
            name: "A".into(),
        }];
        store_projects(&p);
        assert_eq!(cached_projects().unwrap().0, p);
        assert!(saved_provider().is_none());
        store_provider("nope"); // unknown ids are never stored
        assert!(saved_provider().is_none());
        store_provider("aws");
        assert_eq!(saved_provider().as_deref(), Some("aws"));
        store_provider(""); // back to auto-detect
        assert!(saved_provider().is_none());
        assert!(saved_enabled().is_none());
        store_enabled(&["aws", "nope", "aws"]);
        assert_eq!(saved_enabled(), Some(vec!["aws".to_string()]));
        store_enabled(&[]);
        assert!(saved_enabled().is_none());
        assert!(last_project().is_none());
        store_last_project("../bad"); // invalid names are never stored
        assert!(last_project().is_none());
        store_last_project("my-proj");
        assert_eq!(last_project().as_deref(), Some("my-proj"));
        let i = vec![Instance {
            name: "n".into(),
            zone: "z".into(),
            status: "RUNNING".into(),
            ip: None,
            internal_ip: Some("10.0.0.1".into()),
            machine_type: "e2".into(),
        }];
        store_instances("proj/x", &i);
        assert_eq!(cached_instances("proj/x").unwrap().0, i);
        w600(&d.join("gv").join("projects.json"), b"{oops");
        assert!(cached_projects().is_none());
        // empty, truncated, wrong shape, old schema, binary: all ignored, then rebuilt by store
        for bad in [
            &b""[..],
            b"[{\"id\":\"a\"",
            b"{\"a\":1}",
            b"[{\"projectId\":\"x\"}]",
            b"\xff\xfe\x00",
        ] {
            w600(&d.join("gv").join("projects.json"), bad);
            assert!(cached_projects().is_none());
            w600(&d.join("gv").join("instances-proj~2fx.json"), bad);
            assert!(cached_instances("proj/x").is_none());
        }
        store_projects(&p);
        assert_eq!(cached_projects().unwrap().0, p);

        // control/bidi chars in cached fields drop the entry
        store_projects(&[Project {
            id: "a".into(),
            name: "x\u{1b}[31m".into(),
        }]);
        assert!(cached_projects().unwrap().0.is_empty());
        store_projects(&p);

        // a group-readable cache file is ignored
        let pf = d.join("gv").join("projects.json");
        fs::set_permissions(&pf, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(cached_projects().is_none());
        fs::set_permissions(&pf, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(cached_projects().is_some());

        // a symlinked cache file is ignored
        let real = d.join("real.json");
        fs::rename(&pf, &real).unwrap();
        std::os::unix::fs::symlink(&real, &pf).unwrap();
        assert!(cached_projects().is_none());
        fs::remove_file(&pf).unwrap();
        store_projects(&p);

        // a lax directory of ours is repaired; a symlinked one disables the cache
        let g = d.join("gv");
        fs::set_permissions(&g, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(cached_projects().is_some());
        assert_eq!(fs::metadata(&g).unwrap().mode() & 0o777, 0o700);
        let moved = d.join("moved");
        fs::rename(&g, &moved).unwrap();
        // a parallel test that doesn't take ENV_LOCK may recreate `g` in this window; clear and retry
        while std::os::unix::fs::symlink(&moved, &g).is_err() {
            let _ = fs::remove_dir_all(&g);
        }
        assert!(cached_projects().is_none());
        store_projects(&p); // no-op, never panics
        assert!(fs::symlink_metadata(&g).unwrap().file_type().is_symlink());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn other_providers_get_their_own_dir() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::env::temp_dir().join(format!("gv-pdir-test-{}", std::process::id()));
        unsafe { std::env::set_var("XDG_CACHE_HOME", &d) };
        let gcp = pdir("gcp").unwrap();
        let other = pdir("aws").unwrap();
        assert_eq!(gcp, dir().unwrap());
        assert_eq!(other, gcp.join("aws"));
        assert_ne!(gcp.join("projects.json"), other.join("projects.json"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn skill_hint_marker_roundtrip() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::env::temp_dir().join(format!("gv-hint-test-{}", std::process::id()));
        unsafe { std::env::set_var("XDG_CACHE_HOME", &d) };
        assert_eq!(skill_hint_version(), None);
        assert!(mark_skill_hint("0.1.0"));
        assert_eq!(skill_hint_version().as_deref(), Some("0.1.0"));
        let _ = fs::remove_dir_all(&d);
    }

    fn w600(p: &Path, b: &[u8]) {
        fs::write(p, b).unwrap();
        fs::set_permissions(p, fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[test]
    fn argv_validation() {
        use crate::backend::gcloud::Gcp;
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(argv_ok(&v(&["/usr/bin/ssh", "-t", "u@h"]), &Gcp));
        for bad in [
            v(&["ssh", "u@h"]),
            v(&["/usr/bin/scp", "x"]),
            v(&["/usr/bin/ssh"]),
            v(&["/usr/bin/ssh", "a\nb"]),
            v(&["/usr/bin/ssh", "a\0b"]),
        ] {
            assert!(!argv_ok(&bad, &Gcp), "{bad:?}");
        }
        let mut e = vec![];
        for n in 0..MAX_ARGV + 5 {
            e = put_argv(e, &format!("k{n}"), Some(v(&["/usr/bin/ssh", "x"])));
        }
        assert_eq!(e.len(), MAX_ARGV);
        assert_eq!(e[0].0, format!("k{}", MAX_ARGV + 4)); // most recent first
        e = put_argv(e, "k204", None);
        assert!(e.iter().all(|(k, _)| k != "k204"));
    }
}
