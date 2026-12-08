#!/bin/sh
# Runtime verification only (openssl checks the release signature): no
# compiler, Tcl development headers or rustup.
set -eu
. "$(dirname "$0")/../common.sh"
need_root
$SUDO apt-get update
$SUDO apt-get install -y --no-install-recommends \
    curl ca-certificates openssl jq zstd \
    || die "could not install the signed-bootstrap dependencies"
