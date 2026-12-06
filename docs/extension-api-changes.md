# Extension API changes

Newest first. Each heading is `## <version> sha256:<the first 16 hex
digits of docs/extension-api.json's sha256>`, and the gate checks the
newest one against the spec (`crates/veles-cli/tests/ext_api.rs`).
`veles plugins api --stamp` prints the heading for the spec as it is.
Every entry says what changed and what a plugin author has to do. See
[extending.md](extending.md), "How a change to the API is published".

## 0.13 sha256:0591ef1c4333737a (2026-12-05)

The atproto plugin's Delvetown OAuth consent gains a headless operator door
(T9, PLAN-delve-town §4.7): the bot's one-time consent no longer needs a
human at a browser. The `delve.oauth.*` services were already internal; what
was missing was an operator command that reaches them. `/delve oauth
<status|metadata|begin|login|finish>` (and `veles delve oauth <verb>`) is now
a builtin on every surface, owner-only (Cap::All), forwarded through the
in-process atproto-cmd module like `/delve join`.

Added:
- `delve.oauth.login` (service, internal): drive vlpds's own authorization
  pages headlessly as the bot, with the bot's OWN stored main password
  (PAR + PKCE S256 + DPoP, then the authorize → sign-in → consent pages),
  then run the SAME code exchange `delve.oauth.finish` runs; the session is
  stored 0600. The password goes only to the bot's own issuer origin
  (redirect-following disabled; a client metadata URL of another origin is
  refused before any password is sent). A second-factor account, a wrong
  password or a rate-limited sign-in is a named error naming the manual
  `begin`/`finish` fallback. Nothing prints or logs the password, the csrf,
  the code, the verifier, tokens or HTML pages. Params `{}`; answer
  `{did, scope, confidential, stored, accessExpiresAt}`. An operator act:
  reachable only through `/delve oauth login`, never a model tool, never
  triggered by autonomy, a wake or a mention.

Author action: none for existing plugins. A plugin that calls the new
service must be an in-process module (it is internal); the operator door is
`/delve oauth login` / `veles delve oauth login`. `begin`/`finish` stay as
the manual browser fallback.

## 0.12 sha256:7d3f07184f7f432b (2026-12-05)

The atproto plugin gains Delvetown standing services (PLAN-delve-town T2),
the Delvetown Spaces services — groups, notes, the invite inbox and the
bot's OAuth session (T7 + the confidential client, §4.7) — and the Town
surface (T3): the read/write services and the stop-interacting list,
backing the delve_read/delve_post/delve_react/delve_stop_interacting model
tools. One 0.12: every half ships in release-0.3.0.

Added:
- `delve.status` (service, cap `any`): the bot's standing in Delvetown —
  membership, the `bot` self-label, the Town profile, and each half of the
  ident.link principal pair, with a rendered report. Params `{}`; answer
  `DelveStatusValue`.
- `delve.join` (service, internal): join Delvetown
  (`town.delve.membership.join`, `participation: "aiSystem"`). Params
  `DelveJoinParams {invite_code}`; answer `DelveMembershipValue`. An
  operator act: the invite is read from a file by the caller and never
  logged; refuses unless the label and a Town description are present.
- `delve.profile` (service, internal): write the Town profile from config
  and ensure the `bot` self-label, read-merge-write with `swapRecord`.
  Params `{}`; answer `DelveProfileWritten`.
- `delve.oauth.status` (service, internal): the bot's Delvetown OAuth
  session — held, scope, issuer, client kind (public loopback or
  confidential `private_key_jwt`), lifetimes and the expiry alert.
- `delve.oauth.begin` (service, internal): begin the ONE browser consent
  (PAR + PKCE S256 + DPoP); answers the authorize URL. Confidential mode
  refuses until the client metadata is published, and refuses a scope
  wider than the published one.
- `delve.oauth.finish` (service, internal): finish the consent from the
  browser's redirect address — state + account check, code exchange,
  session stored 0600.
- `delve.oauth.client_metadata` (service, internal): generate the
  confidential client key once (0600, separate from the session DPoP key)
  and print the metadata document to publish at the client_id URL.
