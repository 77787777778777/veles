#!/usr/bin/env bash
# scripts/release/test-sign-release.sh — sign-release.sh against fixture
# releases, with throwaway keys, never the owner's.
#
#   bash scripts/release/test-sign-release.sh
#
# sign-release.sh reads the pinned public key from beside itself, so each
# case runs a COPY of the script next to a throwaway public key (the real
# script and the real pinned key are not changed, and no seam in them
# accepts another key). Local-directory mode needs no gh; gh mode runs
# against a stub `gh` that serves a fixture draft and records uploads.
# Needs: bash, openssl, jq, sha256sum, awk.
set -euo pipefail
cd "$(dirname "$0")/../.."
repo_root=$PWD
for tool in openssl jq sha256sum awk cmp; do command -v "$tool" >/dev/null || { echo "$tool required" >&2; exit 2; }; done
t=$(mktemp -d "${TMPDIR:-/tmp}/veles-sign-test.XXXXXX")
trap 'rm -rf "$t"' EXIT
pass() { printf '  ok  %s\n' "$1"; }
fail() { printf 'FAIL %s\n' "$1" >&2; [[ -f $t/out ]] && sed 's/^/    | /' "$t/out" >&2; exit 1; }

# Two throwaway RSA-4096 keys; A is "pinned" in the copy, B is not.
for k in a b; do
    openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:4096 -out "$t/$k.pem" 2>/dev/null
    openssl pkey -in "$t/$k.pem" -pubout -out "$t/$k.pub.pem"
done
mkdir -p "$t/repo/scripts/release"
\cp "$repo_root/scripts/release/sign-release.sh" "$t/repo/scripts/release/"
\cp "$t/a.pub.pem" "$t/repo/scripts/release/release-key-rsa4096.pub.pem"
signer=$t/repo/scripts/release/sign-release.sh
pss=(-sigopt rsa_padding_mode:pss -sigopt rsa_pss_saltlen:64 -sigopt rsa_mgf1_md:sha512)

commit=0123456789abcdef0123456789abcdef01234567
make_release() { # DIR: a release as CI leaves it, plus attach-android.sh's files
    local d=$1
    rm -rf "$d"; mkdir -p "$d"
    printf 'archive\n' >"$d/veles-1.2.3-0123456-linux-x86_64.tar.zst"
    printf 'appimage\n' >"$d/veles-1.2.3-0123456-linux-x86_64.AppImage"
    printf 'licence\n' >"$d/LICENSE"
    jq -n --arg commit "$commit" --arg sha "$(sha256sum <"$d/veles-1.2.3-0123456-linux-x86_64.tar.zst" | cut -d' ' -f1)" \
        '{schemaVersion:1, repository:"77787777778777/veles", tag:"v1.2.3", commit:$commit, version:"1.2.3",
          systems:["x86_64-linux"], source:("git+https://github.com/77787777778777/veles?rev="+$commit),
          signing:{files:"rsa4096-pss-sha512", android:"explicit-upload-key"},
          artifacts:[{name:"veles-1.2.3-0123456-linux-x86_64.tar.zst", sha256:$sha, size:8, kind:"archive"}]}' \
        >"$d/release-manifest.json"
    (cd "$d" && sha256sum LICENSE release-manifest.json veles-1.2.3-0123456-linux-x86_64.AppImage \
        veles-1.2.3-0123456-linux-x86_64.tar.zst >SHA256SUMS)
    printf 'apk\n' >"$d/veles-1.2.3-android-arm64-v8a-release.apk"
    printf '{}\n' >"$d/android-signing.json"
    (cd "$d" && sha256sum veles-1.2.3-android-arm64-v8a-release.apk android-signing.json >SHA256SUMS-android)
}
sign_local() { # DIR [KEY]
    VELES_RELEASE_KEY=${2:-$t/a.pem} bash "$signer" --local "$1" v1.2.3 >"$t/out" 2>&1
}
no_sigs() { ! find "$1" -name '*.rsa4096.sig' -print -quit | grep -q .; }

# 1. Signs both lists; each signature is 512 bytes and verifies under the
#    pinned key with the installers' command, and not under another key.
make_release "$t/r"
sign_local "$t/r" || fail "signing a good release"
for list in SHA256SUMS SHA256SUMS-android; do
    [[ $(wc -c <"$t/r/$list.rsa4096.sig") -eq 512 ]] || fail "$list.rsa4096.sig is 512 bytes"
    openssl dgst -sha512 -verify "$t/a.pub.pem" "${pss[@]}" -signature "$t/r/$list.rsa4096.sig" "$t/r/$list" >/dev/null \
        || fail "$list.rsa4096.sig verifies under the pinned key"
    if openssl dgst -sha512 -verify "$t/b.pub.pem" "${pss[@]}" -signature "$t/r/$list.rsa4096.sig" "$t/r/$list" >/dev/null 2>&1; then
        fail "$list.rsa4096.sig verified under another key"
    fi
done
grep -q 'not in this checkout; the manifest.s commit .* was not compared' "$t/out" || fail "says the tag was not compared"
sign_local "$t/r" || fail "re-signing a release that already has signatures"
pass "signs SHA256SUMS and SHA256SUMS-android; 512-byte PSS signatures that verify under the pinned key only"

