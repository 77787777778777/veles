#!/usr/bin/env wish
# veles-desktop/lib/platformstest.tcl — the Platforms view's Delvetown
# row (lib/platforms.tcl, PLAN-delve-town.md T8).
#
# The row renders ONE aggregating engine answer (/api/platforms/delve):
# membership + the ident.link pair, the autonomy state and next wake,
# the route (base, fallbacks, WHICH IS LIVE), the plan quota, and the
# T4 write-quota slot. Every judgment is the engine's; the Tcl renders
# what it is told and never re-derives "which route is live" or "which
# plan" — the lesson quotatest.tcl teaches.
#
# What this suite pins:
#   * a named absence renders as an absence, never a fake "joined" or 0%;
#   * the LIVE route is the engine's live_kind, not a guess;
#   * pause/resume go through the owner's POST door (the body is asserted);
#   * the T4 write-quota slot shows ONLY when the API reports one;
#   * "Town" is a proper noun — the row's label keeps it untranslated.
#
# Drives the REAL ::vplatforms::build / ::vplatforms::fill against a
# stubbed /api/platforms/delve + POST door, on Xvfb.

set _dir [file dirname [file normalize [info script]]]

if {![info exists ::env(XVFB_RUNNING)]
    && !([info exists ::env(VELES_TK_TEST_FORCE)] && $::env(VELES_TK_TEST_FORCE) ne "")} {
    puts "SKIP: refusing to map a window on a real display."
    exit 0
}

package require Tk
package require json

source [file join $_dir paths.tcl]
source [file join $_dir theme.tcl]
::vt::palette_synthwave ::vt::T
source [file join $_dir i18n.tcl]
::vi18n::init
source [file join $_dir jsonfield.tcl]

# ── stubs, with the REAL signatures ──────────────────────────────────
namespace eval ::vapi {
    variable row {}
    variable posts {}
    variable fail 0
    proc unattached {} { return 0 }
    proc urlencode {s} { return $s }
    proc get_json {path {ms 0}} {
        variable row
        variable fail
        if {$fail} { error "HTTP 502: gateway down" }
        if {[string match "*/api/platforms/delve*" $path]} { return $row }
        return [dict create]
    }
    proc post_json {path body} {
        variable posts
        lappend posts [list $path $body]
        # The pause door answers the new paused state.
        set action ""
        catch { set action [dict get $body action] }
        return [dict create paused [expr {$action eq "pause"}]]
    }
    proc reason {err} { return $err }
}
namespace eval ::vmanage {
    variable said {}
    variable saidkind {}
    proc say {w msg {kind info}} {
        variable said
        variable saidkind
        set said $msg
        set saidkind $kind
    }
    proc window {w title geometry {minsize {520 340}}} {
        toplevel $w
        wm geometry $w $geometry
        ttk::frame $w.bar
        pack $w.bar -fill x
        return $w.bar
    }
    proc button {bar name label cmd {help ""}} {
        ttk::button $bar.$name -text $label -command $cmd
        pack $bar.$name -side left
        return $bar.$name
    }
    proc scrollframe {parent name} {
        ttk::frame $parent.$name
        pack $parent.$name -fill both -expand 1
        ttk::frame $parent.$name.c
        pack $parent.$name.c -fill both -expand 1
        ttk::frame $parent.$name.c.inner
        pack $parent.$name.c.inner -fill both -expand 1
        return $parent.$name.c.inner
    }
    proc get {w path} {
        if {[catch { ::vapi::get_json $path } resp]} {
            say $w "unreachable: $resp" warn
            return ""
        }
        return $resp
    }
    proc post {w path body} {
        if {[catch { ::vapi::post_json $path $body } resp]} {
            say $w "failed: $resp" warn
            return ""
        }
        return $resp
    }
}
namespace eval ::voverlay { proc _header {w title} {} }
namespace eval ::va11y { proc name {w t} {} }

source [file join $_dir platforms.tcl]

set passed 0
set failed 0
proc ok {name cond} {
    if {[uplevel 1 [list expr $cond]]} {
        puts "  ✓ $name"
        incr ::passed
    } else {
        puts "  ✗ $name"
        incr ::failed
    }
}

# ── fixtures, shaped exactly as /api/platforms/delve serves them ─────

