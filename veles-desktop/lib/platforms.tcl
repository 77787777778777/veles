# veles-desktop/lib/platforms.tcl — the Platforms view (PLAN-delve-town.md
# T8). One row per platform the gateway runs; the Delvetown row is rich:
# membership + the ident.link principal pair, the autonomy state and next
# wake, the route (base, fallbacks, WHICH IS LIVE), the plan quota, and
# the T4 write-quota slot.
#
# Every judgment is the ENGINE's (/api/platforms/delve): the Tcl renders
# what it is told and never re-derives "which route is live" or "which
# plan" — the lesson the quota overlay teaches (a second implementation
# of "which pool is this" is how the desktop and engine came to disagree).
#
# Pause/resume are OWNER acts (D4): they go through the POST door
# /api/surfaces/delve/autonomy, never a model tool. Everything else here
# is read-only.
#
# "Town" / "Delvetown" is a PROPER NOUN: the row's name keeps it in every
# locale (the translator's glossary says so); only the frame words move.

namespace eval ::vplatforms {
    # The window's body grid row cursor, reset each fill.
    variable row 0
}

# Build the Platforms window. Called by ::voverlay::open platforms.
proc ::vplatforms::build {w} {
    ::vmanage::window $w [::vi18n::mc {Platforms}] 760x560
    ::vmanage::button $w.bar refresh [::vi18n::mc {Refresh}] \
        [list ::vplatforms::fill $w] [::vi18n::mc {re-read the platform rows}]
    ::vmanage::button $w.bar pause [::vi18n::mc {Pause Town}] \
        [list ::vplatforms::_pause $w] \
        [::vi18n::mc {stop the Town's turns and writes (owner)}]
    ::vmanage::button $w.bar resume [::vi18n::mc {Resume Town}] \
        [list ::vplatforms::_resume $w] \
        [::vi18n::mc {restart the Town's turns and writes (owner)}]
    set body [::vmanage::scrollframe $w body]
    # `body` here is the scrollframe's inner frame; keep a handle the
    # fill paints into. The window's $w.body is the outer frame.
    variable inner
    set inner $body
    return $w
}

# One label/value grid row. Returns the next free row.
proc ::vplatforms::_row {w r label value} {
    ttk::label $w.l$r -text $label -foreground $::vt::T(fg_dim)
    grid $w.l$r -row $r -column 0 -sticky w -padx {8 0} -pady 1
    ttk::label $w.v$r -text $value -wraplength 560 -justify left
    grid $w.v$r -row $r -column 1 -sticky w -padx {12 8} -pady 1
    return [expr {$r + 1}]
}

# A section header. Returns the next free row.
proc ::vplatforms::_head {w r text} {
    ttk::label $w.h$r -text $text -font {TkDefaultFont 10 bold}
    grid $w.h$r -row $r -column 0 -columnspan 2 -sticky w -pady {8 2}
    return [expr {$r + 1}]
}

# Paint the Delvetown row from ONE engine answer.
proc ::vplatforms::fill {w} {
    variable inner
    if {![info exists inner] || ![winfo exists $inner]} { return }
    foreach c [winfo children $inner] { destroy $c }
    set resp [::vmanage::get $w /api/platforms/delve]
    if {$resp eq ""} {
        # The reason is already on the status line (vmanage::get said it).
        ttk::label $inner.err -text [::vi18n::mc {unreachable — is the gateway up?}] \
            -foreground $::vt::T(fg_dim)
        grid $inner.err -row 0 -column 0 -sticky w -padx 8
        return
    }
    set r 0
    # The platform's name: a PROPER NOUN, kept untranslated.
    set r [_head $inner $r [::vi18n::mc {Delvetown}]]
    set r [_delve_row $inner $r $resp]
    return $r
}

# The Delvetown row's fields, from the aggregating answer.
proc ::vplatforms::_delve_row {w r d} {
    # ── standing: membership + the ident.link pair ──
    set st [::vapi::field $d standing [dict create]]
    set available [::vapi::field $st available false]
    if {$available eq "true" || $available == 1} {
        set v [::vapi::field $st value [dict create]]
        set m [::vapi::field $v membership [dict create]]
        set did [::vapi::field $m did ""]
        set status [::vapi::field $m status ""]
        set joined [::vapi::field $m joined ""]
        set mem [::vi18n::mc {joined}]
        if {$did eq "" && $status eq ""} {
            # A RUNNING plugin answers before joining: the membership is
            # default-empty, which is "not joined", NOT the no-plugin
            # absence (release standing.rs render()).
            set mem [::vi18n::mc {not joined}]
        } elseif {$status ne "" && $status ne "active"} { set mem $status }
        if {$did ne ""} { append mem " · $did" }
        if {$joined ne ""} { append mem " · $joined" }
        set r [_row $w $r [::vi18n::mc {membership}] $mem]
        set ah [::vapi::field $v agent_half [dict create]]
        set ph [::vapi::field $v principal_half [dict create]]
        set pair [format "%s → %s" \
            [::vapi::field $ah principal [::vi18n::mc {absent}]] \
            [::vapi::field $ph principal [::vi18n::mc {absent}]]]
        set r [_row $w $r [::vi18n::mc {principal pair}] $pair]
    } else {
        # A NAMED absence — never a fake "joined".
        set why [::vapi::field $st reason [::vi18n::mc {not available}]]
        set r [_row $w $r [::vi18n::mc {membership}] \
            [format [::vi18n::mc {not available — %s}] $why]]
    }

    # ── autonomy: on/off, paused (+why), next wake ──
    set a [::vapi::field $d autonomy [dict create]]
    set enabled [::vapi::field $a enabled false]
    set paused [::vapi::field $a paused false]
    set state [expr {($enabled eq "true" || $enabled == 1) \
        ? [::vi18n::mc {on}] : [::vi18n::mc {off}]}]
    if {$paused eq "true" || $paused == 1} {
        set why [::vapi::field $a pause_reason ""]
        set state [::vi18n::mc {paused}]
        if {$why ne ""} { append state " — $why" }
    }
    set r [_row $w $r [::vi18n::mc {autonomy}] $state]
    set next [::vapi::field $a next_wake ""]
    if {$next ne ""} {
        set r [_row $w $r [::vi18n::mc {next wake}] $next]
    }
    set today [::vapi::field $a wakes_today ""]
    set cap [::vapi::field $a wakes_per_day ""]
    if {$today ne ""} {
        set r [_row $w $r [::vi18n::mc {wakes today}] \
            [expr {$cap ne "" ? "$today / $cap" : $today}]]
    }

    # ── route: base, fallbacks, WHICH IS LIVE (the engine's) ──
    set rt [::vapi::field $d route [dict create]]
    set live [::vapi::field $rt live [dict create]]
    set kind [::vapi::field $rt live_kind base]
    set lp [::vapi::field $live provider ""]
    set lm [::vapi::field $live model ""]
    set lr [::vapi::field $live reasoning ""]
    set liveTxt "$lp / $lm"
    if {$lr ne ""} { append liveTxt " · $lr" }
    append liveTxt " ([::vi18n::mc {live}]: $kind)"
    set r [_row $w $r [::vi18n::mc {route}] $liveTxt]
    if {[::vapi::field $rt quota_unreadable false] in {true 1}} {
        set r [_row $w $r [::vi18n::mc {quota}] \
            [::vi18n::mc {no reading — staying on the base route}]]
    }
    set fbs [::vapi::field $rt fallbacks {}]
    foreach fb $fbs {
        set fp [::vapi::field $fb provider ""]
        set fm [::vapi::field $fb model ""]
        set fw [::vapi::field $fb when ""]
        set r [_row $w $r [::vi18n::mc {fallback}] "$fp / $fm · $fw"]
    }

    # ── plan quota (the engine's mapping + fraction) ──
    set q [::vapi::field $d quota [dict create]]
    set plan [::vapi::field $q plan ""]
    set frac [::vapi::field $q used_fraction ""]
    if {$plan ne ""} {
        set qtxt $plan
        if {$frac ne ""} {
            append qtxt [format " · %.0f%%" [expr {$frac * 100}]]
        } else {
            append qtxt " · [::vi18n::mc {no reading}]"
        }
        set r [_row $w $r [::vi18n::mc {plan quota}] $qtxt]
    }

    # ── T4 write-quota slot: ONLY when the API reports one ──
    # The plugin's quota block is what is LEFT (DelveQuotaValue):
    # writes_left_hour, writes_left_day, reactions_left_hour, resets_at
    # (unix seconds). Absent until the plugin's limits store is up.
    set wq [::vapi::field $d write_quota ""]
    if {$wq ne ""} {
        set wh [::vapi::field $wq writes_left_hour ""]
        set wd [::vapi::field $wq writes_left_day ""]
        set rh [::vapi::field $wq reactions_left_hour ""]
        set line [format [::vi18n::mc {%1$s left this hour · %2$s left today · reactions: %3$s left this hour}] $wh $wd $rh]
        set rs [::vapi::field $wq resets_at ""]
        if {$rs ne "" && [string is wideinteger -strict $rs]} {
            append line " · [::vi18n::mc {resets}] [clock format $rs -format {%Y-%m-%d %H:%M UTC} -timezone :UTC]"
        }
        set r [_row $w $r [::vi18n::mc {Town writes}] $line]
    }
    return $r
}

# Pause the Town's turns and writes — the owner's POST door (D4).
proc ::vplatforms::_pause {w} {
    set resp [::vmanage::post $w /api/surfaces/delve/autonomy \
        [dict create action pause reason "owner pause (Platforms view)"]]
    if {$resp ne ""} {
        ::vmanage::say $w [::vi18n::mc {Town paused}] ok
        fill $w
    }
}

# Resume the Town's turns and writes — the owner's POST door (D4).
proc ::vplatforms::_resume {w} {
    set resp [::vmanage::post $w /api/surfaces/delve/autonomy \
        [dict create action resume]]
    if {$resp ne ""} {
        ::vmanage::say $w [::vi18n::mc {Town resumed}] ok
        fill $w
    }
}