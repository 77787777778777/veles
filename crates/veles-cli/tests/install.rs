//! Exercise the actual installer command in an isolated process home.
//! No live gateway, network, model, user config, or installation is used.

use assert_cmd::Command;

fn command(home: &std::path::Path) -> Command {
    let mut command = Command::cargo_bin("veles").unwrap();
    command
        .env("VELES_HOME", home)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("xdg-config"))
        .env("XDG_DATA_HOME", home.join("xdg-data"))
        .env("XDG_CACHE_HOME", home.join("xdg-cache"))
        .env_remove("VELES_MODULE_PATH")
        .env_remove("VELES_PLUGIN_PATH")
        .env_remove("VELES_TEST_RELEASE_KEY")
        .env_remove("VELES_TEST_RELEASE_UNIX_SOCKET")
        .env_remove("DESKTOP_BEARER_TOKEN");
    command
}

fn process_root(home: &std::path::Path) -> std::path::PathBuf {
    home.join("process-plugins/echo")
}

fn fixture(home: &std::path::Path) {
    let root = process_root(home);
    std::fs::create_dir_all(&root).unwrap();
    // Use the real cross-platform process plugin, not a Unix shell
    // fixture that cannot be spawned by native Windows.
    std::fs::copy(
        veles_core::testenv::process_plugin_echo(),
        root.join("plugin"),
    )
    .unwrap();
    std::fs::write(
        root.join("plugin.toml"),
        "name = \"echo\"\nkind = \"process\"\nentry = \"plugin\"\n",
    )
    .unwrap();
}

#[test]
fn configure_refusal_writes_nothing_and_yes_applies_the_reviewed_plan() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    fixture(home);
    let answers = home.join("answers.json");
    std::fs::write(&answers, r#"{"platforms.echo.rooms.fail_start":true}"#).unwrap();

    command(home)
        .args(["install", "configure", "echo", "--answers"])
        .arg(&answers)
        .write_stdin("no\n")
        .assert()
        .success();
    assert!(
        !home.join("config.toml").exists(),
        "preview without --yes wrote a config"
    );
    assert!(
        !home.join("install.toml").exists(),
        "refusal recorded an install"
    );

    let config_text = "# preserve this comment\n[agent]\nuser_agent = \"unchanged\"\n";
    std::fs::write(home.join("config.toml"), config_text).unwrap();
    command(home)
        .args(["install", "configure", "echo", "--answers"])
        .arg(&answers)
        .arg("--yes")
        .assert()
        .success();
    let config = std::fs::read_to_string(home.join("config.toml")).unwrap();
    assert!(config.contains("preserve this comment"), "{config}");
    assert!(config.contains("user_agent = \"unchanged\""), "{config}");
    assert!(config.contains("fail_start = true"), "{config}");
    assert!(home.join("install.toml").exists());

    // The reviewed component path also binds its bytes at apply. This
    // fixture is deliberately discovered only through the managed root,
    // not the caller's process plugin search path.
    let manifest = home.join("process-plugins/echo/plugin.toml");
    let before = std::fs::read(&manifest).unwrap();
    command(home)
        .args(["install", "component", "echo"])
        .write_stdin("no\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("cancelled"));
    assert_eq!(std::fs::read(&manifest).unwrap(), before);
}

#[cfg(unix)]
use veles_install::test_support::{
    fixture as signed_bundle_fixture, fixture_with_info as signed_bundle_fixture_with_info, Case,
    Release,
};

#[cfg(unix)]
fn assert_no_signed_staging(home: &std::path::Path) {
    let root = home.join("install-sources/.signed-download-staging");
    assert!(
        !root.exists() || std::fs::read_dir(root).unwrap().next().is_none(),
        "the staging parent may remain, but no downloaded archive or plan may remain"
    );
}

/// `veles install download` of the fixture release, trusting its
/// throwaway key. No PATH: no external program may take part.
#[cfg(unix)]
fn download(home: &std::path::Path, release: &Release, yes: bool) -> assert_cmd::assert::Assert {
    let mut command = command(home);
    command
        .env("PATH", home.join("no-programs"))
        .env("VELES_TEST_RELEASE_UNIX_SOCKET", &release.socket)
        .env("VELES_TEST_RELEASE_KEY", &release.key)
        .args([
            "install",
            "download",
            "--release",
            &release.base,
            "--repository",
            "77787777778777/veles",
            "--tag",
            "v1.0.0",
            "--commit",
            "abcdef1234567890abcdef1234567890abcdef12",
        ]);
    if yes {
        command.arg("--yes");
    } else {
        command.write_stdin("no\n");
    }
    command.assert()
}

#[cfg(unix)]
fn requests(home: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(home.join("release-requests"))
        .unwrap_or_default()
        .lines()
        .map(|line| line.rsplit('/').next().unwrap().to_owned())
        .collect()
}

#[cfg(unix)]
fn assert_refused(home: &std::path::Path, case: Case, refusal: &str) {
    let release = signed_bundle_fixture(home, case);
    download(home, &release, true)
        .failure()
        .stderr(predicates::str::contains(refusal));
    assert!(!home.join("install/current").exists());
    assert!(!home.join("install.toml").exists());
    assert_no_signed_staging(home);
}

#[cfg(unix)]
#[test]
fn a_signed_download_is_verified_before_the_existing_bundle_install() {
    let temp = tempfile::tempdir().unwrap();
    let release = signed_bundle_fixture(temp.path(), Case::Good);
    download(temp.path(), &release, true).success();
    assert_eq!(
        std::fs::read_to_string(temp.path().join("install/current/bin/veles")).unwrap(),
        "signed fixture\n"
    );
    command(temp.path())
        .args(["install", "verify"])
        .assert()
        .success();
    // The signed list and its signature come first; nothing else is asked
    // for (the licence is listed but not needed).
    assert_eq!(
        requests(temp.path()),
        [
            "SHA256SUMS",
            "SHA256SUMS.rsa4096.sig",
            "release-manifest.json",
            "veles-1.0.0-abcdef1-linux-x86_64.tar.zst"
        ]
        .map(|name| name.replace("x86_64", std::env::consts::ARCH))
    );
    assert_no_signed_staging(temp.path());
    command(temp.path())
        .args(["install", "download", "--release", &release.base, "--yes"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "explicit repository, tag and source commit",
        ));
}

#[cfg(unix)]
#[test]
fn the_pinned_release_key_does_not_trust_a_throwaway_signature() {
    // The same good fixture release, without the test-only key: the
    // binary's compiled-in release key refuses it.
    let temp = tempfile::tempdir().unwrap();
    let release = signed_bundle_fixture(temp.path(), Case::Good);
    command(temp.path())
        .env("PATH", temp.path().join("no-programs"))
        .env("VELES_TEST_RELEASE_UNIX_SOCKET", &release.socket)
        .args([
            "install",
            "download",
            "--release",
            &release.base,
            "--repository",
            "77787777778777/veles",
            "--tag",
            "v1.0.0",
            "--commit",
            "abcdef1234567890abcdef1234567890abcdef12",
            "--yes",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("does not verify SHA256SUMS"));
    assert!(!temp.path().join("install/current").exists());
    assert_no_signed_staging(temp.path());
}

#[cfg(unix)]
#[test]
fn a_signed_archive_for_a_different_version_is_not_selected() {
    let temp = tempfile::tempdir().unwrap();
    let release =
        signed_bundle_fixture_with_info(temp.path(), Case::Good, "2.0.0", "2.0.0", "abcdef1");
    download(temp.path(), &release, true)
        .failure()
        .stderr(predicates::str::contains(
            "manifest version does not match release tag",
        ));
    assert!(!temp.path().join("install/current").exists());
    assert!(!temp.path().join("install.toml").exists());
}

#[cfg(unix)]
#[test]
fn embedded_bundle_identity_must_match_the_signed_manifest_and_source() {
    let temp = tempfile::tempdir().unwrap();
    let release =
        signed_bundle_fixture_with_info(temp.path(), Case::Good, "1.0.0", "2.0.0", "0000000");
    download(temp.path(), &release, true)
        .failure()
        .stderr(predicates::str::contains(
            "bundle metadata differs from signed release identity",
        ));
    assert!(!temp.path().join("install/current").exists());
    assert!(!temp.path().join("install.toml").exists());
    assert_no_signed_staging(temp.path());
}

#[cfg(unix)]
#[test]
fn a_release_signed_by_another_key_cannot_be_installed_or_left_as_a_reviewed_source() {
    let temp = tempfile::tempdir().unwrap();
    assert_refused(temp.path(), Case::SignedByOtherKey, "does not verify");
    // Refused at the signature: nothing the list names was fetched.
    assert_eq!(
        requests(temp.path()),
        ["SHA256SUMS", "SHA256SUMS.rsa4096.sig"]
    );
    // The lock file is a persistent mutex anchor, not an installation
    // or downloaded artifact. It may exist after the rejected operation.
}

#[cfg(unix)]
#[test]
fn a_release_without_the_rsa_signature_is_refused_as_older_than_0_3_1() {
    let temp = tempfile::tempdir().unwrap();
    assert_refused(
        temp.path(),
        Case::NoSignature,
        "releases before 0.3.1 were signed with Sigstore, and this veles does not check those",
    );
}

#[cfg(unix)]
#[test]
fn an_archive_the_signed_sums_do_not_list_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    assert_refused(
        temp.path(),
        Case::ArchiveUnlisted,
        "is not listed in the signed SHA256SUMS",
    );
}

#[cfg(unix)]
#[test]
fn a_manifest_other_than_the_listed_one_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    assert_refused(
        temp.path(),
        Case::ManifestChanged,
        "release-manifest.json: its bytes differ from the signed SHA256SUMS",
    );
}

