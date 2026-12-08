#!/usr/bin/env bash
# shellcheck disable=SC2015 # `a && b || fail` is meant: fail if either check fails
# scripts/install/test-install.sh — the release installer against a fixture
# release served over loopback HTTP (scripts/install/fixture-release.sh).
#
#   nix shell nixpkgs#socat -c bash scripts/install/test-install.sh
#
# Real install.sh, real curl/tar/zstd/sha256sum, a GitHub-shaped server
# (latest redirect, CDN redirect). The bundle is a stub whose bin/veles
# records what it is asked to do and performs `install bundle` the way
# the real one lays it out (releases/<id>, `current`).
#
# Signatures are real: each fixture release is signed by a COPY of
# scripts/release/sign-release.sh with a throwaway RSA-4096 key, and the
# installer under test is a copy of install.sh whose VELES_RELEASE_KEYS
# block holds that key's public half (the real script trusts only the
# real release key, and case 7 shows it refusing the fixture). openssl is
# real too; VELES_TEST_OPENSSL="BIN..." runs the signature cases with each
# of several (OpenSSL 1.1, 3, LibreSSL), default the one on PATH.
# The real artifact on real distributions: scripts/release/install-smoke.sh.
set -euo pipefail
cd "$(dirname "$0")/../.."
repo_root=$PWD
for tool in socat curl tar zstd sha256sum openssl jq; do command -v "$tool" >/dev/null || { echo "$tool required" >&2; exit 2; }; done
t=$(mktemp -d "${TMPDIR:-/tmp}/veles-install-test.XXXXXX")
server=""
cleanup() { [[ -z $server ]] || kill "$server" 2>/dev/null || true; rm -rf "$t"; }
trap cleanup EXIT
cpu=$(uname -m); [[ $cpu == amd64 ]] && cpu=x86_64; [[ $cpu == arm64 ]] && cpu=aarch64
repo=77787777778777/veles
openssls=${VELES_TEST_OPENSSL:-$(command -v openssl)}

# Throwaway keys: A signs the fixtures and is the test copy's release key;
# B is any other RSA-4096 key.
for k in a b; do
    openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:4096 -out "$t/$k.pem" 2>/dev/null
    openssl pkey -in "$t/$k.pem" -pubout -out "$t/$k.pub.pem"
done
mkdir -p "$t/signer/scripts/release"
\cp scripts/release/sign-release.sh "$t/signer/scripts/release/"
\cp "$t/a.pub.pem" "$t/signer/scripts/release/release-key-rsa4096.pub.pem"
# install.sh with its key block holding A instead of the release key.
awk -v key="$t/a.pub.pem" '
    skip && $0 == "VELES_RELEASE_KEYS" { skip = 0 }
    !skip { print }
    $0 == "    cat <<\047VELES_RELEASE_KEYS\047" { while ((getline line < key) > 0) print line; skip = 1 }
' scripts/install/install.sh >"$t/install.sh"
grep -qF "$(sed -n 2p "$t/a.pub.pem")" "$t/install.sh" && ! grep -qF "$(sed -n 2p scripts/release/release-key-rsa4096.pub.pem)" "$t/install.sh" \
    || { echo "could not substitute the key block of install.sh" >&2; exit 1; }

# Tool directory: exactly what the installer needs, so a host openssl never
# leaks into the "no openssl" cases; $t/ssl holds the openssl under test.
mkdir -p "$t/tools" "$t/ssl"
for tool in sh bash env curl tar zstd sha256sum awk sed grep mktemp readlink tr cat chmod mkdir rm mv cp ln \
            dirname basename uname id sort head tail wc timeout printf stat date touch cut; do
    p=$(command -v "$tool") && ln -s "$p" "$t/tools/$tool"
done

