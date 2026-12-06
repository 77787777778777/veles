#!/usr/bin/env tclsh
# Mutation proof for the source-versioned dirty revision and the
# version-only fleet consistency verdict. Restores every file on exit.
set root [file normalize [file join [file dirname [info script]] ..]]
cd $root
set backup [file join $::env(HOME) .cache veles-source-revision-mutation-2026-11-22]
file mkdir $backup
set files {
    crates/veles-frontends/build.rs
    crates/veles-frontends/src/fleet_obs.rs
    veles-desktop/lib/fleetdeploy.tcl
}
proc readfile {p} {set f [open $p r]; set s [read $f]; close $f; return $s}
proc putfile {p s} {set f [open $p w]; puts -nonewline $f $s; close $f}
foreach f $files {set saved($f) [readfile $f]}
proc restore {} {
    global files saved
    foreach f $files {putfile $f $saved($f)}
}
proc mutant {name file old new command} {
    global files saved
    set before $saved($file)
    if {[string first $old $before] < 0} {error "missing mutation anchor: $name"}
    putfile $file [string map [list $old $new] $before]
    set rc [catch {exec {*}$command >@ stdout 2>@ stderr} result]
    restore
    if {$rc == 0} {puts stderr "SURVIVED: $name"; exit 1}
    puts "RED: $name"
}
set failed [catch {
    mutant "dirty build loses its source checksum" \
        crates/veles-frontends/build.rs \
        {format!("{}-dirty-{}", &sha[..8], &digest[..12])} \
        {"unreported-dirty-build".to_string()} \
        [list direnv exec . bash -c {TMPDIR=/dev/shm cargo test -p veles-frontends --lib a_development_build_restamps_its_revision_after_edits_and_commits}]
    mutant "consistency compares revision again" \
        crates/veles-frontends/src/fleet_obs.rs \
        {    // The verdict is the actual release version, not a source revision.
    // A dirty build's checksum and a published snapshot's commit are
    // diagnostic facts, not different releases. Loaded components still
    // compare their own versions below.
} \
        {    let commits: Vec<Option<&str>> = compared.iter().map(|(_, f)| build_commit(f)).collect();
    let known: Vec<&str> = commits.iter().flatten().copied().collect();
    let maj = majority(&known);
    for ((n, f), commit) in compared.iter().zip(&commits) {
        match commit {
            None if compared.len() > 1 => why.entry(n.id).or_default().push("revision not reported".into()),
            Some(c) if maj != Some(*c) && known.iter().any(|o| o != c) => { why.entry(n.id).or_default().push("revision differs".into()); }
            _ => {}
        }
    }
} \
        [list direnv exec . bash -c {TMPDIR=/dev/shm cargo test -p veles-frontends --lib consistency_}]
    mutant "preflight rejects the dirty source stamp" \
        veles-desktop/lib/fleetdeploy.tcl \
        {|| [regexp {^[a-f0-9]{8}-dirty-[a-f0-9]{12}$} $revision]} \
        {} \
        [list direnv exec . bash -c {TMPDIR=/dev/shm bash scripts/one-tcl-test.sh fleetdeploytest}]
} why]
restore
if {$failed} {puts stderr $why; exit 1}
puts "all source-revision mutations are RED"