#[cfg(unix)]
#[test]
fn a_manifest_that_contradicts_the_signed_sums_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    assert_refused(
        temp.path(),
        Case::ManifestDisagrees,
        "the manifest and the signed SHA256SUMS disagree",
    );
    // Refused before the archive is fetched.
    assert!(!requests(temp.path())
        .iter()
        .any(|r| r.ends_with(".tar.zst")));
}

#[cfg(unix)]
#[test]
fn a_digest_mismatch_is_refused_even_when_the_signature_is_good() {
    let temp = tempfile::tempdir().unwrap();
    assert_refused(
        temp.path(),
        Case::ArchiveChanged,
        "bytes differ from the signed SHA256SUMS",
    );
}

#[cfg(unix)]
#[test]
fn declining_the_verified_preview_leaves_no_install_or_staged_download() {
    let temp = tempfile::tempdir().unwrap();
    let release = signed_bundle_fixture(temp.path(), Case::Good);
    download(temp.path(), &release, false)
        .failure()
        .stderr(predicates::str::contains("cancelled"));
    assert!(!temp.path().join("install/current").exists());
    assert!(!temp.path().join("install.toml").exists());
    assert_no_signed_staging(temp.path());
}

#[test]
fn install_state_and_verify_are_real_cli_commands_not_api_only() {
    let temp = tempfile::tempdir().unwrap();
    command(temp.path())
        .args(["install", "state"])
        .assert()
        .success();
    command(temp.path())
        .args(["install", "verify"])
        .assert()
        .success();
    command(temp.path())
        .args(["install", "rollback", "echo", "--yes"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("not installed"));
}