make_release() { # VERSION REVISION
    local v=$1 r=$2 tree=$t/tree-$1 dir=$t/srv/download/v$1
    mkdir -p "$tree/bin" "$dir"
    cat >"$tree/bin/veles" <<'SH'
#!/bin/sh
printf 'payload %s\n' "$*" >>"$VELES_TEST_LOG"
case "$1" in
  install)
    [ "$2" = bundle ] && [ "$4" = --yes ] || exit 9
    id=$(sed -n 's/.*"version":"\([^"]*\)".*"revision":"\([^"]*\)".*/\1-\2/p' "$3/BUNDLE-INFO.json")
    root=$VELES_HOME/install
    mkdir -p "$root/releases"
    [ -e "$root/releases/$id" ] || { cp -a "$3" "$root/releases/$id" && chmod -R u+w "$root/releases/$id"; }
    ln -sfn "$root/releases/$id" "$root/current.tmp" && mv -Tf "$root/current.tmp" "$root/current"
    echo '{"ok":true}' ;;
  --version) here=$(dirname "$0"); sed -n 's/.*"version":"\([^"]*\)".*/veles \1/p' "$here/../BUNDLE-INFO.json" ;;
  doctor) echo 'doctor fixture' ;;
  *) echo "unexpected $*" >&2; exit 9 ;;
esac
SH
    chmod 755 "$tree/bin/veles"
    printf '{"name":"veles","version":"%s","revision":"%s","architecture":"%s"}\n' "$v" "$r" "$cpu" >"$tree/BUNDLE-INFO.json"
    # The real bundle carries a Nix closure whose directories are
    # read-only (0555): a plain `rm -rf` of the unpacked staging copy
    # fails for every user but root, which the root-run distro smoke
    # never saw. The installed copy is made writable (as `veles install
    # bundle` does), so only the staging cleanup meets this.
    mkdir -p "$tree/nix/store/aaaa-fixture-lib/lib"
    printf 'so\n' >"$tree/nix/store/aaaa-fixture-lib/lib/libfixture.so"
    chmod -R a-w "$tree/nix"
    local name=veles-$v-$r-linux-$cpu.tar.zst
    tar --zstd -cf "$dir/$name" -C "$tree" .
    chmod -R u+w "$tree/nix"
    printf 'x' >"$dir/veles-plugin-echo-$v-linux-$cpu.tar.zst"
    local commit; commit=$(printf '%s%033d' "$r" 0)
    jq -n --arg v "$v" --arg commit "$commit" --arg name "$name" --arg sha "$(sha256sum <"$dir/$name" | cut -d' ' -f1)" \
        '{schemaVersion:1, repository:"77787777778777/veles", tag:("v"+$v), commit:$commit, version:$v,
          artifacts:[{name:$name, sha256:$sha, kind:"archive"}]}' >"$dir/release-manifest.json"
    (cd "$dir" && sha256sum release-manifest.json "$name" "veles-plugin-echo-$v-linux-$cpu.tar.zst" >SHA256SUMS)
    VELES_RELEASE_KEY=$t/a.pem bash "$t/signer/scripts/release/sign-release.sh" --local "$dir" "v$v" >"$t/sign-$v.log" 2>&1 \
        || { cat "$t/sign-$v.log" >&2; echo "sign-release.sh refused the v$v fixture" >&2; exit 1; }
}
make_release 1.0.0 aaaaaaa
make_release 1.0.1 bbbbbbb
echo v1.0.1 >"$t/srv/LATEST"

port=$((20000 + RANDOM % 20000))
bash scripts/install/fixture-release.sh serve "$t/srv" "$port" 2>"$t/server.log" &
server=$!
for _ in $(seq 50); do curl -fsS -o /dev/null "http://127.0.0.1:$port/releases/tag/v0" 2>/dev/null && break; sleep 0.1; done

