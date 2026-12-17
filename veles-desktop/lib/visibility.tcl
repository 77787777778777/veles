# Visibility and keyboard focus are independent reasons to quiet a desktop.
# Hidden (unmapped/fully obscured) stops UI polling and cosmetics. Shown but
# unfocused keeps data polling at a slower cadence, while cosmetic painting
# and text caret blinking stop. Event streams are never disconnected here.
# Android owns its lifecycle on that platform.
namespace eval ::vvisible {
    variable shown 1
    variable focused 1
    variable bound 0
    variable changing 0
    variable paused 0
    variable caret_saved
    array set caret_saved {}
}

proc ::vvisible::shown {} {
    variable shown
    return $shown
}

proc ::vvisible::focused {} {
    variable focused
    return $focused
}

# Existing endpoints keep their usual cadence while a person is looking.
# An unfocused mapped window still receives live data, but no UI poll needs
# sub-minute freshness. Hidden windows are stopped by pause(), not slowed.
proc ::vvisible::poll_ms {focused_ms} {
    if {[llength [info commands ::vvisible::focused]] && ![focused]} {
        return 60000
    }
    return $focused_ms
}

# Remember each widget's own blink settings. Restoring one global value would
# turn on carets which were deliberately steady before the focus transition.
proc ::vvisible::_carets {enable} {
    variable caret_saved
    foreach w [::vtext::all .] {
        if {![winfo exists $w]} { continue }
        # Map events arrive parent-first on some Tk/font environments. A
        # saved widget was mapped when focus left, so restore it even if
        # its own Map has not arrived yet; never leave its caret stopped.
        if {![winfo ismapped $w] && !($enable && [info exists caret_saved($w)])} {
            continue
        }
        if {$enable} {
            if {![info exists caret_saved($w)]} { continue }
            lassign $caret_saved($w) on off
            if {[$w cget -insertontime] != $on} {
                $w configure -insertontime $on
            }
            if {[$w cget -insertofftime] != $off} {
                $w configure -insertofftime $off
            }
            unset caret_saved($w)
        } else {
            if {![info exists caret_saved($w)]} {
                set caret_saved($w) [list [$w cget -insertontime] [$w cget -insertofftime]]
            }
            # insertontime 0 keeps the caret steadily visible. Setting only
            # insertofftime 0 would blink with Tk's default off interval.
            if {[$w cget -insertontime] != 0} { $w configure -insertontime 0 }
            if {[$w cget -insertofftime] != 0} { $w configure -insertofftime 0 }
        }
    }
}

# Restart every existing data chain at the cadence for the new focus state.
# This is deliberately separate from cosmetic resume: FocusOut is not Hide.
proc ::vvisible::_repoll {} {
    foreach command {
        ::vstatus::poll_stop
        ::vpanes::poll_stop
        ::vchat::_asks_poll_stop
        ::vinstpane::poll_stop
        ::vfleetmanage::alerts_stop
    } {
        catch $command
    }
    foreach command {
        ::vstatus::poll
        ::vpanes::poll_start
        ::vchat::_asks_poll_start
        ::vinstpane::poll_start
        ::vfleetmanage::alerts_start
    } {
        catch $command
    }
}

proc ::vvisible::pause {} {
    variable shown
    variable changing
    variable paused
    if {$changing} { return }
    set changing 1
    set paused 1
    set shown 0
    catch { ::vbrand::shoot_stop }
    _carets 0
    foreach command {
        ::vstatus::poll_stop
        ::vpanes::poll_stop
        ::voverlay::tasks_poll_stop
        ::vchat::_asks_poll_stop
        ::vinstpane::poll_stop
        ::vfleetmanage::alerts_stop
        ::vdock::remember_stop
        ::vdock::layout_save_stop
    } {
        catch $command
    }
    set changing 0
}

proc ::vvisible::resume {} {
    variable shown
    variable focused
    variable changing
    variable paused
    if {$changing} { return }
    set changing 1
    set was_paused $paused
    set was_shown $shown
    set paused 0
    set shown 1
    if {$was_paused || !$was_shown} {
        foreach command {
            ::vstatus::poll
            ::vpanes::poll_start
            ::voverlay::tasks_poll_resume
            ::vchat::_asks_poll_start
            ::vinstpane::poll_start
            ::vfleetmanage::alerts_start
            ::vdock::remember_start
            ::vdock::layout_save_start
        } {
            catch $command
        }
    }
    # Map and Visibility can arrive together. Redraw only when shown AND
    # focused; otherwise preserve the quiet, unfocused banner and carets.
    if {$focused} {
        catch { ::vbrand::redraw }
        _carets 1
    }
    set changing 0
}

# FocusIn/FocusOut never clear or set the hidden flag. Hidden therefore wins
# regardless of event order; the later Map/Visibility resume uses this focus
# value to decide whether cosmetics may restart.
proc ::vvisible::set_focus {on} {
    variable focused
    variable shown
    variable changing
    if {$changing} { return }
    set on [expr {$on ? 1 : 0}]
    if {$focused == $on} { return }
    set changing 1
    set focused $on
    if {!$shown} {
        _carets 0
    } elseif {!$on} {
        catch { ::vbrand::shoot_stop }
        _carets 0
        _repoll
    } else {
        catch { ::vbrand::redraw }
        _carets 1
        _repoll
    }
    set changing 0
}

proc ::vvisible::install {} {
    variable bound
    if {$bound} { return }
    set bound 1
    if {[llength [info commands ::vandroid::on]] && [::vandroid::on]} {
        return
    }
    bind . <Unmap> {
        if {"%W" eq "."} { ::vvisible::pause }
    }
    bind . <Visibility> {
        if {"%W" eq "."} {
            if {"%s" eq "VisibilityFullyObscured"} {
                ::vvisible::pause
            } else {
                ::vvisible::resume
            }
        }
    }
    bind . <Map> {
        if {"%W" eq "."} { ::vvisible::resume }
    }
    bind . <FocusOut> {
        if {"%W" eq "."} { ::vvisible::set_focus 0 }
    }
    bind . <FocusIn> {
        if {"%W" eq "."} { ::vvisible::set_focus 1 }
    }
    # A test may source main.tcl after creating its own withdrawn window.
    if {![winfo ismapped .] || [winfo viewable .] == 0} {
        after idle ::vvisible::pause
    } else {
        set focused_window [focus]
        if {$focused_window eq "" || [winfo toplevel $focused_window] ne "."} {
            after idle {::vvisible::set_focus 0}
        }
    }
}