# A joined Town: membership active, both halves of the pair present,
# autonomy on with a next wake, base route live, a personal plan reading.
proc joined_row {} {
    return [dict create \
        platform delve \
        standing [dict create available true value [dict create \
            membership [dict create enabled true did "did:plc:townbot" \
                joined "2026-12-01T00:00:00Z" status active suspended false \
                revision r1 participation ai] \
            label_present true town_profile_present true \
            town_description_present true \
            agent_half [dict create principal "did:plc:townbot" present true] \
            principal_half [dict create principal "did:plc:owner" present true] \
            rendered "joined"]] \
        autonomy [dict create enabled true paused false pause_reason null \
            next_wake "2026-12-05T12:00:00Z" wakes_today 2 wakes_per_day 8 \
            last_wake "2026-12-05T06:00:00Z" failed_wakes 0] \
        route [dict create source config \
            base [dict create provider ali-token-plan-personal model qwen4-max reasoning high] \
            fallbacks [list [dict create provider kimi-coding-plan model k3.1-pro \
                reasoning null when "month >= 0.95"]] \
            live [dict create provider ali-token-plan-personal model qwen4-max reasoning high] \
            live_kind base quota_unreadable false] \
        quota [dict create plan personal used_fraction 0.42] \
        write_quota null]
}

# No plugin answers delve.status: a NAMED absence.
proc absent_standing_row {} {
    set r [joined_row]
    dict set r standing [dict create available false \
        reason "no plugin provides delve.status here"]
    return $r
}

# A RUNNING plugin answers before joining: the membership is default
# (did/joined/status empty), NOT an absence. The row says "not joined".
proc not_joined_row {} {
    set r [joined_row]
    dict set r standing value membership [dict create enabled false did "" \
        joined "" status "" suspended false revision "" participation ""]
    dict set r standing value agent_half [dict create principal "" present false]
    dict set r standing value principal_half [dict create principal "" present false]
    dict set r standing value rendered "not joined"
    return $r
}

# The engine switched the live route to the fallback (spent month).
proc fallback_live_row {} {
    set r [joined_row]
    dict set r route live [dict create provider kimi-coding-plan model k3.1-pro reasoning null]
    dict set r route live_kind fallback
    dict set r quota used_fraction 0.97
    return $r
}

proc paused_row {} {
    set r [joined_row]
    dict set r autonomy paused true
    dict set r autonomy pause_reason "budget-spent"
    dict set r autonomy next_wake null
    return $r
}

# A fresh window per test, filled from the given row.
proc fresh {row} {
    catch { destroy .pt }
    set ::vapi::row $row
    set ::vapi::posts {}
    set w [::vplatforms::build .pt]
    ::vplatforms::fill $w
    return $w
}

# The text of every label under the row body, joined — what the person
# reads. Recurses through the scrollframe nesting (the labels live in
# the canvas's inner frame, not directly under $w.body).
proc _walk_text {parent} {
    set acc {}
    foreach c [winfo children $parent] {
        if {![catch { $c cget -text } t]} { lappend acc $t }
        foreach sub [_walk_text $c] { lappend acc $sub }
    }
    return $acc
}
proc body_text {w} {
    return [join [_walk_text $w.body] "\n"]
}

# ── the row renders the engine's answer ──────────────────────────────

set w [fresh [joined_row]]
set txt [body_text $w]
ok "the row names the Town (proper noun, untranslated)" \
    {[string match "*Delvetown*" $txt] || [string match "*Town*" $txt]}
ok "membership shows joined + the handle" \
    {[string match "*did:plc:townbot*" $txt] && [string match "*joined*" $txt]}
ok "the pair shows both halves" \
    {[string match "*did:plc:owner*" $txt]}
ok "autonomy shows on + the next wake" \
    {[string match "*2026-12-05T12:00:00Z*" $txt]}
ok "the live route is the base, labelled live" \
    {[string match "*qwen4-max*" $txt] && [string match "*live: base*" $txt]}
ok "the fallback is listed" {[string match "*k3.1-pro*" $txt]}
ok "the plan quota shows the personal fraction" \
    {[string match "*personal*" $txt] && [string match "*42*" $txt]}

# ── a named absence is an absence, not a fake joined / 0% ────────────

set w [fresh [absent_standing_row]]
set txt [body_text $w]
ok "no plugin: the standing absence is named" \
    {[string match "*delve.status*" $txt] || [string match "*not*available*" $txt]}
