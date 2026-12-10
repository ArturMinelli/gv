//! The agent skill embedded in the binary: installing it, reporting its state, and a one-time
//! TUI hint when an installed copy is outdated.
//!
//! Installed copies end with a `<!-- installed by gv X -->` stamp. Only `gv skill install`
//! writes the skill; gv never changes it on its own.

use crate::backend::{fsutil, mark_skill_hint, skill_hint_version};
use anyhow::Result;
use std::{
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

/// The skill as shipped, without a stamp (what `gv skill print` shows).
pub const SKILL: &str = include_str!("../skills/gv/SKILL.md");

const MARK: &str = "<!-- installed by gv ";
const MAX_SIZE: u64 = 1 << 20;

/// What an installed `SKILL.md` is, compared with the embedded one.
#[derive(Debug, PartialEq)]
pub enum State {
    /// No file there.
    Missing,
    /// Matches this build exactly.
    Current,
    /// Installed by an older (or newer) gv; carries its version.
    Outdated(String),
    /// A file without gv's stamp: written by hand or by a gv from before stamping.
    Unmanaged,
}

/// The skill with its stamp, as written to disk.
fn stamped() -> String {
    format!("{SKILL}\n{MARK}{} -->\n", env!("CARGO_PKG_VERSION"))
}

/// `~/.claude/skills`, or `None` when `HOME` is not set.
pub fn default_base() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".claude/skills"))
}

fn file_in(base: &Path) -> PathBuf {
    base.join("gv/SKILL.md")
}

/// Write the stamped skill to `<base>/gv/SKILL.md` through a temp file and rename, so a
/// symlink planted at the destination is replaced, not followed. Returns the file path.
///
/// # Errors
/// Any I/O failure creating the directory or writing the file.
pub fn install(base: &Path) -> Result<PathBuf> {
    let file = file_in(base);
    let dir = base.join("gv");
    fs::create_dir_all(&dir)?;
    let tmp = dir.join(format!(".SKILL.md.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&tmp)?;
    let done = f
        .write_all(stamped().as_bytes())
        .and_then(|()| fs::rename(&tmp, &file));
    if done.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    done?;
    Ok(file)
}

/// Classify the installed file at `<base>/gv/SKILL.md`. Anything that is not a plain file of
/// ours (symlink, foreign owner, oversized, unreadable) counts as [`State::Unmanaged`].
pub fn state(base: &Path) -> State {
    let file = file_in(base);
    let Ok(meta) = fs::symlink_metadata(&file) else {
        return State::Missing;
    };
    if !meta.is_file() || meta.uid() != fsutil::my_uid() || meta.len() > MAX_SIZE {
        return State::Unmanaged;
    }
    let Ok(text) = fs::read_to_string(&file) else {
        return State::Unmanaged;
    };
    if text == stamped() {
        return State::Current;
    }
    match text
        .rsplit_once(MARK)
        .and_then(|(_, v)| v.split_once(" -->"))
    {
        Some((version, _)) => State::Outdated(version.to_string()),
        None => State::Unmanaged,
    }
}

/// Hint only about a copy the user opted into and that is stale, and only once per gv version.
fn should_hint(state: &State, shown_for_this_version: bool) -> bool {
    matches!(state, State::Outdated(_)) && !shown_for_this_version
}

/// The TUI note for an outdated default-location skill, or `None`. The marker is written before
/// the text is returned, so an unusable cache means no hint at all rather than one every run.
pub fn hint() -> Option<String> {
    let now = env!("CARGO_PKG_VERSION");
    let st = state(&default_base()?);
    let shown = skill_hint_version().as_deref() == Some(now);
    match &st {
        State::Outdated(old) if should_hint(&st, shown) && mark_skill_hint(now) => Some(format!(
            "Your gv skill is from gv {old}; run `gv skill install` to update it."
        )),
        _ => None,
    }
}

/// One-line report for `gv skill status`.
pub fn status(base: &Path) -> String {
    let file = file_in(base).display().to_string();
    let now = env!("CARGO_PKG_VERSION");
    match state(base) {
        State::Missing => format!("not installed ({file}); run `gv skill install`"),
        State::Current => format!("{file}: up to date (gv {now})"),
        State::Outdated(v) => format!(
            "{file}: installed by gv {v}, this is gv {now}; run `gv skill install` to update"
        ),
        State::Unmanaged => format!(
            "{file}: not installed by gv (no version stamp), left alone; run `gv skill install` to replace it"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("gv-skill-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        p
    }

    #[test]
    fn install_writes_stamped_text_and_is_current() {
        let b = base("install");
        assert_eq!(state(&b), State::Missing);
        let file = install(&b).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), stamped());
        assert!(stamped().starts_with(SKILL));
        assert_eq!(state(&b), State::Current);
        install(&b).unwrap(); // overwrite is fine
        fs::remove_dir_all(&b).unwrap();
    }

    #[test]
    fn stale_stamp_is_outdated_and_plain_file_is_unmanaged() {
        let b = base("stale");
        let file = install(&b).unwrap();
        fs::write(&file, format!("old text\n{MARK}0.0.1 -->\n")).unwrap();
        assert_eq!(state(&b), State::Outdated("0.0.1".into()));
        fs::write(&file, "my own skill").unwrap();
        assert_eq!(state(&b), State::Unmanaged);
        fs::remove_dir_all(&b).unwrap();
    }

    #[test]
    fn symlink_is_unmanaged_and_install_replaces_it() {
        let b = base("link");
        fs::create_dir_all(b.join("gv")).unwrap();
        let target = b.join("elsewhere");
        fs::write(&target, "keep me").unwrap();
        std::os::unix::fs::symlink(&target, b.join("gv/SKILL.md")).unwrap();
        assert_eq!(state(&b), State::Unmanaged);
        install(&b).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep me"); // not followed
        assert_eq!(state(&b), State::Current);
        fs::remove_dir_all(&b).unwrap();
    }

    #[test]
    fn hints_only_an_outdated_opt_in_skill_once_per_version() {
        let outdated = State::Outdated("0.1.0".into());
        assert!(should_hint(&outdated, false));
        assert!(!should_hint(&outdated, true));
        for st in [State::Missing, State::Current, State::Unmanaged] {
            assert!(!should_hint(&st, false), "{st:?}");
        }
    }

    #[test]
    fn status_lines_name_the_state() {
        let b = base("status");
        assert!(status(&b).starts_with("not installed"));
        let file = install(&b).unwrap();
        assert!(status(&b).contains("up to date"));
        fs::write(&file, format!("x\n{MARK}0.0.1 -->\n")).unwrap();
        assert!(status(&b).contains("installed by gv 0.0.1"));
        fs::write(&file, "x").unwrap();
        assert!(status(&b).contains("not installed by gv"));
        fs::remove_dir_all(&b).unwrap();
    }
}
