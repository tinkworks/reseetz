//! Test support shared by every crate's tests (a dev-dependency; never in a shipped binary).
//!
//! A test's files go in a [`Scratch`] directory, which is removed when it drops, on a panic too.
//! A trailing `remove_dir_all` at the end of a test is skipped by any assertion that fails first,
//! and a directory named after the process id alone is reused by a later run with the same id,
//! stale files and all. Every scratch directory starts with [`PREFIX`], so a leak check can find
//! what a test left behind. A child that may start children of its own goes through
//! [`spawn_group`], so stopping it stops them too.

mod erk;
mod group;

pub use erk::erk_report;
pub use group::{GroupChild, spawn_group};

use std::io::ErrorKind;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The start of every scratch directory's name.
pub const PREFIX: &str = "reseetz-test-";

/// A fresh, empty directory, removed with everything in it when this drops.
#[derive(Debug)]
pub struct Scratch {
    path: PathBuf,
}

impl Scratch {
    /// A new directory under the system temp directory; `tag` names the test, for a reader.
    ///
    /// # Panics
    /// If the directory can't be created (a test can't run without it).
    #[must_use]
    #[expect(clippy::disallowed_methods, reason = "the one place a test's temp directory comes from")]
    pub fn new(tag: &str) -> Scratch {
        Scratch::under(&std::env::temp_dir(), tag)
    }

    /// A new directory with a short path, for Unix sockets: macOS caps a socket path at 104
    /// bytes, and its temp directory is a long `/var/folders/...` path. Under `/tmp` on Unix;
    /// elsewhere the same as [`Scratch::new`].
    ///
    /// # Panics
    /// If the directory can't be created.
    #[must_use]
    pub fn short(tag: &str) -> Scratch {
        if cfg!(unix) { Scratch::under(Path::new("/tmp"), tag) } else { Scratch::new(tag) }
    }

    /// A new directory under `root`.
    ///
    /// # Panics
    /// If the directory can't be created.
    #[must_use]
    pub fn under(root: &Path, tag: &str) -> Scratch {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let pid = std::process::id();
        loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!("{PREFIX}{tag}-{pid}-{n}"));
            // `create_dir` claims the name atomically: a directory a crashed run with the same
            // process id left behind is skipped, never reused.
            match std::fs::create_dir(&path) {
                Ok(()) => return Scratch { path },
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(e) => panic!("create scratch dir {}: {e}", path.display()),
            }
        }
    }

    /// The directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Deref for Scratch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_scratch_is_new_empty_and_removed_on_drop() {
        let a = Scratch::new("kit");
        let b = Scratch::new("kit");
        assert_ne!(a.path(), b.path());
        assert!(a.file_name().is_some_and(|n| n.to_string_lossy().starts_with(PREFIX)));
        assert_eq!(std::fs::read_dir(&a).map(Iterator::count).ok(), Some(0));
        std::fs::create_dir_all(a.join("nested/deeper")).expect("mkdir");
        std::fs::write(a.join("nested/deeper/f"), "x").expect("write");
        let gone = a.to_path_buf();
        drop(a);
        assert!(!gone.exists());
        drop(b);
    }

    #[test]
    fn a_panicking_test_still_removes_its_scratch() {
        let path = std::panic::catch_unwind(|| {
            let s = Scratch::new("kit-panic");
            std::fs::write(s.join("f"), "x").expect("write");
            let path = s.to_path_buf();
            std::panic::resume_unwind(Box::new(path));
        })
        .expect_err("the closure panics");
        let path = path.downcast::<PathBuf>().expect("the path");
        assert!(!path.exists(), "{} survived the panic", path.display());
    }

    #[test]
    fn a_leftover_with_the_same_name_is_skipped_not_reused() {
        let root = Scratch::new("kit-root");
        // What a crashed run with this process id would have left: every next name taken.
        let pid = std::process::id();
        let next = (0..64).map(|n| root.join(format!("{PREFIX}t-{pid}-{n}"))).collect::<Vec<_>>();
        for p in &next {
            std::fs::create_dir(p).expect("mkdir");
            std::fs::write(p.join("stale"), "x").expect("write");
        }
        let s = Scratch::under(&root, "t");
        assert_eq!(std::fs::read_dir(&s).map(Iterator::count).ok(), Some(0), "fresh, not a leftover");
    }

    #[test]
    fn short_paths_fit_a_unix_socket() {
        let s = Scratch::short("sock");
        assert!(s.join("x.sock").as_os_str().len() < 100, "{}", s.display());
    }
}
