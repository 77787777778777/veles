#!/bin/sh
# scripts/cargo-test-runner.sh — cargo's runner on Linux (.cargo/config.toml):
# a test binary keeps its scratch files in RAM, and it never sees the home
# of whoever runs it.
#
# WHY THE TEMP DIRECTORY. Most tests make a scratch home with a SQLite
# store in the temp directory. `nix develop` sets TMPDIR to a directory
# under /tmp, which is on disk here, so a bare `cargo test -p veles-core
# --lib` syncs thousands of little databases to disk: 68 minutes on
# 2026-11-11 with the disk busy, against 157 seconds for the same 2,411
# tests in RAM (default threads). scripts/precommit.sh and the flake's test
# derivation have always pointed TMPDIR at /dev/shm; a plain `cargo test`
# did not, and that is what people and agents type.
#
# WHY THE HOME (HANDOFF pitfall 397). A test's scratch home ends with its
# fixture; what the test left running (a background thread, a late store
# open) then resolves its directories from the process environment, which
# was the developer's own ~/.config/veles. For months that was a stray
# read. On 2026-12-08 it was 0.3.1's one-way vault migration, run against
# the laptop's real vault by the gate. `nix flake check` never had the
# problem: its sandbox has no home.
#
# WHAT IT DOES. For a cargo TEST binary (target/<profile>/deps/<name>-<hash>)
# it makes one scratch directory, removed when the binary exits, so what a
# test leaks does not pile up (2.3 GB had by 2026-09-28, the reason
# precommit.sh uses a per-run directory too):
#   - HOME is <scratch>/home, and the variables that name a veles or XDG
#     directory are unset. CARGO_HOME and RUSTUP_HOME keep naming the
#     caller's, for a test that builds something. VELES_TEST_REAL_HOME=1
#     leaves all of that alone, for the rare test that must see the real
#     home; say why where you set it.
#   - TMPDIR is the scratch directory itself when the caller's TMPDIR is
#     not on tmpfs and /dev/shm is writable. A TMPDIR that is tmpfs
#     already (the gate's) is kept, and the scratch directory is made
#     inside it. VELES_TEST_TMP_ON_DISK=1 keeps a disk TMPDIR, for a test
#     that must see a real disk.
# Everything else runs untouched: `cargo run`, examples, a build script.
case "$1" in
    */deps/*) ;;
    *) exec "$@" ;;
esac

move_tmp=1
[ -z "${VELES_TEST_TMP_ON_DISK:-}" ] || move_tmp=
[ -d /dev/shm ] && [ -w /dev/shm ] || move_tmp=
fs=$(stat -f -c %T "${TMPDIR:-/tmp}" 2>/dev/null) || fs=
[ "$fs" != tmpfs ] || move_tmp=
own_home=1
[ -z "${VELES_TEST_REAL_HOME:-}" ] || own_home=
[ -n "$move_tmp$own_home" ] || exec "$@"

base=${TMPDIR:-/tmp}
[ -z "$move_tmp" ] || base=/dev/shm
d=$(mktemp -d "$base/veles-test.XXXXXX") || {
    # Without a scratch directory the temp directory can stay where it
    # is; the home cannot.
    [ -n "$own_home" ] || exec "$@"
    echo "cargo-test-runner: cannot make a scratch directory under $base, and a test must not run in the caller's home (VELES_TEST_REAL_HOME=1 allows it)" >&2
    exit 1
}
trap 'rm -rf "$d"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP
if [ -n "$own_home" ]; then
    CARGO_HOME=${CARGO_HOME:-$HOME/.cargo}
    RUSTUP_HOME=${RUSTUP_HOME:-$HOME/.rustup}
    export CARGO_HOME RUSTUP_HOME
    mkdir "$d/home" || exit 1
    HOME=$d/home
    export HOME
    unset VELES_HOME VELES_VAULT_DIR VELES_PROFILE \
        XDG_CONFIG_HOME XDG_DATA_HOME XDG_CACHE_HOME XDG_STATE_HOME
fi
if [ -n "$move_tmp" ]; then
    TMPDIR=$d
    export TMPDIR
fi
"$@"
exit $?
