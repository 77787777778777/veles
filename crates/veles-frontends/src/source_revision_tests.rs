//! The source revision a development build reports (/api/health, which
//! fleet deploy preflight and verify read) must follow the checkout it
//! was built from. build.rs only watched VELES_SOURCE_REVISION, and once
//! a build script prints a rerun-if line cargo stops rerunning it on
//! package changes: a clean build at X kept stamping X after later edits
//! and commits. This drives the real build.rs through cargo in a scratch
//! repository: stamp, edit, rebuild, commit, rebuild.

use std::path::Path;
use std::process::Command;

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=probe",
            "-c",
            "user.email=probe@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(root)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Build and run the probe; it prints the revision its build stamped.
fn stamped(root: &Path, scratch: &Path) -> String {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = Command::new(cargo)
        .args(["run", "--quiet", "--offline", "--manifest-path"])
        .arg(root.join("crates/probe/Cargo.toml"))
        .env("CARGO_TARGET_DIR", scratch.join("target"))
        // Keep the normal cached registry: --offline with an empty Cargo
        // home cannot resolve the build script's dependencies. The
        // scratch repository and target remain isolated; no network is
        // allowed by --offline.
        // The nix test derivation exports the flake's revision; the
        // probe is the local-checkout path, which never sees it.
        .env_remove("VELES_SOURCE_REVISION")
        .output()
        .expect("cargo runs");
    assert!(out.status.success(), "probe build: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn a_development_build_restamps_its_revision_after_edits_and_commits() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().join("repo");
    let probe = root.join("crates/probe");
    std::fs::create_dir_all(probe.join("src")).unwrap();
    std::fs::write(
        probe.join("Cargo.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[workspace]\n\n[build-dependencies]\nblake3 = \"1\"\n",
    )
    .unwrap();
    std::fs::write(probe.join("build.rs"), include_str!("../build.rs")).unwrap();
    let main = "fn main() { print!(\"{}\", env!(\"VELES_SOURCE_REVISION\")); }\n";
    std::fs::write(probe.join("src/main.rs"), main).unwrap();
    std::fs::write(root.join(".gitignore"), "/target\n").unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "first"]);
    let first = git(&root, &["rev-parse", "HEAD"]);
    assert_eq!(
        stamped(&root, scratch.path()),
        first,
        "a clean build is exact"
    );

    // An edit after that clean build: the binary is no longer the
    // commit, and must not claim to be.
    std::fs::write(probe.join("src/main.rs"), format!("// edited\n{main}")).unwrap();
    let edited = stamped(&root, scratch.path());
    let expected_prefix = format!("{}-dirty-", &first[..8]);
    assert!(
        edited.starts_with(&expected_prefix)
            && edited.len() == expected_prefix.len() + 12
            && edited[expected_prefix.len()..]
                .bytes()
                .all(|b| b.is_ascii_hexdigit()),
        "a dirty build names its base commit and a short source checksum: {edited}"
    );
    std::fs::write(
        probe.join("src/main.rs"),
        format!("// edited again\n{main}"),
    )
    .unwrap();
    let edited_again = stamped(&root, scratch.path());
    assert_ne!(
        edited, edited_again,
        "the checksum changes with the tracked source, not just the fact it is dirty"
    );
    std::fs::write(root.join("untracked.txt"), "not part of the source\n").unwrap();
    assert_eq!(
        stamped(&root, scratch.path()),
        edited_again,
        "untracked build output does not change the tracked-source checksum"
    );
    std::fs::remove_file(root.join("untracked.txt")).unwrap();
    git(&root, &["add", "crates/probe/src/main.rs"]);
    assert_eq!(
        stamped(&root, scratch.path()),
        edited_again,
        "an identical staged patch has the same source identity"
    );

    // Committing the edit makes the tree clean again, at a NEW commit.
    git(&root, &["commit", "-q", "-am", "second"]);
    let second = git(&root, &["rev-parse", "HEAD"]);
    assert_ne!(first, second);
    assert_eq!(
        stamped(&root, scratch.path()),
        second,
        "the new commit, not the first"
    );
}

/// Build and run a probe that prints the development commit its build
/// says the tree was exported from (empty: none).
fn snapshot_stamped(root: &Path, scratch: &Path, env: Option<&str>) -> String {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut cmd = Command::new(cargo);
    cmd.args(["run", "--quiet", "--offline", "--manifest-path"])
        .arg(root.join("crates/probe/Cargo.toml"))
        .env("CARGO_TARGET_DIR", scratch.join("target"))
        .env_remove("VELES_SOURCE_REVISION")
        .env_remove("VELES_SNAPSHOT_OF");
    if let Some(value) = env {
        cmd.env("VELES_SNAPSHOT_OF", value);
    }
    let out = cmd.output().expect("cargo runs");
    assert!(out.status.success(), "probe build: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A published tree is an export of the development tree, with commit
/// ids of its own: its builds reported a revision no development build
/// can share, so a fleet of published and development builds of one
/// release could never be called consistent (fleet_obs::consistency).
/// The export writes the development commit into `SNAPSHOT_OF` at the
/// root of the tree (scripts/release/export-public.sh), and the build
/// stamps it: from the file in a plain cargo build, from the environment
/// where the flake passes it. A tree without the file names nothing, and
/// neither does a file that is not a commit id.
#[test]
fn a_build_of_an_exported_tree_names_the_commit_it_was_exported_from() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().join("repo");
    let probe = root.join("crates/probe");
    std::fs::create_dir_all(probe.join("src")).unwrap();
    std::fs::write(
        probe.join("Cargo.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[workspace]\n\n[build-dependencies]\nblake3 = \"1\"\n",
    )
    .unwrap();
    std::fs::write(probe.join("build.rs"), include_str!("../build.rs")).unwrap();
    std::fs::write(
        probe.join("src/main.rs"),
        "fn main() { print!(\"{}\", option_env!(\"VELES_SNAPSHOT_OF\").unwrap_or(\"unset\")); }\n",
    )
    .unwrap();
    std::fs::write(root.join(".gitignore"), "/target\n").unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "the development tree"]);
    assert_eq!(
        snapshot_stamped(&root, scratch.path(), None),
        "",
        "a development tree was exported from nothing"
    );

    // The export: the same tree plus the marker, committed.
    let dev = "0123456789abcdef0123456789abcdef01234567";
    std::fs::write(root.join("SNAPSHOT_OF"), format!("{dev}\n")).unwrap();
    git(&root, &["add", "SNAPSHOT_OF"]);
    git(&root, &["commit", "-q", "-m", "the published snapshot"]);
    assert_eq!(snapshot_stamped(&root, scratch.path(), None), dev);

    // The next release's export replaces it.
    let next = "89abcdef0123456789abcdef0123456789abcdef";
    std::fs::write(root.join("SNAPSHOT_OF"), format!("{next}\n")).unwrap();
    git(&root, &["commit", "-q", "-am", "the next snapshot"]);
    assert_eq!(snapshot_stamped(&root, scratch.path(), None), next);

    // The flake's sandbox has no such file; it passes the value.
    assert_eq!(snapshot_stamped(&root, scratch.path(), Some(dev)), dev);

    // Anything that is not a commit id names nothing.
    std::fs::write(root.join("SNAPSHOT_OF"), "see the release notes\n").unwrap();
    git(&root, &["commit", "-q", "-am", "not a commit id"]);
    assert_eq!(snapshot_stamped(&root, scratch.path(), None), "");
}
