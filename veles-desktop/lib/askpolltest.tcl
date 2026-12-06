#!/usr/bin/env wish
# veles-desktop/lib/askpolltest.tcl — the desktop must surface approvals
# from EVERY session, not only the ones this window has opened.
#
# THE BUG (PLAN-delve-town.md 0.3.0, commit c6086093): the desktop receives
# a session's live `ask` only on the event streams of sessions this window
# has opened. _redraw_asks keeps only the session on screen, although
# GET /api/asks returns every session's open asks. A session started over
# the API, by cron or in another window, and never opened here, reached the
# owner only on Telegram after ask_relay_delay_secs (default 60), then had
# 300 s before refusal. Session C's VPS approvals hit this.
#
# THE FIX: while attached, poll GET /api/asks every 5 s (one request in
# flight, a stale-reply snapshot guard). If no dialog is up, show the first
# open ask from ANY session. Never replace a dialog that is up. Close a
# dialog whose ask is no longer listed (answered elsewhere / withdrawn).
#
# These tests drive the poll callback ::vchat::_asks_polled directly with a
# stub /api/asks answer, against the REAL chat.tcl and the REAL ask.tcl
# (so ::vask::show / ::vask::resolved are the production ones).
#
# Run: Xvfb :57 & then
#   XVFB_RUNNING=1 DISPLAY=:57 wish veles-desktop/lib/askpolltest.tcl

set _dir [file dirname [file normalize [info script]]]

