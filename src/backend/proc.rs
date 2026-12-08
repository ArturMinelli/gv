//! Process helpers shared by the TUI preflight and the agent CLI.

/// SIGKILL the whole process group led by `pid` (best effort; errors ignored).
/// Only call while the group leader is not yet reaped, so the pid cannot have been reused.
pub fn kill_group(pid: u32) {
    if let Some(p) = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process_group(p, rustix::process::Signal::KILL);
    }
}

#[cfg(test)]
mod tests {
    use super::kill_group;
    use std::os::unix::process::CommandExt;
    use std::process::Command;
    use std::time::{Duration, Instant};

    #[test]
    fn kill_group_kills_process_group() {
        let mut child = Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let start = Instant::now();
        kill_group(child.id());
        let status = child.wait().unwrap();
        assert!(
            status.code().is_none(),
            "expected death by signal, got {status:?}"
        );
        assert!(start.elapsed() < Duration::from_secs(10));
    }
}
