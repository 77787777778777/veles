#!/usr/bin/env tclsh
# Mutation checks for the 0.3.3 fixes: each mutation takes one fix back, and
# its test must turn red. The file is restored at once.
#   nix develop -c tclsh scripts/mutcheck-2026-12-31-errata-0.3.3.tcl ?FILTER?
# FILTER is a part of a mutation's name, or a package (veles-core,
# veles-atproto, veles-frontends): the packages can run side by side, each
# in a tree of its own.
set root [file normalize [file dirname [file dirname [info script]]]]
cd $root
set C crates/veles-core/src
set P crates/veles-atproto/src
set core {-p veles-core --lib}
set front {-p veles-frontends --lib}
set at {-p veles-atproto --lib}
set mutations [list \
  [list {an IRC question names no network} $C/ask.rs \
    {.or_else(|| sender_network(&req.session_id, &self.platform));} {;} \
    $front gateway::tests::a_question_reaches_the_irc_network_it_was_asked_on] \
  [list {a set route is not used} $C/ask.rs \
    {.route
                .clone()
                .or_else(} {.route
                .clone()
                .filter(|_| false)
                .or_else(} \
    $core ask::tests::a_question_goes_to_the_channel_on_its_own_network] \
  [list {an undelivered question ends the ticket ask} $C/remotetool.rs \
    {                    Some(answer) if !answer.timed_out =>} \
    {                    Some(answer) =>} \
    $core remotetool::tests::a_question_that_was_not_delivered_leaves_the_signer_to_decide] \
  [list {an undelivered question counts as asked} $C/remotetool.rs \
    {elapsed < limit} {false} \
    $core remotetool::tests::a_ticket_nobody_was_asked_for_says_so] \
  [list {the Town reply carries no mentions} $P/adapter.rs \
    {let auto = crate::post::build_facets(net, chunk, &mentions, &urls);} \
    {let auto = crate::post::build_facets(net, chunk, &[], &urls); let _ = &mentions;} \
    $at adapter::double_reply_tests::a_handle_in_a_town_post_is_a_mention_on_both_write_paths] \
  [list {the Town tool carries no mentions} $P/adapter.rs \
    {let facets = crate::post::build_facets(net, chunk, &mentions, &urls);} \
    {let facets = crate::post::build_facets(net, chunk, &[], &urls); let _ = &mentions;} \
    $at adapter::double_reply_tests::a_handle_in_a_town_post_is_a_mention_on_both_write_paths] \
  [list {code output mentions people} $P/adapter.rs \
    {let mentions = if shaped_from_code(msg)} {let mentions = if false} \
    $at adapter::double_reply_tests::code_output_and_bluesky_text_mention_nobody_by_themselves] \
  [list {Bluesky text mentions people} $P/adapter.rs \
    {if net.key != crate::network::Network::DELVE.key } {if false } \
    $at adapter::double_reply_tests::code_output_and_bluesky_text_mention_nobody_by_themselves] \
  [list {an address is a mention} $P/post.rs \
    {if glued } {if false && glued } \
    $at post::tests::mentions_are_read_where_a_person_would_read_them] \
  [list {a mention inside a link gets a facet} $P/post.rs \
    {if linked.iter().any(|&(a, b)| start < b && end > a) } {if linked.len() > 99 } \
    $at post::tests::each_mention_gets_its_own_facet_and_a_link_keeps_its_range] \
  [list {the lane asks for likes and follows too} $P/network.rs \
    {if !cols.contains(&n.post()) } {cols.extend(n.jetstream_collections()); if !cols.contains(&n.post()) } \
    $at network::delve_table::the_lane_asks_for_posts_and_for_a_sign_of_life] \
  [list {the Town alone has no sign of life} $P/network.rs \
    {cols.extend(networks.first().map(|n| n.follow().to_string()));} {} \
    $at network::delve_table::the_lane_asks_for_posts_and_for_a_sign_of_life] \
  [list {a reconnect starts from the last write} $P/filter.rs \
    {position = Some(cur);} {position = None;} \
    $at filter::tests::a_reconnect_resumes_at_the_last_event_and_not_at_the_last_write] \
  [list {a server that is away costs the cursor} $P/filter.rs \
    {let mut served = Served::NotReached;} {let mut served = Served::Silence;} \
    $at filter::tests::a_server_that_is_away_or_breaks_off_does_not_cost_the_cursor] \
  [list {a broken connection costs the cursor} $P/filter.rs \
    {if resumed && served == Served::Silence} \
    {if resumed && (served == Served::Silence || (served == Served::Commits && end.is_err()))} \
    $at filter::tests::a_server_that_is_away_or_breaks_off_does_not_cost_the_cursor] \
  [list {a refused cursor is offered again} $P/filter.rs \
    {if resp.status().is_client_error() } {if false && resp.status().is_client_error() } \
    $at filter::tests::a_server_that_is_away_or_breaks_off_does_not_cost_the_cursor] \
  [list {the backlog lines flap} $P/filter.rs \
    {if backlog > BACKLOG_CAUGHT_UP } {if false && backlog > BACKLOG_CAUGHT_UP } \
    $at filter::tests::a_backlog_warns_once_per_stretch_and_says_when_it_caught_up] \
  [list {a user may not have an image looked at} $C/acl.rs \
    {MediaGen, Tts, Browser,
                    Vision,} {MediaGen, Tts, Browser,} \
    $core acl::tests::a_user_may_have_an_image_looked_at_and_a_guest_may_not] \
  [list {an old copy hides the bundled plugin} $C/plugins.rs \
    {&& superseded(q, &p)} {&& false && superseded(q, &p)} \
    $core plugins::tests::an_unedited_copy_of_an_earlier_release_does_not_hide_the_bundled_one] \
  [list {the driver changes without its digest} plugins/examples/tcl-anthropic-driver/plugin.tcl \
    {set parts [lsearch -all -inline -not -index 0 $parts "system"]} \
    {set parts [lsearch -all -inline -not -index 0 $parts "system"] ;# edited} \
    $core plugins::tests::the_bundled_driver_lists_its_own_digest_last] \
  [list {the limit is for the whole answer} $C/providers.rs \
    {reqwest::Client::builder().read_timeout(silence)} {reqwest::Client::builder().timeout(silence)} \
    $core providers::tests::the_time_limit_is_for_silence_and_not_for_the_whole_answer] \
  [list {the session header is not sent} $C/providers.rs \
    {for name in &self.names } {for name in self.names.iter().take(0) } \
    {-p veles-core --test session_header} session_headers_carry_a_neutral_id_of_the_session] \
  [list {finished shells first} $C/tasks.rs \
    {(t.status.is_terminal(), std::cmp::Reverse(t.id))} {(!t.status.is_terminal(), std::cmp::Reverse(t.id))} \
    $core shells::tests::a_list_tells_a_sessions_own_shells_from_the_others] \
  [list {the list mixes the sessions} $C/shells.rs \
    {    if everyone } {    if true || everyone } \
    $core shells::tests::a_list_tells_a_sessions_own_shells_from_the_others] \
  [list {a user stops the monitor of another session} $C/monitor.rs \
    {crate::tasks::cancel_for(id, session)} {{ let _ = session; crate::tasks::cancel(id) }} \
    $core monitor::tests::cancel_stops_a_monitor_and_stays_quiet] \
  [list {nothing is said at the end of a turn} $C/agent.rs \
    {if let Some(running) = crate::tasks::still_running(&self.session_id)} \
    {if let Some(running) = crate::tasks::still_running("")} \
    $core agent::tests::what_still_runs_is_told_after_a_compaction_and_at_the_end_of_a_turn] \
  [list {a compaction forgets the running shells} $C/agent.rs \
    {.chain(running_msg)} {.chain(running_msg.filter(|_| false))} \
    $core agent::tests::what_still_runs_is_told_after_a_compaction_and_at_the_end_of_a_turn] \
  [list {a completion does not name what is left} $C/agent.rs \
    {Some(t) if i == last =>} {Some(t) if i > last =>} \
    $core agent::tests::what_still_runs_is_told_after_a_compaction_and_at_the_end_of_a_turn] \
  [list {the terminal lists finished tasks first} crates/veles-frontends/src/tui.rs \
    {            t.status.is_terminal(),
            task_section(t.kind),} {            false,
            task_section(t.kind),} \
    $front tui::tui_tests::the_task_browser_opens_on_running_work_and_keeps_its_question_in_view] \
  [list {the terminal's rows do not scroll} crates/veles-frontends/src/tui.rs \
    {rows.into_iter().skip(from).take(room)} {rows.into_iter().skip(from.min(0))} \
    $front tui::tui_tests::the_task_browser_opens_on_running_work_and_keeps_its_question_in_view] \
]

proc slurp {file} {
    set fh [open $file r]; fconfigure $fh -encoding utf-8 -translation lf
    set s [read $fh]; close $fh
    return $s
}
proc spit {file s} {
    set fh [open $file w]; fconfigure $fh -encoding utf-8 -translation lf
    puts -nonewline $fh $s; close $fh
}
proc run_test {target filter} {
    set out ""
    catch {exec cargo test -j 4 {*}$target $filter -- --exact --test-threads=1 2>@1} out
    if {[regexp {error\[E[0-9]+\]|could not compile} $out]} { puts $out; return NOCOMPILE }
    if {![regexp {running ([1-9][0-9]*) tests?} $out]} { return NO-SUCH-TEST }
    return [expr {[string match "*test result: FAILED*" $out] ? "RED" : "GREEN"}]
}
set filter [lindex $argv 0]
set red 0
set other 0
foreach m $mutations {
    lassign $m name file find repl target test
    if {$filter ne "" && [string first $filter $name] < 0
        && [lsearch -exact $target $filter] < 0} { continue }
    set orig [slurp $file]
    if {[string first $find $orig] < 0} {
        set r PATTERN-MISSING
    } else {
        spit $file [string map [list $find $repl] $orig]
        if {[catch {run_test $target $test} r]} { set r "ERROR: $r" }
        spit $file $orig
    }
    puts "[format %-48s $name] $r"
    flush stdout
    if {$r eq "RED"} { incr red } else { incr other }
}
puts "0.3.3 mutations: $red red, $other not"
exit [expr {$other > 0}]
