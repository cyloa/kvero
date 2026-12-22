//! The argument Kvero starts itself with to ask for the system's file dialog
//! (`kvero_platform::picker`): the binary answers it before anything else, so that such a
//! process opens no window, reads no file of the user's and talks to no one until it is told
//! what to ask for. What it asks and answers is tested in the platform crate, on a bus of the
//! test's own.
#![cfg(target_os = "linux")]

use std::process::{Command, Stdio};

/// With nothing on its input (the app that started it is gone) it ends at once, without a word.
#[test]
fn the_helper_ends_with_its_input() {
    let dir = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_kvero"));
    kvero_testkit::isolated(&mut cmd, dir.path());
    cmd.env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", dir.path().join("no-bus").display()));
    let out = cmd.arg("--file-dialog-helper").stdin(Stdio::null()).output().expect("run kvero");
    assert_eq!((out.status.code(), out.stdout.as_slice(), out.stderr.as_slice()), (Some(0), &b""[..], &b""[..]));
}

/// Only that argument alone is the helper's; with another one it is a mistake like any.
#[test]
fn another_argument_beside_it_is_a_mistake() {
    let dir = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_kvero"));
    kvero_testkit::isolated(&mut cmd, dir.path());
    let out = cmd.args(["--file-dialog-helper", "x"]).stdin(Stdio::null()).output().expect("run kvero");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).starts_with("usage: kvero"));
}
