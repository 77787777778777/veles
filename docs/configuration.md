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

## `[tls]` — which curves veles's TLS takes (PLAN-pq.md D5)

```toml
[tls]
curves = "minimal"   # every connection that is not web reading (default)
web_curves = "all"   # web reading only (default)
```

Each takes one of two words:

| word | key exchange | server certificates |
|---|---|---|
| `"minimal"` | X25519MLKEM768 (the ML-KEM hybrid), then X25519 | RSA only, the chain signed with RSA too |
| `"all"` | the same first, then P-256 and P-384 | RSA, ECDSA (P-256, P-384, P-521), Ed25519 |

`curves` governs model providers, MCP servers, pool peers, Telegram, IRC,
Bluesky, `veles install`, plugin downloads and native plugins' sockets.
`"minimal"` takes no NIST curve, because P-256 may be broken. It is RSA
only, not "everything but P-256", because the big endpoints choose their
certificate by "does the client do ECDSA": a client that refuses only
P-256 is still sent the P-256 certificate, and the handshake fails
(HANDOFF pitfall 393). Every endpoint veles itself needs serves an RSA
chain when asked for one (measured 2026-12-07).

`web_curves` governs only fetching pages and files at a URL the model, a
message or a search names: web_extract, web_search's result pages, an
image URL for vision_analyze, a `MEDIA:` URL. It defaults to `"all"`
because, measured 2026-12-07, 9 of 40 well-known sites have no RSA
certificate at all (en.wikipedia.org, news.ycombinator.com, nixos.org,
letsencrypt.org, lwn.net, codeberg.org, sqlite.org, wiki.archlinux.org,
lobste.rs).

A server that offers only what `"minimal"` refuses fails with an error
that says so and names the setting to change. Both are read once at
start: a change takes effect when veles next starts. Before any config
exists (`veles install`, a bootstrap), `VELES_TLS_CURVES=minimal|all`
says the same as `curves`; the gateway passes its `curves` to the process
plugins it starts the same way. Any other word in the config is a config
error that names the two; in the variable it is logged with the two and
means `"minimal"`.

Not governed by `[tls]`: git's and curl's own TLS (Android's bundled git,
the desktop's tclcurl, `install.sh`), and the headless browser (Chromium)
behind the browser tools. They keep their own.
