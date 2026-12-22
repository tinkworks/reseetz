//! Running a real erk in a test that is told where one is. erk is no dependency (docs/erk.md, "The
//! sample"), so such a test runs by hand.

use std::ffi::OsStr;
use std::io::Read as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use crate::spawn_group;

/// The report of `erk redact --json` on `text`, named `source`, without its line end. `dir` is the test's
/// scratch directory; erk's own state goes there too, so it reads none of the user's known secrets.
///
/// # Panics
/// If erk can't run, fails, or takes more than a minute.
#[must_use]
#[expect(clippy::disallowed_methods, reason = "erk's command line is what the contract is with")]
pub fn erk_report(erk: &OsStr, dir: &Path, source: &str, text: &str) -> String {
    let file = dir.join(source);
    std::fs::create_dir_all(dir.join("state")).expect("create erk's state directory");
    std::fs::write(&file, text).expect("write the text for erk");
    let args = ["redact", "--json", "--state-dir", "state", source];
    let mut child = spawn_group(Command::new(erk).args(args).current_dir(dir).stdout(Stdio::piped())).expect("run erk");
    let mut stdout = child.child().stdout.take().expect("a pipe");
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let mut out = String::new();
        let read = stdout.read_to_string(&mut out).map(|_| out);
        let _ = send.send(read);
    });
    // On a timeout the panic drops `child`, which stops erk and ends the thread.
    let out = receive.recv_timeout(Duration::from_secs(60)).expect("erk took more than a minute").expect("erk writes text");
    let status = child.child().wait().expect("erk ends");
    assert!(status.code().is_some_and(|code| code < 2), "erk failed on {source}");
    std::fs::remove_file(&file).expect("remove the text for erk");
    out.trim_end().to_owned()
}
