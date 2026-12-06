#!/usr/bin/env bash
# scripts/test-phone-userland-install.sh: an install or incidental activity
# open must not take over the userland's lifetime. Only Start or the actual
# gateway binding starts the broker. The real phone acceptance drives these
# paths; this pins the contract in the shipped activity and installer.
set -euo pipefail
cd "$(dirname "$0")/.."
fail=0
pass() { echo "PASS $1"; }
fail() { echo "FAIL $1" >&2; fail=1; }
java=android/userland/java/chat/janitor/veles/userland/MainActivity.java

if grep -A10 'protected void onResume' "$java" | grep -q 'UserlandService.start'; then
    fail 'opening the userland still takes permanent ownership of the broker'
else
    pass 'opening the userland screen does not start the broker'
fi
if grep -q 'start.setOnClickListener(v -> UserlandService.start(this));' "$java"; then
    pass 'the person’s Start button starts the independent userland'
else
    fail 'the person’s Start button no longer starts the userland'
fi
if grep -q 'stop.setOnClickListener(v -> UserlandService.stop(this));' "$java"; then
    pass 'the person’s Stop button still stops the userland'
else
    fail 'the person’s Stop button no longer stops the userland'
fi
if grep -q 'adb .*am start -n "\$package/.MainActivity"' scripts/android-install.sh; then
    pass 'the installer opens the non-owning status activity'
else
    fail 'the installer’s activity launch changed unexpectedly'
fi
if grep -Fq 'stoppedByPerson(this)' android/userland/java/chat/janitor/veles/userland/UserlandService.java &&
    grep -Fq 'if (startedByBind && !stoppedByPerson(this))' android/userland/java/chat/janitor/veles/userland/UserlandService.java; then
    pass 'Stop and bind ownership remain enforced by the real service'
else
    fail 'the service’s Stop or bind-ownership gate is missing'
fi
exit "$fail"
