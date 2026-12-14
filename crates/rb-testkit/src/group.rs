//! Child processes that take their own children with them.
//!
//! A test that stops a child by pid (`Child::kill`, or `wait_with_output` after it exits) leaves
//! that child's own children running: a stand-in tool `sh -c 'cat > /dev/null'` killed by pid
//! orphans its `cat`. nextest's `leak-timeout` catches a leftover that still holds the test's
//! output, not one that let go of it. [`spawn_group`] starts the child as the leader of a new
//! process group, and stopping it stops the whole group.

use std::io;
use std::process::{Child, Command, Output};

/// A child started by [`spawn_group`]. Dropping it kills the child and everything it started,
/// then reaps the child.
#[derive(Debug)]
pub struct GroupChild {
    child: Option<Child>,
}

/// Spawns `cmd` as the leader of a new process group (Unix), so stopping it also stops whatever
/// it started.
///
/// On other hosts the child is spawned normally and only it is killed on drop (a Windows Job
/// Object needs `unsafe`, which belongs in a boundary crate; see docs/unsafe-boundaries.md).
///
/// # Errors
/// What [`Command::spawn`] returns.
pub fn spawn_group(cmd: &mut Command) -> io::Result<GroupChild> {
    sys::new_group(cmd);
    Ok(GroupChild { child: Some(cmd.spawn()?) })
}

impl GroupChild {
    /// The child, to take its pipes or check on it.
    ///
    /// # Panics
    /// Never: the child is only taken by the methods that consume `self`.
    pub fn child(&mut self) -> &mut Child {
        self.child.as_mut().expect("present until consumed or dropped")
    }

    /// The child's process id, which is also its group's id on Unix.
    ///
    /// # Panics
    /// Never, as for [`GroupChild::child`].
    #[must_use]
    pub fn id(&self) -> u32 {
        self.child.as_ref().expect("present until consumed or dropped").id()
    }

    /// Waits for the child to exit and collects its output, then stops whatever it left running
    /// in its group.
    ///
    /// # Errors
    /// What [`Child::wait_with_output`] returns.
    ///
    /// # Panics
    /// Never, as for [`GroupChild::child`].
    pub fn wait_with_output(mut self) -> io::Result<Output> {
        let child = self.child.take().expect("present until consumed or dropped");
        let pgid = child.id();
        let out = child.wait_with_output();
        sys::kill_group(pgid);
        out
    }

    /// Kills the group and reaps the child.
    ///
    /// # Errors
    /// What [`Child::wait`] returns.
    pub fn kill(mut self) -> io::Result<()> {
        self.stop()
    }

    fn stop(&mut self) -> io::Result<()> {
        let Some(mut child) = self.child.take() else { return Ok(()) };
        sys::kill_group(child.id());
        // Covers hosts without groups, and a group kill that couldn't run.
        let _ = child.kill();
        child.wait().map(drop)
    }
}

impl Drop for GroupChild {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[cfg(unix)]
mod sys {
    use std::os::unix::process::CommandExt as _;
    use std::process::{Command, Stdio};

    pub(super) fn new_group(cmd: &mut Command) {
        cmd.process_group(0);
    }

    /// `kill -KILL -- -<pgid>`: std has no safe killpg, and the workspace forbids `unsafe`.
    /// An empty group (everything already exited) is not an error.
    #[expect(
        clippy::disallowed_methods,
        reason = "std has no safe killpg and the workspace forbids `unsafe`; test-only, once per stopped group"
    )]
    pub(super) fn kill_group(pgid: u32) {
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{pgid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(not(unix))]
mod sys {
    use std::process::Command;

    pub(super) fn new_group(_: &mut Command) {}

    pub(super) fn kill_group(_: u32) {}
}

#[cfg(all(test, unix))]
#[expect(clippy::disallowed_methods, reason = "the tests spawn a shell that starts a grandchild")]
mod tests {
    use super::*;
    use std::process::Stdio;

    /// The bug behind #69: a stand-in tool killed by pid orphans its child. With a group, the
    /// grandchild goes too.
    #[test]
    fn dropping_the_group_stops_a_grandchild() {
        use std::io::BufRead as _;
        let (closed, holder) = closed_when_holders_exit();
        let mut child =
            spawn_group(Command::new("sh").args(["-c", "sleep 600 & echo started; wait"]).stdout(Stdio::piped()).stderr(holder))
                .expect("spawn");
        let mut line = String::new();
        std::io::BufReader::new(child.child().stdout.take().expect("stdout")).read_line(&mut line).expect("read");
        assert_eq!(line.trim(), "started");
        drop(child);
        assert!(closed(), "the grandchild outlived the group");
    }

    #[test]
    fn wait_with_output_stops_what_the_child_left_behind() {
        let (closed, holder) = closed_when_holders_exit();
        // The shell exits at once and leaves `sleep` running in its group.
        let child = spawn_group(Command::new("sh").args(["-c", "sleep 600 >/dev/null & echo done"]).stdout(Stdio::piped()).stderr(holder))
            .expect("spawn");
        let out = child.wait_with_output().expect("output");
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "done");
        assert!(closed(), "the grandchild outlived wait_with_output");
    }

    /// A pipe whose write end goes to the child as stderr, which a background job keeps (unlike
    /// stdin). Every process holding it must exit before the read end sees EOF, so the returned
    /// check waits on that event. Bounded, so a leak fails the test instead of hanging it.
    fn closed_when_holders_exit() -> (impl FnOnce() -> bool, Stdio) {
        use std::io::Read as _;
        let (mut reader, writer) = std::io::pipe().expect("pipe");
        let closed = move || {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let mut sink = Vec::new();
                let _ = tx.send(reader.read_to_end(&mut sink).is_ok());
            });
            rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap_or(false)
        };
        (closed, writer.into())
    }
}