# 2. A file no list names stops it, before any signature is written.
make_release "$t/r"
printf 'stray\n' >"$t/r/veles-1.2.3-0123456-linux-x86_64.tar.zst.sigstore.json"
if sign_local "$t/r"; then fail "an unlisted file was signed over"; fi
grep -q 'veles-1.2.3-0123456-linux-x86_64.tar.zst.sigstore.json is in the release but in no checksum list' "$t/out" || fail "names the unlisted file"
no_sigs "$t/r" || fail "a signature was written"
make_release "$t/r"
rm "$t/r/SHA256SUMS-android"
if sign_local "$t/r"; then fail "APKs without SHA256SUMS-android were accepted"; fi
grep -q 'android-signing.json is in the release but in no checksum list' "$t/out" || fail "names the first file only SHA256SUMS-android covered"
pass "an unlisted file (an old per-file bundle, an APK without its list) stops it"

# 3. A file that differs from its line stops it.
make_release "$t/r"
printf 'x' >>"$t/r/veles-1.2.3-0123456-linux-x86_64.AppImage"
if sign_local "$t/r"; then fail "a changed file was signed over"; fi
grep -q 'veles-1.2.3-0123456-linux-x86_64.AppImage differs from its SHA256SUMS line' "$t/out" || fail "names the changed file"
no_sigs "$t/r" || fail "a signature was written"
make_release "$t/r"
printf 'x' >>"$t/r/veles-1.2.3-android-arm64-v8a-release.apk"
if sign_local "$t/r"; then fail "a changed APK was signed over"; fi
grep -q 'differs from its SHA256SUMS-android line' "$t/out" || fail "names the changed APK"
make_release "$t/r"
rm "$t/r/LICENSE"
if sign_local "$t/r"; then fail "a listed but missing file was accepted"; fi
grep -q 'lists LICENSE, which the release does not have' "$t/out" || fail "names the missing file"
pass "a changed or missing file stops it"

# 4. A private key that is not the pinned key's other half stops it before
#    anything is read or signed.
make_release "$t/r"
if sign_local "$t/r" "$t/b.pem"; then fail "a key that is not the pinned one signed"; fi
pinned_der=$(openssl pkey -pubin -in "$t/a.pub.pem" -outform DER | sha256sum | cut -d' ' -f1)
grep -q "is not the private half of .*(sha256 of its DER $pinned_der)" "$t/out" || fail "names the key mismatch and the pinned key's DER hash"
no_sigs "$t/r" || fail "a signature was written"
pass "a private key that does not match the pinned public key stops it"

# 5. The manifest must name this tag, and agree with SHA256SUMS.
make_release "$t/r"
if VELES_RELEASE_KEY=$t/a.pem bash "$signer" --local "$t/r" v1.2.4 >"$t/out" 2>&1; then fail "signed under another tag"; fi
grep -q 'does not name v1.2.4' "$t/out" || fail "names the tag mismatch"
pass "a manifest of another tag stops it"

# 6. gh mode against a stub gh: refuses a published release; checks the
#    tag's commit; uploads the signatures only after everything else.
mkdir -p "$t/bin"
cat >"$t/bin/gh" <<'SH'
#!/usr/bin/env bash
printf 'gh %s\n' "$*" >>"$GH_LOG"
case "$1 $2" in
  "release view") echo "$GH_DRAFT" ;;
  "release download") d=${@: -1}; cp "$GH_ASSETS"/* "$d/" ;;
  "api repos/77787777778777/veles/commits/v1.2.3") echo "$GH_TAG_COMMIT" ;;
  "release upload") for f in "$@"; do [[ -f $f ]] && cp "$f" "$GH_UPLOADED/"; done ;;
  *) echo "unexpected gh $*" >&2; exit 9 ;;
esac
SH
chmod 755 "$t/bin/gh"
gh_run() { # DRAFT TAG_COMMIT [KEY]
    rm -rf "$t/up"; mkdir "$t/up"; : >"$t/gh.log"
    PATH="$t/bin:$PATH" GH_LOG=$t/gh.log GH_DRAFT=$1 GH_TAG_COMMIT=$2 GH_ASSETS=$t/r GH_UPLOADED=$t/up \
        VELES_RELEASE_KEY=${3:-$t/a.pem} bash "$signer" v1.2.3 >"$t/out" 2>&1
}
make_release "$t/r"
gh_run true "$commit" || fail "gh mode on a good draft"
grep -q '^gh release upload v1.2.3 -R 77787777778777/veles --clobber' "$t/gh.log" || fail "uploads"
[[ $(tail -1 "$t/gh.log") == "gh release upload"* ]] || fail "the upload is the last gh call"
for list in SHA256SUMS SHA256SUMS-android; do
    openssl dgst -sha512 -verify "$t/a.pub.pem" "${pss[@]}" -signature "$t/up/$list.rsa4096.sig" "$t/r/$list" >/dev/null \
        || fail "the uploaded $list.rsa4096.sig verifies"
done
no_sigs "$t/r" || fail "gh mode wrote into the asset source"
if gh_run false "$commit"; then fail "a published release was signed"; fi
grep -q 'is not a draft release' "$t/out" || fail "names the published release"
if gh_run true 1111111111111111111111111111111111111111; then fail "a tag on another commit was signed"; fi
grep -q 'but the release run built' "$t/out" || fail "names the commit mismatch"
! grep -q 'release upload' "$t/gh.log" || fail "uploaded after a refusal"
printf 'x' >>"$t/r/LICENSE"
if gh_run true "$commit"; then fail "gh mode signed over a changed file"; fi
! grep -q 'release upload' "$t/gh.log" || fail "uploaded after a changed file"
make_release "$t/r"
if gh_run true "$commit" "$t/b.pem"; then fail "gh mode signed with the wrong key"; fi
! grep -q 'release download' "$t/gh.log" || fail "downloaded before refusing the wrong key"
pass "gh mode: drafts only, the tag's commit checked, the upload last and only after every check"
echo 'sign-release.sh fixtures: PASS'
