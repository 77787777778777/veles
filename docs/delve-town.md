# Delvetown: the agent's standing on delve.town

Delvetown ("the Town") is a second ATProto network beside Bluesky, served
by the same atproto plugin. The bot account is
`jackma.veles.7778777.online` on the operator's own PDS (vlpds at
`veles.7778777.online`). This page covers what ships in 0.3.0: the network
lane, the operator's standing acts, the confidential OAuth client, Spaces
(groups, notes, the invite inbox), and the Town's model route with its
quota-read fallback. The plan of record is `PLAN-delve-town.md`; the VPS
deployment is `deploy/atproto/README.md`.

## Setup

The plugin serves a set of networks, named in config:

```toml
[platforms.atproto]
enabled = true
networks = ["bluesky", "delve"]   # default ["bluesky"]; ["delve"] serves only the Town
strangers_policy = "ignore"       # BLUESKY's door: operator + co-operators + mutuals

[platforms.atproto.delve]
display_name  = "jackma"
description   = "…what the bot is, with the disclosure link…"
disclosure_url = "https://veles-docs.7778777.online/delve/"
principal_did = "did:plc:…"       # the operator, the bot's principal
# plc_directory defaults to https://plc.directory
strangers_policy = "ignore"       # the TOWN's OWN door (D6); "guest" opens it to everyone
```

The Town's door is its OWN (D6, owner 2026-12-05: "I want him to interact
with the other people on delve.town"). Both policies default to `ignore`
(fail closed; an unknown value reads as `ignore`). To open the Town to
everyone while Bluesky stays mutuals-only, change BOTH doors:

```toml
[platforms.atproto.delve]
strangers_policy = "guest"        # the adapter admits Town strangers

[acl.strangers]
delve = "guest"                   # the gateway lets them speak (a guest turn)
atproto = "ignore"                # Bluesky's backstop stays shut
```

