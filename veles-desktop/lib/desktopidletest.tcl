#!/usr/bin/env wish
# desktopidletest — invisible desktops stop cosmetic work and
# periodic gateway reads, then recover once. Live data remains accepted.
# Run only on the private Xvfb supplied by scripts/one-tcl-test.sh.
set _dir [file dirname [file normalize [info script]]]
if {![info exists ::env(XVFB_RUNNING)]
    && !([info exists ::env(VELES_TK_TEST_FORCE)] && $::env(VELES_TK_TEST_FORCE) ne "")} {
    puts "SKIP: refusing to map a window on a real display."
    exit 0
}
proc bgerror {msg options} {
    puts stderr "IDLE-BGERROR: $msg"
    puts stderr [dict get $options -errorinfo]
    exit 2
}
set failed 0
set passed 0
proc ok {name cond} {
    if {[uplevel 1 [list expr $cond]]} {
        puts "  ✓ $name"
        incr ::passed
    } else {
        puts "  ✗ $name"
        incr ::failed
    }
}
namespace eval ::vi18n {
    proc mc {s args} { return $s }
    proc label {args} {}
}
namespace eval ::va11y { proc name {args} {}; proc tab_order {args} {} }
namespace eval ::vandroid { proc on {} { return 0 } }
namespace eval ::vt {
    array set T {bg #000 fg #fff cyan #0ff pink #f0f purple #808 gold #ff0 green #0f0 red #f00 fg_dim #888 accent #0ff}
}
namespace eval ::vstate {
    proc merge {d} { return 1 }
    proc get {key {default ""}} { return $default }
    proc all {} { return {} }
}
namespace eval ::vapi {
    variable passive 0
    variable calls {}
    proc unattached {} { return 0 }
    proc attached {} { return fixture }
    proc urlencode {text} { return $text }
    proc get_json_async {path callback {ms 0}} {
        lappend ::vapi::calls $path
        set response [expr {$path eq "/api/status"
            ? {uptime_s 42 platforms {} plan_mode false configsync_waiting 0}
            : {}}]
        after idle [list {*}$callback 1 $response]
        return token
    }
    proc get_json {path {ms 0}} { lappend ::vapi::calls $path; return {} }
    proc get {args} { lappend ::vapi::calls [lindex $args 0]; return {} }
    proc with_instance {name script} { uplevel 1 $script }
}
namespace eval ::vsidebar { proc refresh {} {}; proc mark_asks {args} {} }
namespace eval ::vfleetobs { proc alerts {args} { return {} } }
namespace eval ::vfleetmanage {
    variable alerts_after ""
    proc nodes {args} { return {} }
    proc _alerts_answer {args} {}
}
namespace eval ::vinst {
    proc names {} { return {} }
    proc get {name} { return {} }
}
namespace eval ::vtabs { proc current {} { return chat } }
source [file join $_dir brand.tcl]
source [file join $_dir vtext.tcl]
source [file join $_dir visibility.tcl]
namespace eval ::vchat {
    variable session ""
    variable asks_poll_after ""
    variable asks_inflight 0
}
namespace eval ::vvisible { variable shown 1 }
ttk::frame .statusbar
foreach path {right msg dot route quota lang inst} {
    ttk::label .statusbar.$path
}
source [file join $_dir statusbar.tcl]
source [file join $_dir panes.tcl]
source [file join $_dir taskpanel.tcl]
source [file join $_dir instpane.tcl]
source [file join $_dir dock.tcl]
set fleetmanage [open [file join $_dir fleetmanage.tcl] r]
set fleet_code [read $fleetmanage]
close $fleetmanage
set fleet_start [string first {proc ::vfleetmanage::alerts_start} $fleet_code]
set fleet_end [string first {proc ::vfleetmanage::new_alerts} $fleet_code]
if {$fleet_start < 0 || $fleet_end < 0} { error "fleet alert timer procs not found" }
eval [string range $fleet_code $fleet_start $fleet_end-1]
# Use the actual approval-timer implementation, not a second copy of it.
namespace eval ::vchat {
    variable asks_poll_after ""
    variable asks_inflight 0
    variable session ""
    proc _ask_on_screen {} { return "" }
    proc _asks_polled {args} {}
}
set chat [open [file join $_dir chat.tcl] r]
set code [read $chat]
close $chat
set start [string first {proc ::vchat::_asks_poll_ms} $code]
set end [string first {proc ::vchat::_asks_polled} $code]
if {$start < 0 || $end < 0} { error "approval timer procs not found" }
eval [string range $code $start $end-1]

::vbrand::build
::vvisible::install
set ::vpanes::current tasks
set ::vpanes::R .panes
frame .panes
frame .panes.tasks
proc ::vpanes::tasks_refresh {} { lappend ::vapi::calls /api/tasks }
::vpanes::_tasks_poll
toplevel .ov_tasks
frame .ov_tasks.bar
foreach name {reload output attach detach cancel} {
    ttk::button .ov_tasks.bar.$name
}
frame .ov_tasks.list
frame .ov_tasks.detail
listbox .ov_tasks.list.rows
text .ov_tasks.detail.t
namespace eval ::vtext {
    proc readonly {w} {}
    proc set_text {w text} {
        $w configure -state normal
        $w delete 1.0 end
        $w insert end $text
        $w configure -state disabled
    }
}
::voverlay::_tasks_poll .ov_tasks
text .input
pack .input
::vstatus::poll
::vpanes::poll_start
::vchat::_asks_poll_start
::vinstpane::poll_start
::vfleetmanage::alerts_start
::vdock::remember_start
::vdock::layout_save_start
update
set ::vapi::calls {}
ok "visible desktop has exactly one of each periodic owner" {
    $::vstatus::poll_after ne "" && $::vpanes::poll_after ne ""
    && $::vchat::asks_poll_after ne "" && $::vinstpane::list_after ne ""
    && $::vinstpane::detail_after ne "" && $::vfleetmanage::alerts_after ne ""
    && $::vdock::remember_after ne ""
    && $::vdock::save_after ne "" && $::vbrand::shoot_after ne ""
    && $::vpanes::tasks_poll_after ne "" && $::voverlay::tasks_after ne ""
}
wm withdraw .
update
after 100
update
ok "Unmap cancels every desktop-owned periodic timer" {
    ![::vvisible::shown]
    && $::vstatus::poll_after eq "" && $::vpanes::poll_after eq ""
    && $::vchat::asks_poll_after eq "" && $::vinstpane::list_after eq ""
    && $::vinstpane::detail_after eq "" && $::vfleetmanage::alerts_after eq ""
    && $::vdock::remember_after eq ""
    && $::vdock::save_after eq "" && $::vbrand::shoot_after eq ""
    && $::vpanes::tasks_poll_after eq "" && $::voverlay::tasks_after eq ""
}
namespace eval ::vvisible { variable nested_once 0 }
# Simulate Map arriving from nested Tk work during pause. A Map while the
# root is unmapped is not a visibility change and must not resume anything.
namespace eval ::vstatus { rename poll_stop _fixture_poll_stop }
proc ::vstatus::poll_stop {} {
    ::vstatus::_fixture_poll_stop
    if {!$::vvisible::nested_once} {
        set ::vvisible::nested_once 1
        ::vvisible::resume
    }
}
::vvisible::pause
rename ::vstatus::poll_stop {}
rename ::vstatus::_fixture_poll_stop ::vstatus::poll_stop
ok "a nested resume cannot re-arm a hidden desktop" {![::vvisible::shown]}
set ::vapi::calls {}
foreach timer {
    {::vstatus::poll}
    {::vpanes::_poll_tick}
    {::vchat::_asks_poll_tick}
    {::vinstpane::_poll_list_tick}
    {::vinstpane::_poll_detail_tick}
    {::vfleetmanage::alerts_poll}
    {::vpanes::_tasks_poll}
    {::voverlay::_tasks_poll .ov_tasks}
    {::vdock::_remember_loop}
    {::vdock::_layout_save_loop}
} {
    {*}$timer
}
::vbrand::shoot
.input insert end "live data still reaches the widget"
ok "late timer callbacks stay stopped while hidden" {
    $::vstatus::poll_after eq "" && $::vpanes::poll_after eq ""
    && $::vchat::asks_poll_after eq "" && $::vinstpane::list_after eq ""
    && $::vinstpane::detail_after eq "" && $::vfleetmanage::alerts_after eq ""
    && $::vdock::remember_after eq ""
    && $::vdock::save_after eq "" && $::vbrand::shoot_after eq ""
    && $::vpanes::tasks_poll_after eq "" && $::voverlay::tasks_after eq ""
    && $::vapi::calls eq {}
}
ok "hiding does not discard incoming live data" {[string match "*live data*" [.input get 1.0 end]]}
wm deiconify .
update
after 100
update
ok "Map restores each polling chain once" {
    [::vvisible::shown]
    && $::vstatus::poll_after ne "" && $::vpanes::poll_after ne ""
    && $::vchat::asks_poll_after ne "" && $::vinstpane::list_after ne ""
    && $::vinstpane::detail_after ne "" && $::vfleetmanage::alerts_after ne ""
    && $::vdock::remember_after ne ""
    && $::vdock::save_after ne "" && $::vbrand::shoot_after ne ""
    && $::vpanes::tasks_poll_after ne "" && $::voverlay::tasks_after ne ""
    && [llength $::vapi::calls] > 0
}
proc timer_count {command} {
    set n 0
    foreach id [after info] {
        if {[lindex [after info $id] 0] eq $command} { incr n }
    }
    return $n
}
::vvisible::resume
ok "duplicate Map and Visibility events do not duplicate polls" {
    [timer_count ::vstatus::poll] == 1
    && [timer_count ::vpanes::_poll_tick] == 1
    && [timer_count ::vchat::_asks_poll_tick] == 1
    && [timer_count ::vinstpane::_poll_list_tick] == 1
    && [timer_count ::vinstpane::_poll_detail_tick] == 1
    && [timer_count ::vfleetmanage::alerts_poll] == 1
    && [timer_count ::vpanes::_tasks_poll] == 1
    && [timer_count [list ::voverlay::_tasks_poll .ov_tasks]] == 1
    && [timer_count ::vdock::_remember_loop] == 1
    && [timer_count ::vdock::_layout_save_loop] == 1
    && [timer_count ::vbrand::shoot] == 1
}

# A lock screen does not unmap an X11 window under xwayland-satellite.
# It takes X input focus. Keep the mapped-window case distinct from the
# hidden case above: data polls may remain, but cosmetic ones may not.
.input configure -insertontime 600 -insertofftime 300
focus -force .input
update
toplevel .focus_sink
label .focus_sink.label -text {another client}
pack .focus_sink.label
focus -force .focus_sink.label
update
after 100
update
ok "FocusOut stops banner animation and every mapped text caret" {
    [::vvisible::shown]
    && (![llength [info commands ::vvisible::focused]] || ![::vvisible::focused])
    && $::vbrand::shoot_after eq ""
    && [.input cget -insertofftime] == 0
}
ok "FocusOut keeps data polling but slows it to one minute" {
    $::vstatus::poll_after ne "" && $::vpanes::poll_after ne ""
    && [::vstatus::_poll_ms] == 60000
    && [::vpanes::_poll_ms 1500] == 60000
    && [::vchat::_asks_poll_ms] == 60000
    && [::vinstpane::_poll_ms 5000] == 60000
}
::vbrand::shoot
ok "a late banner callback cannot animate while unfocused" {
    $::vbrand::shoot_after eq ""
}
# Focus arriving during an unmapped interval is not permission to resume.
wm withdraw .
focus -force .input
update
after 100
update
ok "FocusIn while hidden leaves polling and cosmetics stopped" {
    ![::vvisible::shown]
    && (![llength [info commands ::vvisible::focused]] || ![::vvisible::focused])
    && $::vstatus::poll_after eq "" && $::vbrand::shoot_after eq ""
    && [.input cget -insertofftime] == 0
}
wm deiconify .
focus -force .input
update
after 100
update
ok "shown and focused restores one chain and the saved caret rate" {
    [::vvisible::shown]
    && (![llength [info commands ::vvisible::focused]] || [::vvisible::focused])
    && [timer_count ::vstatus::poll] == 1
    && [timer_count ::vpanes::_poll_tick] == 1
    && [timer_count ::vbrand::shoot] == 1
    && [.input cget -insertofftime] == 300
}
# A periodic answer with the same visible value is not a repaint.
rename ::.statusbar.msg ::.statusbar.msg.real
set status_configures 0
proc ::.statusbar.msg {args} {
    if {[lindex $args 0] eq "configure"} { incr ::status_configures }
    return [uplevel 1 [list ::.statusbar.msg.real {*}$args]]
}
::vstatus::set_msg same
set before $status_configures
::vstatus::set_msg same
ok "identical status text does not reconfigure its label" {
    $status_configures == $before
}
::vstatus::set_msg changed
ok "changed status text still paints" {
    $status_configures > $before && [::.statusbar.msg.real cget -text] eq "changed"
}
puts "\ndesktopidletest: $passed passed, $failed failed"
exit [expr {$failed > 0 ? 1 : 0}]
