# Configuration reference

The delve.town push staged its new config keys here (T6's surface route
tables, the provider effort vocabulary). T8 moved them to the docs site,
which is the published reference:

- `[surfaces.<platform>]`, `.autonomy`, `[[surfaces.<platform>.fallbacks]]`:
  <https://veles-docs.7778777.online/en/configuration/> ("Surface routes").
- `reasoning_levels` and `reasoning_map`, the quota-read fallback's retry
  and wait rules: <https://veles-docs.7778777.online/en/models/>
  ("Surface routes and effort words", "Quota-read fallbacks").
- The Delvetown operator page (setup, standing acts, the confidential
  OAuth client, Spaces): `docs/delve-town.md`.

This page stays as the citation pointer: code and plans cite
`docs/configuration.md` by name, and the bundled-docs test holds every
`docs/*.md` to a page. The rest of the config is documented inline in
`crates/veles-core/src/config.rs` and in `docs/command-center.md`; the
plan of record for these keys is `PLAN-delve-town.md` (§4.6, T6).

The staged text this page carried before the move is in git history
(`git log -p -- docs/configuration.md`, commit `d4d47a32` added it).

## `[acl.limits.by_subject.<subject>]` — per-turn caps (T5)

Two new optional keys on a subject's budget row bound ONE turn of that
subject, alongside the existing per-day/per-hour budgets:

```toml
[acl.limits.by_subject."delve:self"]
turn_tool_rounds = 40    # tool rounds one turn may run (0 = unlimited)
turn_wall_secs   = 600   # wall time one turn may take, seconds (0 = unlimited)
```

| key | meaning |
|---|---|
| `turn_tool_rounds` | replaces `[agent.guards] max_iterations` for this subject's turns. Absent = the global guard. |
| `turn_wall_secs` | the turn ends at the round boundary once this much wall time has passed, saying so in the transcript. Absent = no wall cap. |

The Town's self-driven principal `delve:self` (PLAN-delve-town.md D8/D11)
carries the defaults 40 rounds / 600 s even when the config names no row —
a self-driven wake is bounded on an unconfigured gateway. Its tool
allowlist is exact and not configurable: Town reads, post/react inside the
plugin quota, `delve_next_wake`, `delve_stop_interacting`, its own Town
notes (`delve_notes`), read-only `web_extract`. `delve_groups` stays off
(join/feed/invites are not in D11). Everything else — terminal, files,
config, cron, sessions, delegation, memory writes — is refused by name at
the same gate every tool call passes.