if {![info exists ::env(XVFB_RUNNING)]
    && !([info exists ::env(VELES_TK_TEST_FORCE)] && $::env(VELES_TK_TEST_FORCE) ne "")} {
    puts "SKIP: refusing to map a window on a real display."
    exit 0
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

source [file join $_dir paths.tcl]
source [file join $_dir theme.tcl]
::vt::palette_synthwave ::vt::T
source [file join $_dir i18n.tcl]
::vi18n::init
source [file join $_dir safeexec.tcl]

# ── the pieces chat.tcl leans on (the rendertest.tcl shape) ──────────
namespace eval ::vstatus { proc set_msg {m} { set ::vstatus::last $m } }
set ::vstatus::last ""
namespace eval ::vsidebar {
    proc refresh {} {}
    proc refresh_soon {} {}
    proc selected_sid {} { return "" }
    proc label_for {sid} { return "" }
    # The poll marks a session with an open ask through this.
    variable ask_marks {}
    proc mark_asks {sids} { set ::vsidebar::ask_marks $sids }
}
namespace eval ::vapi {
    proc get_json {args} { return [dict create themes {}] }
    proc chat_stop {{sid ""}} {}
    proc post_json {args} { return {} }
    proc unattached {} { return 0 }
    proc attached {} { return "test" }
    # The poll's fetch: record the callback so a test can answer it.
    variable asks_cb ""
    proc get_json_async {path cmd {ms 0}} {
        set ::vapi::asks_cb $cmd
        return "tok"
    }
}
namespace eval ::vfind  { proc reset_marks {} {} ; proc build {} {} }
namespace eval ::vedit  { proc hist_push {t} {} }
namespace eval ::va11y  { proc name {w t} {} ; proc tab_order {w} {} }
namespace eval ::vctx   { proc attach {w items} {} }
namespace eval ::vplace { proc centered {args} {} ; proc near {args} {} }
namespace eval ::vpanes { variable R .nonexistent }
namespace eval ::vstate {
    proc put {key value} { return 1 }
    proc merge {updates} { return 1 }
    proc all {} { return {} }
    proc get {key {default ""}} { return $default }
    proc repairs {} { return {} }
}

source [file join $_dir bindings.tcl]
source [file join $_dir keymap.tcl]
set ::vkeymap::current emacs
source [file join $_dir vtext.tcl]
source [file join $_dir media.tcl]
source [file join $_dir markdown.tcl]
source [file join $_dir jsonfield.tcl]
source [file join $_dir chat.tcl]
# The REAL ask dialog (show / resolved / current), not a stub.
source [file join $_dir ask.tcl]

::vt::use_theme synthwave

# A transcript widget so log_insert (the resolved line) has somewhere to go.
foreach f {.mid .mid.chatwrap .mid.chatwrap.chat .mid.chatwrap.chat.bar} { frame $f }
text .mid.chatwrap.chat.log -wrap word -state disabled
text .mid.chatwrap.chat.input
button .mid.chatwrap.chat.bar.send
button .mid.chatwrap.chat.bar.stop
button .mid.chatwrap.chat.bar.detach
update idletasks

# The window is looking at session ON-SCREEN; the asks below are parked for
# OTHER sessions this window never opened.
set ::vchat::session "ON-SCREEN"

proc ask_for {id sid} {
    return [dict create id $id session_id $sid kind approval \
        prompt "run a command?" detail "" \
        choices [list [dict create key allow label "allow"] \
                      [dict create key deny label "deny"]]]
}
proc answer_val {asks} { return [dict create asks $asks] }
proc dialog_up {} { return [winfo exists .ask] }
proc close_dialog {} {
    catch { grab release .ask }
    catch { destroy .ask }
    set ::vask::current ""
    set ::vask::current_sid ""
}

# ── case 1: an ask for a session NEVER opened here still shows ───────
puts "\nan ask parked for a session never opened produces the dialog"
close_dialog
set val [answer_val [list [ask_for "ask-C" "SESSION-C"]]]
::vchat::_asks_polled "" 1 $val
ok "the dialog is up" {[dialog_up]}
ok "it is session C's ask" {$::vask::current eq "ask-C"}
ok "labelled with its session" {$::vask::current_sid eq "SESSION-C"}
close_dialog

# ── case 2: a dialog that is up is NOT replaced by another session's ask ─
puts "\na poll listing another session's ask does not replace the dialog up"
close_dialog
# Show session A's ask first (the dialog up).
::vask::show [ask_for "ask-A" "SESSION-A"]
ok "A's dialog is up first" {[dialog_up] && $::vask::current eq "ask-A"}
# The poll lists A (still open) AND B (another session). A's dialog must
# stay: a dialog up is never replaced, and B waits for A to be answered.
set val [answer_val [list [ask_for "ask-A" "SESSION-A"] [ask_for "ask-B" "SESSION-B"]]]
::vchat::_asks_polled "ask-A" 1 $val
ok "A's dialog is still the one up" {$::vask::current eq "ask-A"}
ok "B's ask did not replace it" {$::vask::current_sid eq "SESSION-A"}
close_dialog

# ── case 2b: the early return — a closed dialog is not followed by a show ─
puts "\na poll that closes a resolved dialog does not then show another ask"
close_dialog
::vask::show [ask_for "ask-A" "SESSION-A"]
# A is gone (answered elsewhere); B is open. The poll closes A's dialog and
# must NOT then show B in the same pass — B appears on the NEXT poll.
set val [answer_val [list [ask_for "ask-B" "SESSION-B"]]]
::vchat::_asks_polled "ask-A" 1 $val
ok "A's resolved dialog closed" {![dialog_up]}
ok "B was not shown in the same pass" {$::vask::current eq ""}
close_dialog

# ── case 3: an ask answered elsewhere closes its dialog ──────────────
puts "\nan ask answered elsewhere closes its dialog on the next poll"
close_dialog
::vask::show [ask_for "ask-A" "SESSION-A"]
ok "A's dialog is up" {$::vask::current eq "ask-A"}
# The next poll lists NOTHING for A (answered on Telegram / phone).
set val [answer_val {}]
::vchat::_asks_polled "ask-A" 1 $val
ok "the dialog closed" {![dialog_up]}
ok "current cleared" {$::vask::current eq ""}

# ── case 4: the snapshot guard — a stale reply cannot close a fresher ask ─
puts "\na stale reply does not close a dialog that changed while it was out"
close_dialog
::vask::show [ask_for "ask-NEW" "SESSION-NEW"]
# The reply was taken when ask-OLD was on screen; ask-NEW is up now.
set val [answer_val {}]
::vchat::_asks_polled "ask-OLD" 1 $val
ok "the fresher dialog stays up" {[dialog_up] && $::vask::current eq "ask-NEW"}
close_dialog

# ── case 5: the sidebar is marked with the sessions that have open asks ─
puts "\nthe sidebar marks sessions with an open ask"
close_dialog
set val [answer_val [list [ask_for "ask-C" "SESSION-C"] [ask_for "ask-D" "SESSION-D"]]]
::vchat::_asks_polled "" 1 $val
ok "SESSION-C and SESSION-D are marked" {
    [lsearch -exact $::vsidebar::ask_marks "SESSION-C"] >= 0
    && [lsearch -exact $::vsidebar::ask_marks "SESSION-D"] >= 0
}
close_dialog
# An empty poll clears the marks.
::vchat::_asks_polled "" 1 [answer_val {}]
ok "the marks clear when no ask is open" {[llength $::vsidebar::ask_marks] == 0}

# ── case 6: the poll starts at startup/attach, not only on session open ─
# A window attached to a gateway with NO sessions never opens one, so
# _open_session_tail never runs. The first session born by cron/API that
# asks must still reach this window: rebuild_regions (run on every attach,
# and at startup) starts the poll. The tick skips while unattached.
puts "\nthe poll starts on attach even when no session is opened"
source [file join $_dir attach.tcl]
# rebuild_regions reaches for these; stub the ones the harness lacks.
namespace eval ::virc { proc reconnect {} {} }
namespace eval ::vpanes { proc refresh_files {} {} ; proc refresh_review {} {} }
namespace eval ::vstatus { proc poll_now {} {} }
::vchat::_asks_poll_stop
ok "the poll is stopped before attach" {$::vchat::asks_poll_after eq ""}
::vapp::rebuild_regions
ok "rebuild_regions started the poll" {$::vchat::asks_poll_after ne ""}
# And the started poll surfaces an ask for a session never opened here.
::vchat::_asks_poll_stop
close_dialog
set ::vchat::session ""
set val [answer_val [list [ask_for "ask-CRON" "SESSION-CRON"]]]
::vchat::_asks_polled "" 1 $val
ok "a cron-born session's ask shows with no session opened" {
    [dialog_up] && $::vask::current eq "ask-CRON"
}
close_dialog

# ── case 7: an attached BOOT starts the poll (boot does not call rebuild) ─
puts "\nan attached boot starts the poll with no session opened"
namespace eval ::vapi {
    proc instance_url {n} { return "http://x" }
}
namespace eval ::vtabs { proc select {t} {} }
namespace eval ::vstatus { proc set_attachment {d} {} }
::vchat::_asks_poll_stop
::vapp::boot
ok "boot started the poll" {$::vchat::asks_poll_after ne ""}
::vchat::_asks_poll_stop

puts "\naskpolltest: $passed passed, $failed failed"
exit [expr {$failed > 0 ? 1 : 0}]