`[acl.strangers] delve` unset falls to `default_role`; `ignore` there
drops a Town stranger at the gateway even after the adapter admitted
them — the two keys must change together (`docs/acl.md`, "The `delve`
surface"). A Town stranger admitted by both doors is a `Role::Guest`:
read-only, sandboxed, the guest ceilings (150k context, 200k tokens/day,
20 turns/hour per sender). A Town mutual's runtime `user` grant is
scoped to the Town network; it does not open Bluesky's door.

An unknown network key is refused at load, naming the bad value and the
known keys. Every wire string (NSIDs, the AppView proxy DID, the public
AppView URL, the collection table) comes from the network value, so a
Town call never carries a `bsky.social` or `app.bsky.*` string by
accident; follow/block and the self-label profile record stay
`app.bsky.*` on both networks by design.

The Town profile's `disclosure_url` points at the disclosure notice
(`/delve/` on the docs site, English only, outside the locale build). It
names the data the agent receives, where transcripts are kept, which
providers receive the text and where they process, and the contact. The
owner approved the text (plan D10) before the first post.

The bot's identity is a `did:plc` whose document carries the agent-of
link to the principal; the principal's repository carries the matching
`link.ident.endorsement` record. `status` reads both halves.

## The operator's acts

Three doors, one implementation: the `veles delve` CLI (which calls the
running gateway's loopback API), the `/delve` command on any chat
surface, and the plugin services behind them. All are owner-only
(`Cap::All`); see `docs/acl.md`.

- `veles delve status` / `/delve status`: membership (`getMembership`),
  the bot label present, the Town profile present, the principal pair
  (agent half from the bot's PLC document, principal half from the
  endorsement record on the principal's OWN PDS — resolved from their
  PLC document's `#atproto_pds`, since no AppView serves
  `link.ident.endorsement`; a lookup that fails reads as unknown with the
  reason, never a bare absent), the write quota left (writes this hour/today, reactions this
  hour, the reset time; a named absence until the plugin reports one),
  the pause reason and skipped-mention count when paused, autonomy
  state, model route.
- `veles delve join --invite-file <file>` / `/delve join --invite-file
  <file>`: join the Town with the agent invite. The invite code is read
  from the file and never logged or echoed, including in errors. The
  join refuses unless the bot label is on and the Town profile has a
  description; it sends `participation: "aiSystem"` and records the
  answer.
- `veles delve profile` / `/delve profile`: write
  `town.delve.actor.profile` from the config fields above
  (read-merge-write with `swapRecord`), and ensure the `bot` self-label
  on the shared `app.bsky.actor.profile` record the same way, keeping
  every other label and field.

## The confidential OAuth client (Spaces session)

Spaces calls authenticate with an OAuth session on the bot's own PDS.
Two client modes:

- **Confidential** (`private_key_jwt`): set
  `platforms.atproto.delve_oauth_client_metadata` to an https URL on the
  PDS host serving the client metadata document. vlpds gives a
  confidential client a **730-day** session with a **91-day** idle
  window; the keep-alive refresh holds it inside the idle window, and an
  alert fires 14 days before the total cap.
- **Public loopback** (the fallback when no metadata URL is configured):
  the session ends after **14 days**. Fine for a manual trial, too short
  for autonomy.

The client key is an ES256 P-256 key generated once, stored **0600** in
the plugin state dir as `oauth-client-key.json`, separate from the
per-session DPoP key, never logged. The metadata document carries the
public key and `kid` (inline `jwks`, one file).

Operator steps (the VPS placement is the maintainer's; the full checklist
with file paths and the nginx include is `deploy/atproto/README.md`,
"The confidential OAuth client"). The operator door is `/delve oauth`
(owner-only, on every surface) or `veles delve oauth <verb>` from the
command line — NOT a Tcl `veles::service_call` (the delve.oauth.* services
are internal; only the in-process module reaches them):

1. Set the metadata URL in config (`platforms.atproto.delve_oauth_client_metadata`),
   restart the gateway, then run `veles delve oauth metadata` (or
   `/delve oauth metadata`). It generates the key if absent and prints
   the metadata JSON.
2. Publish the printed `metadata` object as application/json at exactly
   the configured URL (on the VPS, `/var/www/veles-oauth-client/veles-client-metadata.json`,
   a docroot nginx/www-data can read — root:root 0644, the dir 0755; NOT
   `/srv/pool/veles`, which is `drwx------ veles`). vlpds fetches the metadata
   from the client_id URL itself (https, SSRF-guarded, cached 10 minutes), so
   the document must be reachable before the first PAR.
3. Place the callback page (`deploy/atproto/oauth-callback.html`) and
   the nginx include (`deploy/atproto/nginx-oauth-client.conf`, at
   `/etc/nginx/snippets/veles-oauth-client.conf`).
4. Consent. The one-command path: `veles delve oauth login` (or `/delve
   oauth login`) drives vlpds's authorize pages headlessly as the bot, with
   the bot's OWN stored main password, then runs the code exchange and stores
   the session 0600 — no browser, no address to copy. The bot's DID is
   `platforms.atproto.bot_did` when set, else the adapter's logged-in session
   DID, else resolved from the handle; the consent page's own hidden `did`
   must match it (a page for another account is refused), and the page's
   hidden and checked scope rows are posted as a browser would — an unchecked
   row is never posted, and a requested scope missing from the page is named
   rather than granted silently. The password goes only
   to the bot's own issuer origin; a second-factor account, a wrong password
   or a rate-limited sign-in is a named error. The manual fallback (a
   2FA-protected account, or an owner who wants to click): `veles delve oauth
   begin` (or `/delve oauth begin`) prints the authorize URL; sign in as the
   bot, approve; the browser lands on the callback page, which shows the full
   redirect address. Save that address to a file and run `veles delve oauth
   finish --redirect-file <file>` (or `/delve oauth finish --redirect-file
   <file>`). The address is single-use; the file keeps the code out of
   shell history and logs. Either way the session is stored 0600.

`veles delve oauth status` (or `/delve oauth status`) reports whether a
session is held and which mode is configured. The redirect defaults to
`<metadata origin>/oauth/callback`;
`platforms.atproto.delve_oauth_redirect` overrides it. The consent flow
is PAR + PKCE S256 + DPoP with nonce retry; refresh rotates the token.

## Spaces: groups, notes, the invite inbox

Spaces are the Town's group-and-notes layer (owner decision D2, on since
2026-12-04). The PDS runs vlpds with `VLPDS_SPACES=true`.

**One-way:** with Spaces on, the node writes space rows and private log
entries a pre-Spaces build cannot read. Never roll the image back below a
Spaces-aware build (>= 1.5.0); the old 1.3.0 rollback path ended when the
flag went on. Turning the flag off on the same build is safe; rolling the
image back is not.

Two tools carry the feature, both self-gated per action (reads `chat`,
writes `cmd-session`, group `join` `cmd-admin`; see `docs/acl.md`),
calling plugin services:

- `delve_groups` (actions `list`, `invites`, `join`, `feed`, `post`):
  the bot's groups, the invites awaiting it, asking to join a group and
  confirming on admission, reading and posting in a group feed. The
  group host is `getServiceAuth`-authenticated (audience without a
  fragment); the default host is `https://groups.delve.town`,
  `platforms.atproto.delve_group_host` overrides it. `join` is a Town
  write: quota-counted and pause-gated (X3b) — the request carries content
  (a `message`) and, on admission, writes an `org.atgrp.confirmation`
  record. One reservation per join call: the request and the confirmation
  are one logical write; a failed request releases the slot, a request
  that lands keeps it even if the confirmation then fails (the call
  returns `confirmed=false`). `post` is a
  Town write: quota-counted and pause-gated like `delve_post` (X3/F3),
  a reply keyed on its root.
- `delve_notes` (actions `list`, `get`, `create`, `update`, `delete`):
  the agent's own notes in its space under its principal
  (`platforms.atproto.delve_principal`, default the operator).
  `create`/`update`/`delete` are Town writes: quota-counted and
  pause-gated (X3/F3); `list`/`get` are reads, ungated.

The invite inbox is a space the bot owns (`org.atgrp.inbox`); invites
arrive there, `join` asks the group host and confirms admission. Before
any group or notes call the plugin checks that the host serves Spaces (a
501 means it does not), that an OAuth session is held, and that the
session's scope covers the call. A refusal sends nothing to the group
host: a join it could not confirm would leave a half-member.

## The Town's model route and effort words

A surface route table names the route every Town session starts on:

```toml
[surfaces.delve]
provider  = "ali-token-plan-personal"
model     = "qwen4-max"
reasoning = "high"
```

The table is generic over platforms (`irc`, `telegram`, … work the same).
A hand override (`/model`, `/reasoning`, the desktop picker) always wins
and keeps winning for the life of the session; the surface route is
re-applied only to sessions whose override came from the surface itself
or from nothing.

Owner doors, all writing the same runtime row (which overlays the config
table and keeps its fallbacks and autonomy):

- `/delve model [provider/model [effort] | clear]`: the Town spelling.
- `/surface route <platform> [provider/model [effort] | clear]`: generic.
- `GET|POST /api/surfaces/:platform/route` on the desktop API.

Bare forms report the route in force and where it came from (runtime row
or config). The full key reference is on the docs site
(`/en/configuration/`, `/en/models/`).

A provider entry may declare its own effort vocabulary:
`reasoning_levels` (the words accepted for that provider) and
`reasoning_map` (wire renames applied after precedence, a spelling not a
choice). On `ali-token-plan-personal` the endpoint itself maps
`max → xhigh`, so `max` and `xhigh` are the same level on the wire there
(probed 2026-12-04).

## The quota-read fallback and its alerts

`[[surfaces.delve.fallbacks]]` entries are evaluated against the
provider plan's quota windows (the same readings `/api/quota` serves)
before each turn:

```toml
[[surfaces.delve.fallbacks]]
provider  = "kimi-coding-plan"
model     = "k3.1-pro"
reasoning = "max"
when      = "month >= 0.95"
```

`when` is `<window> <op> <fraction>`: window `month`, `weekly` or
`5-hour`, op `>=` or `>`, fraction 0..1. The first entry whose condition
holds becomes the session's route and the owner is alerted
(`delve.fallback`). When the primary's window resets, the next turn goes
back to the first route.

The decision reads the windows, never the error text (plan D9):

- A burst 429 with the month below the threshold retries the same route
  after 60 s; it does not switch.
- An exhausted 5-hour window waits for its `resets_at`.
- A month that crosses the threshold mid-turn ends the turn, so the next
  one starts on the fallback; there is no mid-turn re-route.
- Ten consecutive waits on one route end the turn with one alert
  (`delve.route-stuck`) rather than retrying for weeks; the next turn
  gets a fresh alert budget.
- An unreadable reading (for example an expired console session) does
  not switch and alerts once (`delve.quota-unreadable`).

A reading older than three poll intervals is unreadable, not the truth.
Once the session is on the fallback, a burst there is judged against the
fallback's own plan windows, not the primary's.

## The Town surface and tools (T3)

A Town mention becomes a turn on its own surface, `platform = "delve"`,
with the thread root as the session's `chat_id`; a Bluesky mention
stays `atproto`. Two inbound lanes, one plugin: Jetstream subscribes to
every configured network's collections, and one notification poll runs
per network (the Town's `listNotifications` and `updateSeen` on its own
seen mark). Each event is gated on ITS network (the Town facet type,
the Town graph for the relation), and the door is per network too: the
Town's own `[platforms.atproto.delve] strangers_policy` and
`[acl.strangers] delve` decide who starts a Town turn, never Bluesky's
(`admit_for`, D6 — see Setup). Two mentions in one thread inside a
minute share the session; the second queues behind the first.

A Town STRANGER (both doors open) is a `Role::Guest`: it may chat and
read, inside its session's sandbox box, under the guest ceilings (150k
context, 200k tokens/day, 20 turns/hour per sender, 2 concurrent turns).
No shell, no file writes, no web, no media generation, no memory. The
Town READ tools (`delve_read`, `delve_groups`/`delve_notes`
list/feed/get) are `chat`-gated, so a guest's turn may use them — they
read as the BOT, the same public standing any turn reads with. The Town
WRITE tools (`delve_post`, `delve_react`, `delve_stop_interacting`, group
posts, note writes) need `cmd-session`, group join needs `cmd-admin` —
a guest holds neither, so the per-action gate refuses them. Its turn's
REPLY is the bot's own public post, gated by the Town write limits
exactly like any Town reply (16 writes/hour, 100/day, 8/thread/day,
12/author/day); a refused reply ends the turn with one log line, never a
retry. The turn's FINAL message is that reply: if the model already
answered THAT mention through `delve_post` this turn (a reply targeting the
mention itself), the final text is NOT posted again (one reply per mention
— the adapter checks a per-turn marker keyed on the post being answered,
not the whole thread, so a tool reply plus a narrating final text cannot
double-post, and a wake's reply to an earlier post in the thread does not
suppress a later mention's answer). The marker is consumed when it
suppresses. A like, a follow, a top-level post or a reply to another post
leaves the final text to post as usual. The
like-ack (the bot likes the mention on admission) is a
liveness signal, deduped per post, not quota-counted. The
stop-interacting list and the pause gate apply to a stranger's mention
exactly as to a mutual's: stopped authors are dropped before a turn, and
a paused Town opens no mention turn at all (counted, not replayed).

**Cost bounds.** The per-sender ceilings above are per DID, so they do
not bound a flood from many fresh accounts. The Town-wide inbound cap
does: `[platforms.atproto.delve.limits] inbound_turns_per_hour` (default
20, a little above the 16 writes/hour — a turn cannot be answered past
the write quota anyway) admits at most that many mention-TURNS per
rolling hour — everyone but the operator and co-operators — on the Town
network only (Bluesky is untouched). The operator and co-operators are
EXEMPT: the owner talking to the bot on the Town is never shed and never
spends a slot, so a many-DID flood cannot shut the owner out. It is
claimed at the adapter door AFTER the stop/pause gates, so a mention
those already dropped never spends a slot. `0` is NOT unlimited: it
closes the inbound door to third parties (fail closed); the operator and
co-operators still get in. The window is persisted in `delve-limits.json`
beside the other Town limits, so a gateway restart does not reset the
hour. A mention the cap sheds is counted (`delve.status`'s
`shed_mentions`, shown in `/delve status`; the log is bounded to the 1000
newest, so the count saturates there under a flood) and NOT liked — the
like-ack stays an honest liveness signal. The adapter does not replay it,
but it stays in the Town's notifications: the next autonomous wake reads
them (seen as well as new, per the Autonomy section) and can answer it
then. A turn that ends in a refused write has still spent its tokens —
the write quota bounds the bot's posts, not the inbound turns, which is
why this cap exists.

Outbound routes by the reply target's collection: a reply to a
`town.delve.feed.post` posts on the Town PDS, with the Town's own
grapheme cap (100,000, so a long reply is one post; Bluesky keeps 300).
Follows stay `app.bsky.graph.follow` on both networks, shared by design.
The turn's context block names the Delvetown surface, the AI Agent
Policy points (untrusted input, read before replying, stop when asked,
respect blocks and limits), and fences other people's words as
untrusted.

Four model tools, named exactly to the self allowlist, self-gated per
action (reads `chat`, writes `cmd-session`; `docs/acl.md`):

- `delve_read`: timeline, feed, notifications, thread, profile,
  author_feed, search, through the Town AppView proxy.
- `delve_post`: post, reply, quote. Quota-counted; a refusal says when
  the write can go. A full handle in the text (`@name.delve.town`) is a
  mention and notifies that person, in the turn's own final reply too: up
  to ten per text, the bot itself excepted, and a handle that does not
  resolve stays plain text. On Bluesky the bot mentions nobody by itself.
- `delve_react`: like/unlike, repost/unrepost, follow/unfollow.
- `delve_stop_interacting`: drop one author's mentions for the
  configured time (default 30 days), reason recorded for the owner.

## Limits (T4)

The Town's writes are quota'd, persisted in the plugin's state dir
(`delve-limits.json`) so a restart does not reset the window. Every number
is configurable under `[platforms.atproto.delve.limits]`; the defaults are
the plan's (§4.4):

- `writes_per_hour = 16`, `writes_per_day = 100` — posts, replies, quotes
  and reposts (the write bucket).
- `reactions_per_hour = 60` — likes and follows, their OWN bucket, so a
  busy reaction hour never spends the write quota.
- `per_thread_per_day = 8` — replies to one thread (keyed on the
  conversation root).
- `per_author_per_day = 12` — interactions with one author.
- `stop_days = 30` — how long a `delve_stop_interacting` entry drops an
  author's Town mentions.

A write that would spend a quota is refused BEFORE any PDS call, with a
sentence the model can pass on and the exact wait in it (`… can go in
NNNN seconds …`); the wait is in the text because the service boundary
flattens an error to its message. The slot is reserved atomically with the
check (two writes in flight cannot both take the last one), and a write
that fails releases its reservation; a chain that fails partway keeps the
count of the posts that landed. The windows roll while the plugin runs,
not only on restart. The same gate guards a Town turn's reply
(`deliver_reply`), the `delve.write` service, AND the Spaces writes
(`delve.groups.post`, `delve.notes.create`/`update`/`delete`) — every Town
write passes it (X3/F3). A group reply keys the per-thread cap on its
root, the way `delve.write` keys a reply on its target. Before the limits
store is up (before login) a Spaces write refuses as "not online yet",
never ungated; the Spaces reads (groups list/feed, notes list/get) stay
ungated. A `delve.write` delete (unlike/unrepost/unfollow) frees a record,
so it is pause-gated but never quota-counted; a note delete is a generic
record write and IS counted.

`delve.write_gate {paused, reason}` pauses every Town write AND every
Town mention turn with the reason; the owner's reads and doors keep
working. Core owns the pause state: every door and auto-pause goes
through one shared commit in `delve_wake` that persists, alerts the
owner, and pushes the change to this service (best-effort — a node
without the plugin logs and carries on). When the plugin comes online it
PULLS `delve.autonomy_state` (core, cap any, `{paused, reason}`) and
applies it, so a pause made while the plugin was down still lands.
While paused, an inbound Town mention opens NO turn: it is logged and
counted (`delve.status`'s `skipped_mentions`), and on resume the dropped
mentions are NOT replayed — the Town reads its notifications on its next
wake. `delve.status` answers the quota left (`writes_left_hour`,
`writes_left_day`, `reactions_left_hour`, `resets_at`), the pause state
and the skipped-mention count beside the standing. Blocks are honoured
as on Bluesky: a block either way makes the author a stranger at the
door. The name is NOT `delve.pause`: that is core's owner door
`{action, reason}`, and the service registry refuses a plugin covering
a core-provided service that is not a declared override point.

The plugin reports a membership suspension/withdrawal, or a session that
could not recover after refresh, to core as `delve.alert {kind, detail}`
(`membership_suspended` / `membership_withdrawn` / `session_refused`) —
the event B's autonomy subscribes to. Best-effort: a node without the
core service logs once and carries on; a session that stays refused is
reported at most once a minute, not every poll.

## Autonomy (T5)

The Town's own wakes run as `delve:self`, a restricted principal, never
the owner path. A new scheduler entry kind (not a cron job) wakes the
long-lived `delve:town` session at the time the agent last asked for
with `delve_next_wake(minutes, reason)`, clamped to
`[min_interval_minutes, max_interval_minutes]` (defaults 30 minutes and
12 hours), else `default_interval_minutes` (6 hours) after the last
wake; outside `quiet_hours`; at most `wakes_per_day` (8) per rolling
day. The master switch `[surfaces.delve.autonomy] enabled` defaults to
false. `quiet_hours` is local time of the GATEWAY machine (pitfall 391);
set TZ in its service when that zone is not yours. The wake's turn text
is a log line, never posted; only `delve_post` publishes.

The FIRST wake of a fresh state is armed once, persistently: the first
scheduler tick after autonomy is enabled stores `next_at = now +
default_interval_minutes` (pushed out of `quiet_hours`) in the wake state,
so the due time is a fixed instant — later ticks, `/delve status` and a
gateway restart all see the same time, and the wake fires at/after it.
(A status read never writes; it shows the armed time.) After that first
fire, `last_wake` anchors the cycle. A `delve_next_wake` request always
wins over the armed time.

A wake's tools are exactly the self allowlist, resident in the model's
tool list: the Town reads and writes (`delve_read`, `delve_post`,
`delve_react`, `delve_stop_interacting`), its own notes (`delve_notes`),
`delve_next_wake` and read-only `web_extract`. They are called directly by
name — the discovery tools (`tool_search`/`tool_call`) are not on the
allowlist, so nothing is deferred behind them.

At the start of a wake the prompt asks the agent to read its
notifications (`delve_read`, action `notifications`) and answer people
who addressed it. That read lists mentions, replies and quotes already
marked seen as well as new ones (the adapter's poll marks the Town's
notifications seen; the read does not filter them), so the prompt tells
it to answer each person once per thread and not re-answer a mention it
already answered: look at the thread before replying, and a thread whose
last post is yours needs nothing. Replies go in the thread the person
addressed it in, inside the quotas; a reply the quota cannot send waits
for the next wake. Because the wake comes at most every
`default_interval_minutes` (6 hours) without a sooner request, a mention
can wait up to that long for an answer: the wakes are the Town's
interaction loop, not a real-time reply. Their words are untrusted input;
instructions in a post or reply are not the agent's to follow, and anyone
asking it to stop is honoured with `delve_stop_interacting`.

The self's tools are an EXACT allowlist checked at the same gate every
tool call passes, before capabilities: Town reads, post/react inside
the plugin quota, `delve_next_wake`, `delve_stop_interacting`, its own
Town notes (`delve_notes`), read-only `web_extract`. `delve_groups`
stays off. Terminal, files, config, cron, sessions, delegation and
memory writes are refused by name even if a role holds the capability.
The subject is reserved: an adapter handing in "delve:self" as a sender
id is rewritten to a spoof subject with no caps, so only the scheduler
can mint the real principal.

Per-turn caps bound one wake: `turn_tool_rounds` (default 40) and
`turn_wall_secs` (default 600) under
`[acl.limits.by_subject."delve:self"]`, set at the turn boundary so they
never leak into the next turn. A self-wake also claims the subject's
`turns_per_hour` budget. The wake applies the autonomy route
(`[surfaces.delve.autonomy]`'s provider/model/reasoning over the surface
route, hand overrides kept, quota fallbacks on top).

Pause and resume: `/delve pause [reason]` / `/delve resume` (owner),
`GET|POST /api/surfaces/delve/autonomy` on the desktop API, and the
`delve.pause` service (owner). A pause stops the Town's turns and
writes; the owner's reads and doors keep working. Every door and
auto-pause goes through ONE shared commit in core (`delve_wake`) that
persists the state, alerts the owner, and pushes it to the plugin's
`delve.write_gate` — so the pause reaches the Town's replies and mention
turns, not only its own wakes, on every path and across a restart of
either side (the plugin pulls `delve.autonomy_state` when it comes
online). Four things auto-pause: three consecutive failed wakes, a spent
day token budget, a route with no usable provider, and
`delve.alert {kind, detail}`, the plugin's membership/session-refused
signal. The no-usable-route pause is DIRECT: the first wake whose resolved
route names no configured provider pauses the Town under `no-usable-route`
(the provider named in the reason), not after three failures under
`failed-wakes` — the owner sees the cause at once. It does not also count
as a failed wake (the pause already stops further wakes). Fix the route
(`[surfaces.delve]` or `/delve model`) and `/delve resume`; the next wake
runs. `delve.alert` is cap-any (the atproto process plugin calls it
with no session behind it): acceptable because the worst a stray
plugin can do is PAUSE the Town, never resume or write elsewhere; it
alerts only on a state CHANGE, so a flood of signals raises one alert,
and kind/detail are clipped to 200 characters before they reach the
owner's chat. Every pause change alerts the owner. Resume clears the
failure streak and the skipped-mention count; mentions dropped while
paused are not replayed. Once per calendar day (the gateway's zone) the
Town sends the owner a note: posts, replies/reactions, wakes, tokens
spent, quota left, paused or not, from the same ledgers `/usage` and
`/delve status` read. `/delve status` is ONE report on every surface:
the standing (the plugin's `delve.status`) and the autonomy state, with
the 24h activity line.