export VELES_TEST_LOG=$t/log
# NAME [ENV=VALUE...] [-- ARGS]: run the test copy of install.sh from
# OUTSIDE the checkout through `sh` (SCRIPT=... picks another copy).
run() {
    local name=$1; shift
    local envs=() args=()
    while (($#)) && [[ $1 != -- ]]; do envs+=("$1"); shift; done
    (($#)) && shift && args=("$@")
    : >"$VELES_TEST_LOG"
    (cd "$t" && env -i HOME="$t/home" XDG_CONFIG_HOME="$t/home/.config" VELES_HOME="$t/data" \
        VELES_PREFIX="$t/prefix" PATH="$t/tools" VELES_TEST_LOG="$VELES_TEST_LOG" \
        VELES_RELEASE_BASE_URL="http://127.0.0.1:$port/releases" "${envs[@]}" \
        sh -s -- "${args[@]}" <"${SCRIPT:-$t/install.sh}" >"$t/$name.out" 2>&1)
}
with_ssl=PATH=$t/ssl:$t/tools
pass() { printf '  ok  %s\n' "$1"; }
fail() { printf 'FAIL %s\n' "$1" >&2; sed 's/^/    | /' "$t/$2.out" >&2; exit 1; }
current() { readlink "$t/data/install/current" 2>/dev/null || true; }

# 1. Happy path without openssl: the latest release, checksum only, the
#    commands to check the signature by hand printed, the next step named.
mkdir -p "$t/home"
run happy || fail "happy path without openssl" happy
[[ $(current) == "$t/data/install/releases/1.0.1-bbbbbbb" ]] || fail "latest release installed" happy
[[ $("$t/prefix/bin/veles" --version) == 'veles 1.0.1' ]] || fail "launcher runs the install" happy
grep -q 'signature: not checked (openssl is not installed)' "$t/happy.out" \
    && grep -qF 'openssl dgst -sha512 -verify release-key-rsa4096.pub.pem -sigopt rsa_padding_mode:pss -sigopt rsa_pss_saltlen:64 -sigopt rsa_mgf1_md:sha512 -signature SHA256SUMS.rsa4096.sig SHA256SUMS' "$t/happy.out" \
    && grep -qF "raw.githubusercontent.com/$repo/v1.0.1/scripts/release/release-key-rsa4096.pub.pem" "$t/happy.out" \
    || fail "prints the openssl commands" happy
grep -q 'checksum: veles-1.0.1-bbbbbbb' "$t/happy.out" || fail "reports the checksum" happy
grep -q 'veles setup' "$t/happy.out" && grep -q 'veles gui' "$t/happy.out" || fail "names the next step" happy
[[ -z $(find "$t/data/install-sources/.bootstrap-staging" -mindepth 1 -print -quit) ]] || fail "staging cleaned" happy
pass "latest release, SHA256SUMS only, the openssl commands printed, next step named"

# 2-5, with each openssl under test.
sums=$t/srv/download/v1.0.1/SHA256SUMS
sig=$t/srv/download/v1.0.1/SHA256SUMS.rsa4096.sig
for ssl in $openssls; do
    ln -sfn "$ssl" "$t/ssl/openssl"
    flavour=$("$ssl" version | cut -d' ' -f1-2)

    # 2. A good signature, verified.
    run sig-ok "$with_ssl" || fail "$flavour: a good signature" sig-ok
    grep -q 'signature: SHA256SUMS is signed by the veles release key' "$t/sig-ok.out" || fail "$flavour: reports the verified signature" sig-ok
    run sig-required "$with_ssl" -- --require-signature || fail "$flavour: --require-signature with openssl" sig-required
    pass "$flavour: a good signature is verified (with and without --require-signature)"

    # 3. SHA256SUMS changed after signing: refused, nothing ran or switched.
    before=$(current)
    \cp "$sums" "$t/sums.good"
    printf '%064d  veles-plugin-extra.tar.zst\n' 0 >>"$sums"
    if run sig-tamper "$with_ssl"; then fail "$flavour: changed SHA256SUMS accepted" sig-tamper; fi
    grep -q 'SHA256SUMS of v1.0.1 does not verify under the veles release key' "$t/sig-tamper.out" || fail "$flavour: explains the refusal" sig-tamper
    ! grep -q '^payload' "$VELES_TEST_LOG" || fail "$flavour: payload ran after a bad signature" sig-tamper
    [[ $(current) == "$before" ]] || fail "$flavour: current unchanged" sig-tamper
    \mv -f "$t/sums.good" "$sums"
    pass "$flavour: SHA256SUMS changed after signing is refused before anything runs"

    # 4. Signed by another RSA-4096 key: refused.
    \cp "$sig" "$t/sig.good"
    openssl dgst -sha512 -sign "$t/b.pem" -sigopt rsa_padding_mode:pss -sigopt rsa_pss_saltlen:digest \
        -sigopt rsa_mgf1_md:sha512 -out "$sig" "$sums"
    if run sig-wrongkey "$with_ssl"; then fail "$flavour: a signature by another key accepted" sig-wrongkey; fi
    grep -q 'does not verify under the veles release key' "$t/sig-wrongkey.out" || fail "$flavour: explains the wrong key" sig-wrongkey
    ! grep -q '^payload' "$VELES_TEST_LOG" || fail "$flavour: payload ran" sig-wrongkey
    pass "$flavour: a signature by another key is refused"

    # 5. No signature file while openssl is there: refused.
    rm -f "$sig"
    if run sig-missing "$with_ssl"; then fail "$flavour: a release without a signature accepted" sig-missing; fi
    # Refused at the download, by that message, not later by openssl.
    grep -q 'x v1.0.1 has no SHA256SUMS.rsa4096.sig' "$t/sig-missing.out" && ! grep -q 'does not verify' "$t/sig-missing.out" \
        || fail "$flavour: names the missing signature" sig-missing
    ! grep -q '^payload' "$VELES_TEST_LOG" || fail "$flavour: payload ran" sig-missing
    \mv -f "$t/sig.good" "$sig"
    pass "$flavour: a release without SHA256SUMS.rsa4096.sig is refused"
done

# 6. --require-signature without openssl: refused before the archive.
if run nosig -- --require-signature; then fail "--require-signature without openssl was accepted" nosig; fi
grep -q 'require-signature: openssl is not on PATH' "$t/nosig.out" || fail "explains the missing openssl" nosig
! grep -q '^payload' "$VELES_TEST_LOG" || fail "payload ran" nosig
if run nosig-env VELES_REQUIRE_SIGNATURE=1; then fail "VELES_REQUIRE_SIGNATURE=1 without openssl was accepted" nosig-env; fi
pass "--require-signature / VELES_REQUIRE_SIGNATURE=1 without openssl is refused"

# 7. The real install.sh trusts only the real release key: the throwaway
#    signature of the fixture is refused.
if SCRIPT=$repo_root/scripts/install/install.sh run real-key "$with_ssl"; then fail "the real installer accepted a throwaway key" real-key; fi
grep -q 'does not verify under the veles release key' "$t/real-key.out" || fail "the real key refuses the fixture" real-key
pass "the shipped install.sh refuses a release signed by any other key"

# 8. Checksum mismatch: the archive changed after SHA256SUMS. Refused,
#    nothing unpacked, executed or switched.
arch=$t/srv/download/v1.0.1/veles-1.0.1-bbbbbbb-linux-$cpu.tar.zst
\cp "$arch" "$t/good.tar.zst"
printf 'x' >>"$arch"
if run tamper; then fail "a tampered archive was accepted" tamper; fi
grep -q 'checksum mismatch for veles-1.0.1-bbbbbbb' "$t/tamper.out" || fail "explains the mismatch" tamper
! grep -q '^payload' "$VELES_TEST_LOG" || fail "tampered payload ran" tamper
[[ $(current) == "$before" ]] || fail "current unchanged after tamper" tamper
\mv -f "$t/good.tar.zst" "$arch"
pass "checksum mismatch is refused; the previous install is untouched"

# 9. Upgrade over an existing install, config untouched: start from 1.0.0
#    (an explicit --version), then the latest.
rm -rf "$t/data" "$t/prefix"
run old -- --version v1.0.0 || fail "explicit --version" old
[[ $(current) == "$t/data/install/releases/1.0.0-aaaaaaa" ]] || fail "v1.0.0 installed" old
mkdir -p "$t/home/.config/veles"
printf '[model]\nprovider = "fixture"\n' >"$t/home/.config/veles/config.toml"
printf 'SECRET=kept\n' >"$t/home/.config/veles/.env"
config_sum=$(cd "$t/home/.config/veles" && sha256sum config.toml .env)
run upgrade || fail "upgrade" upgrade
[[ $(current) == "$t/data/install/releases/1.0.1-bbbbbbb" ]] || fail "current switched to 1.0.1" upgrade
[[ -d $t/data/install/releases/1.0.0-aaaaaaa ]] || fail "previous release kept" upgrade
grep -q 'upgraded: 1.0.0-aaaaaaa -> 1.0.1-bbbbbbb' "$t/upgrade.out" || fail "reports the upgrade" upgrade
[[ $(cd "$t/home/.config/veles" && sha256sum config.toml .env) == "$config_sum" ]] || fail "config untouched" upgrade
[[ $("$t/prefix/bin/veles" --version) == 'veles 1.0.1' ]] || fail "launcher runs the upgrade" upgrade
run again || fail "re-running the same version" again
grep -q 'installed: 1.0.1-bbbbbbb' "$t/again.out" || fail "same-version rerun is quiet" again
pass "upgrade 1.0.0 -> 1.0.1 keeps the previous release and ~/.config/veles byte-for-byte"

# 10. A launcher this script did not write is never replaced.
rm -f "$t/prefix/bin/veles"; printf '#!/bin/sh\necho foreign\n' >"$t/prefix/bin/veles"; chmod 755 "$t/prefix/bin/veles"
if run foreign; then fail "a foreign launcher was replaced" foreign; fi
[[ $("$t/prefix/bin/veles") == foreign ]] || fail "foreign launcher intact" foreign
rm -f "$t/prefix/bin/veles"
pass "a foreign ~/.local/bin/veles is refused, not replaced"

# 11. Inputs that never reach the network.
if run badrepo VELES_REPOSITORY='../x'; then fail "a bad repository slug was accepted" badrepo; fi
if run badver -- --version 'v1;rm'; then fail "a bad version was accepted" badver; fi
if run badurl VELES_RELEASE_BASE_URL=http://example.com/releases; then fail "plain HTTP to a non-loopback host was accepted" badurl; fi
if run missing -- --version v9.9.9; then fail "a missing release was accepted" missing; fi
grep -q 'could not download .*/v9.9.9/SHA256SUMS' "$t/missing.out" || fail "names the missing release" missing
pass "bad slug / version / non-HTTPS source / missing release are refused"

# 12. From a checkout too (not only piped through sh).
rm -rf "$t/data" "$t/prefix"
: >"$VELES_TEST_LOG"
env -i HOME="$t/home" VELES_HOME="$t/data" VELES_PREFIX="$t/prefix" PATH="$t/tools" VELES_TEST_LOG="$VELES_TEST_LOG" \
    VELES_RELEASE_BASE_URL="http://127.0.0.1:$port/releases" VELES_VERSION=1.0.0 \
    sh scripts/install/install.sh >"$t/checkout.out" 2>&1 || fail "run from a checkout" checkout
[[ $(current) == "$t/data/install/releases/1.0.0-aaaaaaa" ]] || fail "VELES_VERSION honoured" checkout
pass "run from a checkout with VELES_VERSION"
echo 'install.sh fixtures: PASS'