- `delve.groups.list` (service, internal): the bot's Delvetown groups
  (service-auth to the group host, `aud` without a fragment).
- `delve.groups.invites` (service, internal): the bot's group invites;
  ensures the invite inbox (a publicwrite memberspace) first.
- `delve.groups.join` (service, internal): ask to join a group; writes the
  `org.atgrp.confirmation` record on admission.
- `delve.groups.feed` (service, internal): the bot's OWN posts in a group's
  feed (reading other members' repos needs the space credential chain,
  not built in 0.3.0).
- `delve.groups.post` (service, internal): post or reply in a group's feed
  space (`Network::DELVE.post()`).
- `delve.notes.list` / `delve.notes.get` / `delve.notes.create` /
  `delve.notes.update` / `delve.notes.delete` (services, internal): the
  bot's agent notes in its agent space
  (`at:space/<principal>/town.delve.space.agent/<agent>`). The principal's
  client creates the space; the tools refuse clearly until it exists.
- `delve.query` (service, cap `any`, T3): one read-only Town AppView query
  (`town.delve.*.get*|search*|list*`) as the bot, proxied to the Town
  AppView. Params `DelveQueryParams {method, params}`; answer
  `AppviewQueryValue`. A non-read method is refused.
- `delve.write` (service, internal, T3): one Town write as the bot —
  post, reply, quote, like, unlike, repost, unrepost, follow, unfollow.
  Params `DelveWriteParams {action, text, target, did, rkey, langs}`;
  answer `DelveWritten {uris, cids}`. The app's content is `town.delve.*`;
  follows/unfollows are the SHARED `app.bsky.graph.*` (never
  `town.delve.graph.*`).
- `delve.stop_interacting` (service, internal, T3): drop one author's
  Town mentions for the configured time (default 30 days). Params
  `DelveStopParams {did, reason}`; answer `{}`.
- `delve.write_gate` (service, internal, T4 + Integration 3 X2): pause
  (`paused: true`, with a reason) or resume (`paused: false`) the Town's
  writes AND its mention turns. While paused, `delve.write` and a turn's
  reply refuse with the reason and no Town turn opens for an inbound
  mention (counted in `delve.status`'s `skipped_mentions`, not replayed on
  resume); the owner's reads and doors keep working. Params
  `DelveWriteGateParams {paused, reason}` (an empty reason on a pause means
  "paused by the owner"); answer `null`. Core PUSHES every pause change
  here through delve_wake's one shared commit; the plugin PULLS
  `delve.autonomy_state` when it comes online. NOT named `delve.pause`:
  that name is core's owner door `{action, reason}` — a plugin providing
  it covered core's handler with incompatible params (the X2 collision
  this name retires; the registry now refuses a plugin covering a
  core-provided service that is not a declared override point).
- `delve.autonomy_state` (service, core provides it, X2): the Town's
  persisted pause state, core's authoritative answer. No params; answer
  `{paused, reason}`. Cap `any` (a process plugin calls it with no session
  behind it, the `delve.alert` posture). The plugin pulls it right after
  login and applies it to its write gate, so a pause made while the plugin
  was down still lands.
- `delve.alert` (service, core provides it, T4): the plugin reports a
  Town membership suspension/withdrawal or a session refused after
  refresh as an event B's autonomy subscribes to. Params
  `DelveAlertParams {kind, detail}` (`kind` is `membership_suspended`,
  `membership_withdrawn` or `session_refused`); answer `{}`. The plugin
  only calls it; a node without the core service logs once and carries on.

The Town's writes are quota'd (T4, `[platforms.atproto.delve.limits]`):
16/h and 100/day for posts/replies/reposts, likes+follows their own 60/h
bucket, 8 replies/thread/day and 12 interactions/author/day, a
stop-interacting list (30 days) and blocks honoured. A refusal carries
`retry_after_secs` and a sentence the model can pass on; the wait is in
the sentence itself, since the service boundary flattens an error to its
message. `delve.status` answers `quota {writes_left_hour, writes_left_day,
reactions_left_hour, resets_at}` and `paused` beside the standing. The
Spaces writes (`delve.groups.post`, `delve.notes.create`/`update`/`delete`)
pass the same write-quota + pause gate (X3/F3): a generic record write to
the Town PDS counts against the write bucket, a group reply keys the
per-thread cap on its root, and before the limits store is up a write
refuses as "not online yet". The Spaces reads stay ungated.

