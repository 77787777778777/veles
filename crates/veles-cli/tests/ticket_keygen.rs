//! `veles ticket keygen` for a signer nobody sits at. `veles signer run`
//! unlocks its key with the passphrase in the file SIGNER_PASSPHRASE_FILE
//! names (a podman secret, a systemd credential); `keygen` encrypts a new
//! key to the same file's passphrase when the variable is set, so that
//! signer is re-keyed without a terminal and without the passphrase ever
//! passing through a pipe on the host (deploy/README.md "Configuration").
//!
//! Hermetic: a scratch home, no gateway, no network. Each key made is
//! RSA-4096, a second or more in a test build.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Run `veles ticket keygen desk` in `root`, with `stdin` on its input.
fn keygen(root: &Path, passphrase_file: Option<&Path>, stdin: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_veles"));
    command
        .args(["ticket", "keygen", "desk"])
        .env("VELES_HOME", root.join("home"))
        .env("HOME", root)
        .env_remove("VELES_SESSION_PRINCIPAL")
        .env_remove("SIGNER_PASSPHRASE_FILE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(file) = passphrase_file {
        command.env("SIGNER_PASSPHRASE_FILE", file);
    }
    let mut child = command.spawn().expect("veles starts");
    // A run that refuses at once may be gone before this write: its
    // answer is what the test reads, so a closed pipe is not a failure.
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    child.wait_with_output().unwrap()
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Where `keygen` writes: `veles-signer/` beside the config directory.
fn key_file(root: &Path) -> PathBuf {
    root.join("veles-signer").join("desk.key")
}

fn scratch() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("home")).unwrap();
    root
}

#[test]
fn a_new_key_is_encrypted_to_the_passphrase_file_with_nobody_at_a_terminal() {
    let root = scratch();
    let file = root.path().join("passphrase");
    std::fs::write(&file, "the file's passphrase\n").unwrap();

    // Nothing on stdin: a terminal prompt would read two empty lines.
    let output = keygen(root.path(), Some(&file), "");
    assert!(output.status.success(), "{}", text(&output));
    let printed = text(&output);
    assert!(printed.contains("rsa4096:"), "{printed}");
    assert!(
        printed.contains(&file.display().to_string()),
        "the answer does not say whose passphrase the key has: {printed}"
    );
    assert!(
        !printed.contains("the file's passphrase"),
        "the passphrase was printed: {printed}"
    );
    // The line end is the file's, not the passphrase's: `signer run`
    // strips it the same way.
    veles_core::ticket::load_key(&key_file(root.path()), "the file's passphrase")
        .expect("the key opens with the file's passphrase");
}

#[test]
fn the_passphrase_file_wins_over_what_is_typed() {
    let root = scratch();
    let file = root.path().join("passphrase");
    std::fs::write(&file, "the file's passphrase").unwrap();

    let output = keygen(
        root.path(),
        Some(&file),
        "typed passphrase\ntyped passphrase\n",
    );
    assert!(output.status.success(), "{}", text(&output));
    let key = key_file(root.path());
    veles_core::ticket::load_key(&key, "the file's passphrase").expect("the file's passphrase");
    assert!(veles_core::ticket::load_key(&key, "typed passphrase").is_err());
}

#[test]
fn a_passphrase_file_that_cannot_serve_writes_no_key() {
    // Missing: refused naming the file.
    let root = scratch();
    let missing = root.path().join("no-such-file");
    let output = keygen(
        root.path(),
        Some(&missing),
        "typed passphrase\ntyped passphrase\n",
    );
    assert!(!output.status.success(), "{}", text(&output));
    assert!(
        text(&output).contains(&missing.display().to_string()),
        "{}",
        text(&output)
    );
    assert!(!key_file(root.path()).exists());

    // Empty: a key under an empty passphrase is never written, and what
    // was typed does not stand in for the file.
    let root = scratch();
    let empty = root.path().join("passphrase");
    std::fs::write(&empty, "\n").unwrap();
    let output = keygen(
        root.path(),
        Some(&empty),
        "typed passphrase\ntyped passphrase\n",
    );
    assert!(!output.status.success(), "{}", text(&output));
    assert!(
        text(&output).contains("at least 8 characters"),
        "{}",
        text(&output)
    );
    assert!(!key_file(root.path()).exists());
}

#[test]
fn without_the_variable_the_passphrase_is_asked_for_twice() {
    let root = scratch();
    let output = keygen(root.path(), None, "typed passphrase\ntyped passphrase\n");
    assert!(output.status.success(), "{}", text(&output));
    veles_core::ticket::load_key(&key_file(root.path()), "typed passphrase").expect("typed");

    // Two different answers write nothing.
    let root = scratch();
    let output = keygen(root.path(), None, "typed passphrase\nanother passphrase\n");
    assert!(!output.status.success(), "{}", text(&output));
    assert!(text(&output).contains("differ"), "{}", text(&output));
    assert!(!key_file(root.path()).exists());
}
