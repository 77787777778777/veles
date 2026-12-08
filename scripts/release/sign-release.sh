#!/usr/bin/env bash
# Sign a release's checksum lists with the owner's RSA-4096 release key
# (PLAN-pq.md D8), on this machine. The step after attach-android.sh and
# before the draft is published:
#
#   scripts/release/sign-release.sh vX.Y.Z                 # the GitHub draft
#   scripts/release/sign-release.sh --local DIR vX.Y.Z     # a directory, no gh
#
# What it signs: SHA256SUMS (CI's list of every other release file: the
# manifest, the archives, the AppImages, the Windows zip, the plugins, the
# licences) and, when the draft has it, SHA256SUMS-android (the APKs and
# android-signing.json, attach-android.sh's list). Each signature is
# RSASSA-PSS with SHA-512, MGF1-SHA-512 and a 64-byte salt, raw (512
# bytes), in <list>.rsa4096.sig. One signature covers a whole list, so
# nothing else is signed file by file.
#
# Before signing, from the downloaded assets (gh mode: the draft must be a
# draft, and every asset is downloaded into a private directory):
#   - every file a list names is present and has the listed SHA-256;
#   - every asset is in a list, except the lists and their signatures;
#   - release-manifest.json (itself listed) names this tag, the version in
#     it, archives whose hashes agree with SHA256SUMS, and the commit the
#     tag points at (gh mode: the tag on GitHub; local mode: the tag in
#     this checkout when it has it, else that check is reported skipped).
# After signing, each signature is verified against the repository's
# pinned public key (scripts/release/release-key-rsa4096.pub.pem) with the
# command the installers use, so a wrong or stale private key stops here,
# before anything is uploaded. gh mode then uploads the .sig files; local
# mode leaves them in DIR.
#
# The private key: $VELES_RELEASE_KEY, default
# ~/.config/veles-release/signing-rsa4096.pem (PKCS#8 PEM). It never
# leaves this machine and nothing in CI has it.
#
# Disk: gh mode downloads EVERY asset of the draft into one directory under
# ${TMPDIR:-/tmp} (0.3.0 had 21 files, 1.3 GiB; expect a few GiB as
# platforms are added). Do not run it with TMPDIR on a small tmpfs; point
# TMPDIR at a disk with room, e.g. TMPDIR=~/.cache scripts/release/sign-release.sh vX.Y.Z.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
pinned=$here/release-key-rsa4096.pub.pem
die() { printf 'sign-release: %s\n' "$*" >&2; exit 1; }
usage() { echo "usage: sign-release.sh [--local DIR] vX.Y.Z" >&2; exit 2; }