What a plugin author has to do: nothing. Existing API 0.11 operations and
manifests remain valid. The new services are provided by the atproto
plugin; a caller reaches them through the service registry like any other.

## 0.11 sha256:866fd01868c96e63 (2026-11-03)

Tcl plugin manifests can declare a source version, and native Anthropic
provider drivers can receive an opt-in Message Threads request.

Added:
- Optional `version` in `plugin.toml`. It is a descriptive release label;
  source hashes, not version strings, decide whether a user copy and a
  bundled copy contain the same source.
- Provider-driver requests can carry a top-level `thread` object and the
  reserved `veles.message_threads.enabled` marker when the operator has
  opted into the Anthropic Message Threads beta. Existing drivers without
  that opt-in receive no thread object and require no change.
- Qualified driver names retain the full owner prefix, including
  `tcl:<plugin>:<driver>` and `so:<plugin>:<driver>`, so two same-named
  drivers can be selected deliberately.

What a plugin author has to do: nothing. Existing API 0.10 operations and
manifests remain valid. A driver implementing the Anthropic beta must
translate `thread` itself; it is not a generic OpenAI request field.

## 0.10 sha256:40729d740135033b (2026-10-29)

`veles::http_post` takes a total timeout.

Changed:
- `::veles::http_post url body ?content_type? ?headers_json? ?timeout_secs?`:
  the new fifth argument is the call's total timeout in seconds, 1 to
  900; absent or empty is the 30 seconds it always was. The same op through
  `host_call` takes the same five arguments.
