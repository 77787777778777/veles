#!/usr/bin/env bash
# Run one registered desktop suite on a throwaway X server. Focused
# regression and mutation checks; the complete gate is tcl_tests.sh.
set -euo pipefail
cd "$(dirname "$0")/.."
name=${1:?usage: one-tcl-test.sh SUITE}
[[ $name =~ ^[a-z0-9]+$ ]] || { echo "bad suite name" >&2; exit 2; }
file="veles-desktop/lib/$name.tcl"
[[ -f $file ]] || { echo "no such suite: $file"; exit 2; }

DISP=""
for n in {99..120}; do
    if [ ! -e "/tmp/.X${n}-lock" ]; then DISP=":$n"; break; fi
done
[ -n "$DISP" ] || { echo "no free X display between :99 and :120"; exit 1; }
Xvfb "$DISP" -screen 0 1024x768x24 >/dev/null 2>&1 & p=$!
trap 'kill "$p" 2>/dev/null' EXIT
ready=0
for _ in {1..100}; do
    if [ -e "/tmp/.X${DISP#:}-lock" ]; then ready=1; break; fi
    kill -0 "$p" 2>/dev/null || exit 1
    sleep 0.1
done
[ "$ready" = 1 ] || { echo "Xvfb on $DISP never became ready"; exit 1; }

# Tcl code lives in a temporary script, not nested shell quoting. This
# wish has no -c option (it treats that argument as a window path).
wrapper=$(mktemp)
trap 'kill "$p" 2>/dev/null; rm -f "$wrapper"' EXIT
cat >"$wrapper" <<'TCL'
set script [lindex $argv 0]
set rc [catch {uplevel #0 [list source $script]} result options]
if {$rc == 1} {
    puts stderr [dict get $options -errorinfo]
    exit 2
}
# exit 0 in a sourced suite arrives here as TCL_RETURN. Preserve its
# requested status; an ordinary suite failure is TCL_ERROR.
if {$rc == 4} {
    set code [dict get $options -code]
    if {[string is integer -strict $code]} { exit $code }
    exit 0
}
exit 0
TCL
export DISPLAY="$DISP" XVFB_RUNNING=1
wish "$wrapper" "$file"