local_dir=""
case ${1:-} in
    --local) [[ $# -eq 3 ]] || usage; local_dir=$2; shift 2 ;;
    -h|--help) sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'; exit 0 ;;
esac
[[ $# -eq 1 ]] || usage
tag=$1
[[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+([.-][A-Za-z0-9.-]+)?$ ]] || die "bad tag $tag"
key=${VELES_RELEASE_KEY:-$HOME/.config/veles-release/signing-rsa4096.pem}
repo=${VELES_REPOSITORY:-77787777778777/veles}
tools="openssl jq sha256sum awk"
[[ -n $local_dir ]] || tools="$tools gh"
for tool in $tools; do command -v "$tool" >/dev/null || die "$tool is required"; done
[[ -r $key ]] || die "cannot read the release key $key (set VELES_RELEASE_KEY)"
[[ -r $pinned ]] || die "cannot read the pinned public key $pinned"

# The command every verifier of a release uses (install.sh, the docs). The
# salt length is a number, which OpenSSL 1.1, 3 and LibreSSL all take.
pss=(-sigopt rsa_padding_mode:pss -sigopt rsa_pss_saltlen:64 -sigopt rsa_mgf1_md:sha512)
verify() { # PUBKEY FILE SIG
    openssl dgst -sha512 -verify "$1" "${pss[@]}" -signature "$3" "$2" >/dev/null 2>&1
}

work=$(mktemp -d "${TMPDIR:-/tmp}/veles-sign-release.XXXXXX")
trap 'rm -rf "$work"' EXIT

# The private key must be the pinned key's other half: refuse before any
# download or signing when it is not.
openssl pkey -in "$key" -pubout -outform DER -out "$work/key.der" 2>"$work/openssl.log" || {
    cat "$work/openssl.log" >&2; die "cannot read $key as a private key"
}
openssl pkey -pubin -in "$pinned" -outform DER -out "$work/pinned.der"
cmp -s "$work/key.der" "$work/pinned.der" || \
    die "$key is not the private half of $pinned (sha256 of its DER $(sha256sum <"$work/pinned.der" | cut -d" " -f1)); refusing to sign"

# ── the assets ───────────────────────────────────────────────────────
if [[ -n $local_dir ]]; then
    dir=$(cd "$local_dir" && pwd)
    echo "local release directory $dir for $tag (nothing is uploaded)"
else
    [[ $(gh release view "$tag" -R "$repo" --json isDraft --jq .isDraft) == true ]] || \
        die "$repo $tag is not a draft release; sign it before publishing"
    dir=$work/assets
    mkdir "$dir"
    gh release download "$tag" -R "$repo" -D "$dir"
    echo "downloaded the $repo $tag draft's assets"
fi
[[ -f $dir/SHA256SUMS ]] || die "$tag has no SHA256SUMS"

# check_list LIST: every line well-formed, every named file present with
# its hash; prints the names.
check_list() {
    local list=$1
    awk '
        { hash = substr($0, 1, 64); sep = substr($0, 65, 2); name = substr($0, 67) }
        length(hash) != 64 || hash !~ /^[0-9a-f]+$/ || (sep != "  " && sep != " *") ||
        name !~ /^[A-Za-z0-9][A-Za-z0-9._+-]*$/ { printf "malformed line %d: %s\n", NR, $0 > "/dev/stderr"; bad = 1; next }
        seen[name]++ { print "listed twice: " name > "/dev/stderr"; bad = 1 }
        END { exit bad }
    ' "$dir/$list" || die "$list is malformed"
    local sum name actual
    while read -r sum name; do
        name=${name#\*}
        case $name in SHA256SUMS*|*.rsa4096.sig) die "$list lists $name, which it cannot cover" ;; esac
        [[ -f $dir/$name ]] || die "$list lists $name, which the release does not have"
        actual=$(sha256sum <"$dir/$name" | cut -d' ' -f1)
        [[ $actual == "$sum" ]] || die "$name differs from its $list line (listed $sum, the file is $actual)"
        printf '%s\n' "$name"
    done <"$dir/$list"
}
check_list SHA256SUMS >"$work/listed"
lists=(SHA256SUMS)
if [[ -f $dir/SHA256SUMS-android ]]; then
    check_list SHA256SUMS-android >>"$work/listed"
    lists+=(SHA256SUMS-android)
fi
# Every asset is listed, except the lists and their signatures.
while IFS= read -r name; do
    case $name in
        SHA256SUMS|SHA256SUMS-android|SHA256SUMS.rsa4096.sig|SHA256SUMS-android.rsa4096.sig) continue ;;
    esac
    grep -qxF -- "$name" "$work/listed" || die "$name is in the release but in no checksum list; refusing to sign"
done < <(find "$dir" -mindepth 1 -maxdepth 1 -printf '%f\n' | LC_ALL=C sort)
find "$dir" -mindepth 1 -maxdepth 1 ! -type f -print -quit | grep -q . && die "the release directory holds something that is not a file"

# The manifest (its bytes are checked above) and the tag's commit.
manifest=$dir/release-manifest.json
grep -qxF release-manifest.json "$work/listed" || die "SHA256SUMS does not list release-manifest.json"
version=${tag#v}; version=${version%%-*}
jq -e --arg tag "$tag" --arg version "$version" \
    '.tag == $tag and .version == $version and (.commit | test("^[0-9a-f]{40}$"))' \
    "$manifest" >/dev/null || die "release-manifest.json does not name $tag, version $version and a commit"
commit=$(jq -r .commit "$manifest")
while IFS=' ' read -r name sum; do
    grep -qxF "$sum  $name" "$dir/SHA256SUMS" || die "release-manifest.json and SHA256SUMS disagree about $name"
done < <(jq -r '.artifacts[] | "\(.name) \(.sha256)"' "$manifest")
if [[ -z $local_dir ]]; then
    tagged=$(gh api "repos/$repo/commits/$tag" --jq .sha)
    [[ $tagged == "$commit" ]] || die "$tag is $tagged on GitHub, but the release run built $commit"
    echo "tag: $tag is $commit, the commit the release run built"
elif tagged=$(git -C "$here" rev-parse -q --verify "refs/tags/$tag^{commit}" 2>/dev/null); then
    [[ $tagged == "$commit" ]] || die "$tag is $tagged in this checkout, but the manifest names $commit"
    echo "tag: $tag is $commit in this checkout"
else
    echo "tag: $tag is not in this checkout; the manifest's commit $commit was not compared"
fi

# ── sign, then verify with the pinned key before anything leaves ─────
mkdir "$work/out"
for list in "${lists[@]}"; do
    openssl dgst -sha512 -sign "$key" -sigopt rsa_padding_mode:pss -sigopt rsa_pss_saltlen:digest \
        -sigopt rsa_mgf1_md:sha512 -out "$work/out/$list.rsa4096.sig" "$dir/$list"
    [[ $(wc -c <"$work/out/$list.rsa4096.sig") -eq 512 ]] || die "$list.rsa4096.sig is not 512 bytes"
    verify "$pinned" "$dir/$list" "$work/out/$list.rsa4096.sig" || \
        die "the new signature of $list does not verify under $pinned; nothing was uploaded"
    echo "signed $list ($(grep -c . "$dir/$list") files) and verified it under the pinned key"
done
if [[ -n $local_dir ]]; then
    cp "$work/out/"*.rsa4096.sig "$dir/"
    echo "wrote ${lists[*]/%/.rsa4096.sig} into $dir"
else
    gh release upload "$tag" -R "$repo" --clobber "$work/out/"*.rsa4096.sig
    echo "uploaded ${lists[*]/%/.rsa4096.sig} to the $tag draft; publish it when the rest is reviewed"
fi