- A provider driver's request now carries `veles.timeout_secs` (600, what
  the engine's own provider client allows a call) and `veles.cache_ttl`
  (the provider entry's `cache_ttl`, `"5m"` or `"1h"`, empty when unset).

What a plugin author has to do: nothing, unless you write a provider
driver that makes non-streaming calls with `http_post`. Then pass
`veles.timeout_secs` as the fifth argument when the request carries it:
a non-streaming answer arrives only once the model has written all of
it, and a long one takes more than 30 seconds. Pass it only when it is
there, so your driver keeps working on an older veles, whose `http_post`
refuses a fifth argument.

## 0.9 sha256:e2e0cf1484ec608f (2026-10-26)

A plugin can declare the configuration options an installer renders.

Added:
- `knobs` in the process and module manifest. Each entry carries a
  dotted `path`, an optional TOML-literal `default`, a `shape`, an
  optional `note`, and an optional `env` override name. The existing
  `Knob` type and constructors are shared with the process-plugin SDK.

The installer writes only options declared by the selected manifest and
permitted by its `config_sections`. Secret values stay in the setup/vault
flow; a credential-shaped knob is not a generic component answer.

What a plugin author has to do: nothing. Older manifests without `knobs`
deserialize with an empty list and have no generic installer form. To
offer options, declare them in the manifest and return the same manifest
from `--describe` and `initialize`.

## 0.8 sha256:cbc74970eb98dc04 (2026-10-21)

A plugin can ask the atproto plugin which account it acts as.

Added:
- `repo.whoami` — a service name the atproto plugin provides (gateway →
  plugin, `{}` → `{did, handle}`). `did` is the SESSION's DID, checked
  against the configured one when the adapter starts, so it is the one
  authoritative answer to "whose repo is this"; `handle` is for display.
  The `/atproto delete` command reads it before it trusts a record's
  ownership (crates/veles-atproto-cmd), so a delete can never be aimed at
  a repo the bot does not own.

Why a service and not a config read: the configured DID is what the
operator typed, the session DID is what the PDS signed in; the two can
disagree after a handle move or a mistyped config, and only the second
proves anything. A caller about to delete must read the proof, not the
intent.

What a plugin author has to do: nothing. A plugin that calls
`repo.delete_record` or `hosted.delete` should call `repo.whoami` first
and compare the record's repo to `did`; the service answers from the
plugin's own session, no network round trip.

## 0.7 sha256:0b69a9b571a1044c (2026-10-16)

A provider driver can stream, which it could not.

Added:
- `http_stream_open`, `http_stream_next`, `http_stream_close` — a
  server-sent-event transport a driver PULLS from, in all four script
  languages (`veles::http_stream_open` / `httpStreamOpen` /
  `http-stream-open`). `open` takes the same optional content-type and
  headers arguments `http_post` does, and answers
  `{"id":N,"status":200}` as soon as the response STATUS is known.
  `next` answers `{"event":"…"}` per event, `{"done":true}` at a clean
  end, or `{"error":"…"}` if the transport died. `close` frees the
  handle and is idempotent.

Why three ops and not one: `http_post` buffers a whole body and carries a
30 second TOTAL timeout, so a driver built on it can neither show
incremental output nor survive a long turn on a frontier model. And why a
pull loop rather than a callback: the socket tier's callback shape cannot
be shared by both plugin languages, because a Tcl callback is a proc name
and has no meaning across the C ABI (see `TCL_ONLY_COMMANDS`). A pull is
one op call in either, the same answer `service_next` gave for service
layers.

A driver does not have to use these — `http_post` still works, and a
non-streaming driver that emits its finished text once through
`provider_emit` is still honest about what it does.

What a plugin author has to do: nothing. A driver that wants to stream
reads the status from `open` (so 429 and 5xx still reach the engine as
what they are, and the route can fail over), then pulls events until
`done` or `error`. Both terminal answers free the handle, so returning
early on an error leaks nothing.

## 0.6 sha256:fafd5cc24fd45747 (2026-10-12)

A phone's events reach plugins (docs/phone.md "Reacting to the phone").

Added:
- the hook `device_event`, fired by the desktop API's
  `POST /api/device/event` for each event the phone's gateway service
  sends. Its arguments: `device` (the phone's name), `kind`
  (`notification` or `power`), `source` (a notification's app package;
  `connected` or `disconnected` for power), `app`, `title`, `text`, `at`
  (epoch milliseconds), and `session_id`, which is `device:<device>`.
  The reply is ignored.
- That session has a User principal and no tool registry, so a
  `veles::tool_call` from the handler is refused. A notification's text
  is other people's words: act on it with the plugin's own code.

What a plugin author has to do: nothing. A plugin that wants a phone's
notifications registers for `device_event`. While the phone's engine is
stopped, an event reaches it only when a trigger listens to that app.

## 0.5 sha256:c660c355a440929a (2026-10-11)

The bundled platform modules declare points of their own.

Added:
- `irc.addressed` (the IRC module) and `telegram.addressed` (the
  Telegram module): whether an IRC channel line or a Telegram group
  message is for the bot, and what the bot reads of it. Core's verdict
  (the mention gate, IRC's bare `tcl` convention) is handed in as
  `core_address`; answer `{address, text}`. Everything after the point
  still applies (authorization, the ACL, lockdown), and an IRC command in
  a channel still needs a real mention.
- the manifest key `points` (`PointDecl`: `name`, `summary`, `input`,
  `output`, `on_error` = `fall_through` or `fail`, `deadline_ms`): the
  points a module or process plugin declares. The published spec reads
  the in-tree modules' points from their manifests.
- a point declared once per instance (one per IRC network) counts its
  declarers' defaults as defaults, not as overrides.

What a plugin author has to do: nothing. A process plugin's `points` are
read, not yet declared with the plugin's own answer at the bottom.

## 0.4 sha256:b2bef3f29187a2db (2026-10-11)

Three of core's subsystems become override points:
what the R7 layers give a Rust module, now
for every tier. Each answer sits above any module layer.

Added to `override_points`:
- `prompt.build`: the system prompt a session starts with. Input
  `{session_id, principal, disabled_skills, prompt}` (`prompt` is what
  core and the module layers built); answer `{prompt}`.
- `tool.dispatch`: every tool call. Input `{session_id, name, args,
  call_id}`; answer `{result}`. Core's default (what `next` reaches) runs
  the call through the session's gated dispatch; a wrapper passes the
  input on whole, its name and args changed or not.
- `inbound.route`: every inbound message before the ACL. Input the
  message; answer `{action: "route", message}` or `{action: "drop"}`. A
  `message` whose `platform`, `chat_id`, `sender`, `sender_id` or `route`
  differs from what came in is refused and the original is routed.

The turn runner stays a Rust module's layer only.

What a plugin author has to do: nothing.

## 0.3 sha256:c22a9aa732727a45 (2026-10-11)

The first core override point, `failover.decide`:
what happens after a call to a model route failed.

Added:
- `failover.decide` in `override_points`, with its input (`session_id`,
  `interactive`, `attempt`, `hops`, `route`, `error` with `kind` and
  `status`, `core_would_fall_back`, `remaining_routes`, `config`) and its
  answers (`advance`, `retry`, `wait` with `seconds`, `goto` with
  `provider` and `model`, `stop`, `ask`, `policy`). Core's own answer is
  `policy`: the configured `[[failover]]` rules and `/failover`, exactly
  as before. An override owns the hops it decides (it fails over with no
  rule at all), is asked about every failure, and one chain makes at
  most 32 calls whatever it answers. The non-streaming chain asks the
  same point.
- `examples/plugins/failover-backoff/`: a TypeScript override (wait and
  retry on a rate limit, then move on; advance on a server error; the
  rest to `next`).

What a plugin author has to do: nothing. A plugin that registered a
service named `failover.decide` before (none is known) now answers the
decision.

## 0.2 sha256:67a519b222282420 (2026-10-11)

Override points and `next`.

Added:
- the op `service_next` (Tcl `veles::service_next token params_json`,
  JS `veles.serviceNext`, Racket and Common Lisp `service-next`): what
  the layer below a provider answers. Every service call now carries a
  `next` token: in a script's payload (`::veles::service_request`'s
  `next`; JS's second handler argument has `next(params)`; Racket and
  Lisp read it implicitly inside the handler), in a `.so` service's
  input, and in a process plugin's envelope for an override point;
- the process protocol request `service.next` (`{token, params}`), and an
  override point's request envelope `{input, next, caller, session_id}`
  (plain services keep their bare params);
- C ABI 4: `struct_size` right after `abi_version` (the table only grows
  at its end from here; check it before using a newer field),
  `register_json` (kind `JSON_KIND_SERVICE` = `"service"`: a `.so` can
  PROVIDE a service, and so override a point), and `VelesJsonFn`;
- override points themselves: `services::declare_point` in core, the
  fall-through on a failed override, `/plugins overrides`,
  `veles plugins overrides`, `GET /api/plugins/overrides`. No core point
  is declared yet; `failover.decide` comes with 0.3.

Removed: the process protocol names `irc.send`, `irc.op`, `irc.typing`,
`irc_tap.publish`, `irc.history` and `session.principal`. They were
declared for the abandoned IRC process plugin and nothing ever answered
them.

What a plugin author has to do: a `.so` must be rebuilt against this
`veles-plugin-abi` (`struct_size` moved every later field of the host
table). Scripts and process plugins: nothing; a service handler that
ignores `next` behaves as before.

## 0.1 sha256:dbabea248cc04463 (2026-10-11)

The first published spec: the API exactly as it stood on 2026-10-11,
nothing added or removed. It covers the 22 bridge operations and their
bindings in Tcl, JavaScript, Racket and Common Lisp, the script
registrars, the fired and reserved hook names, the `plugin.toml` keys and
kinds, the process and module manifest, process protocol v1's method and
shared service names, and C ABI 4's header (symbols, constants, type
aliases and `#[repr(C)]` structs, in field order).

New in this version: the `api` key in `plugin.toml`, an optional
statement of the version a plugin was written against.

What a plugin author has to do: nothing.
