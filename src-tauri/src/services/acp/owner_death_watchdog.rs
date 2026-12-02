//! Stops a child process when this process dies without running its exit
//! handler (crash, SIGKILL, a `tauri dev` rebuild).
//!
//! The exit handler and the next-launch record sweep only cover clean exits
//! and relaunches from the same record directory. Anything else left
//! `goose serve` running under launchd with every session's agent bridge and
//! MCP servers still resident.
//!
//! macOS has no parent-death signal, so a small `/bin/sh` helper blocks on a
//! pipe whose only write end this process holds. The kernel closes that end
//! however this process dies; the helper then sees EOF and stops the target.

use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};

/// Reads until the owner's pipe closes, then sends SIGTERM and escalates to
/// SIGKILL if the target is still alive after five seconds.
const HELPER_SCRIPT: &str = r#"
while read -r _; do :; done
kill -TERM "$1" 2>/dev/null || exit 0
i=0
while kill -0 "$1" 2>/dev/null; do
  if [ "$i" -ge 50 ]; then
    kill -KILL "$1" 2>/dev/null
    exit 0
  fi
  i=$((i + 1))
  sleep 0.1
done
"#;

/// Holds the write end of the helper's pipe. Dropping it, or the death of
/// this process, stops the target.
pub(crate) struct OwnerDeathWatchdog {
    _helper: Child,
}

impl OwnerDeathWatchdog {
    pub(crate) fn arm(target_pid: u32) -> io::Result<Self> {
        let helper = Command::new("/bin/sh")
            .arg("-c")
            .arg(HELPER_SCRIPT)
            .arg("berd-owner-death-watchdog")
            .arg(target_pid.to_string())
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // Its own group, so a terminal Ctrl-C that takes down the owner
            // does not take the helper down before it can act.
            .process_group(0)
            .spawn()?;
        Ok(Self { _helper: helper })
    }
}

#[cfg(test)]
mod tests {
    use super::OwnerDeathWatchdog;
    use std::process::{Child, Command, ExitStatus};
    use std::thread;
    use std::time::{Duration, Instant};

    fn spawn_target() -> Child {
        Command::new("sleep")
            .arg("300")
            .spawn()
            .expect("spawn sleep")
    }

    fn wait_for_exit(child: &mut Child, timeout: Duration) -> Option<ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = child.try_wait().expect("poll child") {
                return Some(status);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn target_stays_alive_while_the_owner_holds_the_pipe() {
        let mut target = spawn_target();
        let watchdog = OwnerDeathWatchdog::arm(target.id()).expect("arm watchdog");

        assert!(wait_for_exit(&mut target, Duration::from_millis(500)).is_none());

        drop(watchdog);
        assert!(wait_for_exit(&mut target, Duration::from_secs(10)).is_some());
    }

    #[test]
    fn target_is_stopped_when_the_owner_pipe_closes() {
        let mut target = spawn_target();
        let watchdog = OwnerDeathWatchdog::arm(target.id()).expect("arm watchdog");

        drop(watchdog);

        assert!(
            wait_for_exit(&mut target, Duration::from_secs(10)).is_some(),
            "target should exit once the owner's pipe closes"
        );
    }

    #[test]
    fn target_that_ignores_sigterm_is_killed() {
        let mut target = Command::new("/bin/sh")
            .arg("-c")
            .arg("trap '' TERM; while :; do sleep 1; done")
            .spawn()
            .expect("spawn stubborn target");
        // Give the shell time to install its trap.
        thread::sleep(Duration::from_millis(300));
        let watchdog = OwnerDeathWatchdog::arm(target.id()).expect("arm watchdog");

        drop(watchdog);

        assert!(
            wait_for_exit(&mut target, Duration::from_secs(15)).is_some(),
            "target should be killed after ignoring SIGTERM"
        );
    }
}
