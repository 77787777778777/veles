#!/usr/bin/env bash
# Regenerate THIRD_PARTY_LICENSES.md from Cargo.lock with cargo-about.
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"
command -v cargo-about >/dev/null || { echo "notices: cargo-about is not on PATH (the dev shell provides it)" >&2; exit 1; }
cargo about generate --locked \
    -c about.toml scripts/release/notices.hbs -o THIRD_PARTY_LICENSES.md
# The Linux packages also ship tcl-lsp: its crates come from its own
# Cargo.lock at the commit guix.lock pins, not from whatever the
# sibling checkout happens to have checked out. Clone it (shared, as
# build-image.sh clones this tree) into a scratch directory and check
# out the pinned commit there.
tcl_lsp_rev=$(sed -n '/("tcl-lsp"/,/(commit/s/.*(commit "\([0-9a-f]*\)").*/\1/p' guix.lock | head -n 1)
[ ${#tcl_lsp_rev} -eq 40 ] && [ -z "$(printf %s "$tcl_lsp_rev" | tr -d '0-9a-f')" ] \
    || { echo "notices: tcl-lsp commit in guix.lock is not a full 40-hex id: '$tcl_lsp_rev'" >&2; exit 1; }
tcl_lsp_repo="$(cd "$root/../tcl-lsp-flake" 2>/dev/null && pwd || true)"
[ -n "$tcl_lsp_repo" ] || { echo "notices: sibling tcl-lsp-flake checkout not found beside $root" >&2; exit 1; }
git -C "$tcl_lsp_repo" cat-file -e "$tcl_lsp_rev^{commit}" 2>/dev/null || { echo "notices: tcl-lsp commit $tcl_lsp_rev (guix.lock) is missing from $tcl_lsp_repo" >&2; exit 1; }
tcl_lsp_work=$(mktemp -d "${TMPDIR:-/tmp}/veles-notices-tcl.XXXXXX")
trap 'rm -rf "$tcl_lsp_work"' EXIT
git clone -q --shared "$tcl_lsp_repo" "$tcl_lsp_work/src"
git -C "$tcl_lsp_work/src" checkout -q --detach "$tcl_lsp_rev"
[ -f "$tcl_lsp_work/src/Cargo.toml" ] || { echo "notices: no Cargo.toml at tcl-lsp $tcl_lsp_rev" >&2; exit 1; }
cargo about generate --locked \
    --manifest-path "$tcl_lsp_work/src/Cargo.toml" \
    -c about.toml scripts/release/notices-tcl-lsp.hbs >> THIRD_PARTY_LICENSES.md
grep -q '^# tcl-lsp$' THIRD_PARTY_LICENSES.md || { echo "notices: the tcl-lsp section is missing" >&2; exit 1; }
# Notices no lock file knows: work ported in substance, not linked. They
# are written by hand in notices-manual.md and close the file.
cat scripts/release/notices-manual.md >> THIRD_PARTY_LICENSES.md

# Some crates' license files have CRLF line ends; the tracked file is LF
# (.gitattributes), and the bundles copy the working tree's.
sed -i 's/\r$//' THIRD_PARTY_LICENSES.md
echo "notices: $(grep -c '^## ' THIRD_PARTY_LICENSES.md) licenses written to THIRD_PARTY_LICENSES.md"