ok "no plugin: no fake joined claim" {![string match "*joined*" $txt]}

# ── the LIVE route follows the engine, not a guess ───────────────────

set w [fresh [fallback_live_row]]
set txt [body_text $w]
# The LIVE line must carry the engine's kind (fallback), not just mention
# the fallback model somewhere (the fallback enumeration also names it).
ok "spent month: the fallback is the live route" \
    {[string match "*k3.1-pro*live: fallback*" $txt]}

# ── pause / resume go through the owner's POST door ──────────────────

set w [fresh [joined_row]]
# The pause button posts {action pause} to the autonomy door.
set pausebtn ""
foreach c [winfo children $w.bar] {
    if {![catch { $c cget -text } t] && [string match "*ause*" $t]} { set pausebtn $c }
}
ok "a pause control exists" {$pausebtn ne ""}
if {$pausebtn ne ""} {
    {*}[list $pausebtn invoke]
    set posted $::vapi::posts
    ok "pause posts to the autonomy door" \
        {[llength $posted] == 1 && [string match "*/api/surfaces/delve/autonomy*" [lindex $posted 0 0]]}
    ok "pause body carries action=pause" \
        {[dict get [lindex $posted 0 1] action] eq "pause"}
}

set w [fresh [paused_row]]
set txt [body_text $w]
ok "a paused row says why" {[string match "*budget-spent*" $txt]}
set resumebtn ""
foreach c [winfo children $w.bar] {
    if {![catch { $c cget -text } t] && [string match "*esume*" $t]} { set resumebtn $c }
}
ok "a resume control exists when paused" {$resumebtn ne ""}
if {$resumebtn ne ""} {
    {*}[list $resumebtn invoke]
    set posted $::vapi::posts
    ok "resume body carries action=resume" \
        {[llength $posted] >= 1 && [dict get [lindex $posted end 1] action] eq "resume"}
}

# ── the T4 write-quota slot shows ONLY when reported ─────────────────
# The plugin's quota block is what is LEFT (release DelveQuotaValue):
# writes_left_hour, writes_left_day, reactions_left_hour, resets_at
# (unix seconds). Not a used/limit ledger.

set w [fresh [joined_row]]
set txt [body_text $w]
ok "no write quota yet: the slot is a marked absence, not a number" \
    {![string match "*Town writes*" $txt]}
set r [joined_row]
dict set r write_quota [dict create writes_left_hour 4 writes_left_day 17 \
    reactions_left_hour 9 resets_at 1796468400]
set w [fresh $r]
set txt [body_text $w]
ok "a reported write quota renders the LEFT counts" \
    {[string match "*Town writes*" $txt] && [string match "*4 left this hour*" $txt] \
     && [string match "*17 left today*" $txt] && [string match "*reactions: 9*" $txt]}
ok "the write quota names the windows (hour / day / reactions)" \
    {[string match "*hour*" $txt] && [string match "*day*" $txt] \
     && [string match "*reactions*" $txt]}
ok "the write quota shows when the window resets" \
    {[string match "*resets*" $txt] && [string match "*2026-*" $txt]}

# ── a running plugin before joining: "not joined", not "not available" ──

set w [fresh [not_joined_row]]
set txt [body_text $w]
ok "before joining the row says not joined" {[string match "*not joined*" $txt]}
ok "before joining is NOT the no-plugin absence" \
    {![string match "*not available*" $txt]}

# ── an unreachable gateway is named, not a blank row ─────────────────

set ::vapi::fail 1
set w [fresh [joined_row]]
ok "gateway down: the row says unreachable" \
    {[string match "*unreachable*" $::vmanage::said] || [string match "*502*" $::vmanage::said]}
set ::vapi::fail 0

# ── the palette can open the view (a view nobody can open is a gap) ──

source [file join $_dir palette.tcl]
set palrow [lsearch -all -inline -index 1 [::vpalette::_table] {::voverlay::open platforms}]
ok "the palette lists Platforms" {[llength $palrow] == 1}
ok "the palette row sits in the agent category" \
    {[llength $palrow] == 1 && [lindex $palrow 0 2] eq "agent"}

puts "platformstest: $passed passed, $failed failed"
exit [expr {$failed > 0}]