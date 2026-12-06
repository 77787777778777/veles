#!/usr/bin/env tclsh
# Mutation proof for the Platforms view's Delvetown row (T8). Each mutant
# breaks ONE load-bearing behavior; the platformstest suite must redden.
# Restores every file on exit.
set root [file normalize [file join [file dirname [info script]] ..]]
cd $root
proc readfile {p} {set f [open $p r]; set s [read $f]; close $f; return $s}
proc putfile {p s} {set f [open $p w]; puts -nonewline $f $s; close $f}
set files {
    veles-desktop/lib/platforms.tcl
}
foreach f $files {set saved($f) [readfile $f]}
proc restore {} {
    global files saved
    foreach f $files {putfile $f $saved($f)}
}
proc mutant {name file old new command} {
    global saved
    set before $saved($file)
    if {[string first $old $before] < 0} {error "missing mutation anchor: $name"}
    putfile $file [string map [list $old $new] $before]
    set rc [catch {exec {*}$command >@ stdout 2>@ stderr} result]
    restore
    if {$rc == 0} {puts stderr "SURVIVED: $name"; exit 1}
    puts "RED: $name"
}
set failed [catch {
    # The LIVE route must be the engine's live_kind, not always "base".
    mutant "live route ignores the engine's kind" \
        veles-desktop/lib/platforms.tcl \
        {set kind [::vapi::field $rt live_kind base]} \
        {set kind base} \
        [list bash scripts/one-tcl-test.sh platformstest]
    # A named standing absence must NOT render as joined.
    mutant "absent standing claims joined" \
        veles-desktop/lib/platforms.tcl \
        {set why [::vapi::field $st reason [::vi18n::mc {not available}]]} \
        {set why [::vi18n::mc {joined}]} \
        [list bash scripts/one-tcl-test.sh platformstest]
    # Pause must POST action=pause through the owner's door.
    mutant "pause posts the wrong action" \
        veles-desktop/lib/platforms.tcl \
        {[dict create action pause reason "owner pause (Platforms view)"]} \
        {[dict create action resume reason "owner pause (Platforms view)"]} \
        [list bash scripts/one-tcl-test.sh platformstest]
    # The T4 write-quota slot renders ONLY when reported.
    mutant "write quota renders when absent" \
        veles-desktop/lib/platforms.tcl \
        {set wq [::vapi::field $d write_quota ""]} \
        {set wq [dict create writes_left_hour 0 writes_left_day 0 reactions_left_hour 0 resets_at 0]} \
        [list bash scripts/one-tcl-test.sh platformstest]
    # A running plugin before joining is "not joined", not "joined".
    mutant "empty membership claims joined" \
        veles-desktop/lib/platforms.tcl \
        {set mem [::vi18n::mc {not joined}]} \
        {set mem [::vi18n::mc {joined}]} \
        [list bash scripts/one-tcl-test.sh platformstest]
    # The quota block is what is LEFT: the hour count must come from
    # writes_left_hour, not the day count.
    mutant "write quota swaps hour and day" \
        veles-desktop/lib/platforms.tcl \
        {set wh [::vapi::field $wq writes_left_hour ""]} \
        {set wh [::vapi::field $wq writes_left_day ""]} \
        [list bash scripts/one-tcl-test.sh platformstest]
} why]
restore
if {$failed} {puts stderr "mutation run errored: $why"; exit 2}
puts "all mutants RED"