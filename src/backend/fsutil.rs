//! Small filesystem trust helpers shared by the cache, the secret file and the ssh ControlPath.
//!
//! Everything here fails closed: when our uid cannot be determined, nothing is trusted.
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
};

/// Our real uid, parsed from the `Uid:` line of `/proc/self/status` (no libc needed).
/// `None` when it cannot be read; callers must then treat every path as untrusted.
pub fn my_uid() -> Option<u32> {
    fs::read_to_string("/proc/self/status")
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// A real (non-symlink) directory owned by `uid` that nobody else can write to; a laxer mode
/// of our own directory is repaired to `0700`. Anything else is not trusted.
pub fn private_dir(p: &Path, uid: u32) -> bool {
    let Ok(m) = fs::symlink_metadata(p) else {
        return false;
    };
    if !m.is_dir() || m.uid() != uid {
        return false;
    }
    m.mode() & 0o022 == 0 || fs::set_permissions(p, fs::Permissions::from_mode(0o700)).is_ok()
}

/// Metadata predicate: a regular file owned by `uid` with no group/other permission bits.
pub fn private_file(m: &fs::Metadata, uid: u32) -> bool {
    m.is_file() && m.uid() == uid && m.mode() & 0o077 == 0
}

/// `O_NOFOLLOW` for `OpenOptionsExt::custom_flags` (Linux value; differs between x86 and the rest).
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub const O_NOFOLLOW: i32 = 0o400000;
/// `O_NOFOLLOW` for `OpenOptionsExt::custom_flags` (Linux value; differs between x86 and the rest).
#[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
pub const O_NOFOLLOW: i32 = 0o100000;

/// Read a file we trust: opened without following symlinks, then checked with [`private_file`]
/// on the open handle. `None` if untrusted, unreadable or larger than `max` bytes.
pub fn read_private(p: &Path, max: u64) -> Option<(Vec<u8>, fs::Metadata)> {
    use std::{io::Read, os::unix::fs::OpenOptionsExt};
    let uid = my_uid()?;
    let f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW)
        .open(p)
        .ok()?;
    let m = f.metadata().ok()?;
    if !private_file(&m, uid) || m.len() > max {
        return None;
    }
    let mut b = Vec::new();
    f.take(max).read_to_end(&mut b).ok()?;
    Some((b, m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_predicates() {
        let uid = my_uid().expect("uid");
        let d = std::env::temp_dir().join(format!("gv-fsutil-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        fs::set_permissions(&d, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(private_dir(&d, uid)); // repaired
        assert_eq!(fs::metadata(&d).unwrap().mode() & 0o777, 0o700);
        assert!(!private_dir(&d, uid.wrapping_add(1))); // foreign owner
        let l = d.join("link");
        std::os::unix::fs::symlink(&d, &l).unwrap();
        assert!(!private_dir(&l, uid));
        let f = d.join("f");
        fs::write(&f, "x").unwrap();
        fs::set_permissions(&f, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_private(&f, 10).is_none());
        fs::set_permissions(&f, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(read_private(&f, 10).is_some());
        assert!(read_private(&f, 0).is_none());
        let fl = d.join("flink");
        std::os::unix::fs::symlink(&f, &fl).unwrap();
        assert!(read_private(&fl, 10).is_none());
        let _ = fs::remove_dir_all(&d);
    }
}
