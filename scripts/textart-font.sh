#!/usr/bin/env bash
# textart-font.sh — rebuild crates/veles-textart/font/unifont.bin.z, the
# glyph table veles-textart draws IRC art with, from the GNU Unifont
# precompiled .hex files (the upstream source tarball; the version is
# pinned by UNIFONT_VERSION, see below).
#
#   direnv exec . scripts/textart-font.sh
#
# Unifont is dual-licensed: GPL-2.0-or-later with the font embedding
# exception, and SIL OFL 1.1. The OFL text is copied beside the table.
set -euo pipefail
cd "$(dirname "$0")/.."

# goonix's font-gnu-unifont deletes font/precompiled, so the tarball
# comes from the port's unifont-source output (18.0.01, the committed
# table's version), which the dev shell sets as UNIFONT_TARBALL.  The
# version defaults to the committed table's VERSION file, which the
# chosen tarball must match; override either variable for another.
tarball=${UNIFONT_TARBALL:?set UNIFONT_TARBALL to the GNU Unifont source tarball}
version=${UNIFONT_VERSION:-$(cat crates/veles-textart/font/VERSION)}
work=$(mktemp -d "${TMPDIR:-/dev/shm}/textart-font.XXXXXX")
trap 'rm -rf "$work"' EXIT

top="unifont-$version"
tar -xzf "$tarball" -C "$work" \
    "$top/font/precompiled/unifont-$version.hex" \
    "$top/font/precompiled/unifont_upper-$version.hex" \
    "$top/OFL-1.1.txt"

dest=crates/veles-textart/font
mkdir -p "$dest"
cargo run --quiet -p veles-textart --example pack_font -- \
    "$dest/unifont.bin.z" \
    "$work/$top/font/precompiled/unifont-$version.hex" \
    "$work/$top/font/precompiled/unifont_upper-$version.hex"
command cp -f "$work/$top/OFL-1.1.txt" "$dest/OFL-1.1.txt"
printf '%s\n' "$version" >| "$dest/VERSION"
echo "unifont $version -> $dest"
