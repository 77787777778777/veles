# A pool of nodes: tickets, the headless signer, re-homed tools, bot challenges

A veles pool is two or more gateways that know each other: a laptop and
a phone, say. They share memory and sessions, a session can move or be
taken over, and a tool call can run on the node that should run it.

What a node may ask another to do is limited on purpose. The point is
not secrecy between your own machines but the blast radius of one of
them being compromised: a node that has been taken over must not be able
to make the others do anything it likes.

## What a peer may do without asking

A call from another node runs here at the **lower** of the caller's
level and this node's `User` role (ACL), with `User`'s capabilities and
sandbox routing. On top of that, a peer may use the browser tools and
read files on this host (outside veles' own state and the secret paths
the read jail fences). If you later change what `User` may do, this
changes with it.

Everything else — a host shell, owner-only tools, anything above `User` —
needs a **ticket**.

## Tickets

A ticket authorizes exactly one call: this tool, with these arguments,
from that node to this one, in this session, as this role, for ten
minutes, once. It is an RSA-4096 signature (RSASSA-PSS, SHA-512) made on
a **device**, never by a gateway: gateways hold only public keys and
cannot sign anything. No elliptic curve is involved (PLAN-pq.md D2): a
forged signature needs the break at the moment of forging, so nothing
signed today is at risk from a later one, and the key carries its
algorithm as a tag so a later scheme can replace RSA.

Any trusted key signs, including one on the machine of the node that
asks. A compromised gateway already runs whatever it likes on its own
machine; what a ticket stops is it reaching the others at once. It holds
no key, so every raised call waits for you to read the call and sign it.
And with two devices, the survivor's own key is the one left to approve
a takeover when the other device is gone.

Make a key on each device that should be able to sign:

```sh
veles ticket keygen phone        # asks for a passphrase twice
```

Making the key takes a few seconds (longer on a phone). It prints the public key and the lines to add on every node that should
accept its tickets:

```toml
[cluster.ticket_signers.phone]
key = "rsa4096:…"
```

Keys and tickets made by a release before this one (`ed25519:…`,
`veles-ticket:1.…`) are refused, each with what to do: run
`veles ticket keygen` again on the signing device and put the new key in
every node's `[cluster.ticket_signers]` (PLAN-pq.md D3). Until then no
raised cross-node call can be ticketed.

`[cluster]` is local to each node: config sync never carries it, so a
peer cannot add a signer to your trust list.

When a call needs a ticket, whoever is attached to the session is asked:

- **desktop**: a dialog that shows the call and signs it with a key on
  that machine (the passphrase goes to a `veles ticket sign` child on
  stdin, never on its command line), or takes a pasted ticket;
- **TUI / REPL**: paste the ticket;
- **IRC / Telegram**: the gateway posts the request; sign it on any
  key-holding device (`veles ticket sign '<request>'`) and send the
  `veles-ticket:2.…` line back as a plain message — the emergency path —
  or let the headless signer ask you (below). On IRC the paste needs no
  mention, also in a channel that otherwise requires one; a ticket that
  no call is waiting for is answered with a notice and starts nothing.
  A ticket is about 830 characters: one Telegram message, and two or
  three IRC lines. Paste it whole and let your client cut it: the lines
  are put back together, none of them is read as a prompt, and the call
  is answered once the ticket is whole. What has arrived is kept for two
  minutes after its last line; a line that comes later than that is an
  ordinary message again (in a private chat, a prompt), so paste the
  whole ticket again. Paste it again too when the answer is that the
  ticket is incomplete: something else you typed landed in the middle
  of it.

  A request too long for one IRC line arrives in several: join them
  before signing.

An identity that holds a role BY TICKET (`ticket_role` in `[acl]`, see
[acl.md](acl.md#a-role-held-by-ticket)) uses the same tickets for calls
on its own node: the origin and the target are both this node.

## The headless signer (IRC and Telegram)

A chat client cannot unlock a key, so `veles signer` does it for them.
It is its own process with its own key, its own Telegram bot and/or IRC
nick — never the gateway's — and it signs only when **you** say yes on
that bot or nick.

Run it on the device whose key it holds; any node may ask it, the one
beside it included. Its directory is the key directory `veles ticket
keygen` wrote (`~/.config/veles-signer`):

`signer.toml`

```toml
key  = "laptop"                  # laptop.key in this directory
listen = "10.0.0.1:9911"         # where the gateways reach it

[telegram]
owner_id = 123456789             # your Telegram user id: only your press counts
chat_id = -1001234567890         # optional: show requests in this group (your ops chat) instead of the DM

[irc]
server = "irc.libera.chat"
nick = "wrath-signer"
owner_nick = "wrath"
owner_account = "wrath"          # your services account: only a logged-in reply counts
```

`signer.env` (chmod 600)

```sh
SIGNER_GATEWAY_TOKENS=phone:<a long random token>
SIGNER_TELEGRAM_TOKEN=<its OWN bot's token>
# SIGNER_IRC_PASSWORD=<SASL password for its nick>
```

```sh
veles signer run                 # asks for the key's passphrase
# or, as a service: SIGNER_PASSPHRASE_FILE=/run/credentials/…/pass veles signer run
```

Open a chat with its bot once (`/start`) so it may write to you.

On each gateway that should ask it (here, the phone):

```toml
[cluster]
signers = ["http://10.0.0.1:9911"]
```

and `VELES_SIGNER_TOKEN=<the same token>` in that gateway's `.env`.

When a call needs a ticket, the gateway asks the signer at the same time
as the session's own surfaces. The signer shows you the call in full and
waits for **Sign** / **Decline** (Telegram) or `yes CODE` / `no CODE`
(IRC). The first answer anywhere decides; a decline on the signer is a
decline.

The strong form runs the signer as its own Unix user, so the gateway
cannot read its key file or its tokens at all: the VPS runs it that way,
in its own container (deploy/README.md).

## Re-homed tools

A tool can run on another node — web fetches from the laptop's
residential IP, the browser where there is a display:

```toml
[tools.home]
"web_*"     = ["laptop", "vps"]   # the laptop's IP, else the vps
"browser_*" = "laptop"            # one node: never falls back
```

or for one session: `/tools home web_* laptop` (`/tools home web_* -`
clears it; a session rule names one node). The call passes every gate
on the calling node first, then runs on the other under the rules above.

A list is an order. A node is passed over only when it is
**unreachable** — its heartbeat stale, or the connection never opened —
because then nothing can have run there. A node that answered and
refused is the answer: a call never shops for a node that allows it.
This node in the list means "here, at that position". The result says
where it ran and which nodes were passed over and why. With one node
and that node down, the call fails and says so; it never quietly runs
here instead.

Tools that act on the session itself (todo, memory, skills, delegation)
never leave. The peers must be in each other's `[cluster] task_peers`.
`[tools.home]` replicates with the rest of `[tools]`, so name nodes the
same way everywhere (an id prefix works when a node's name is its
hostname).

### Automatic homes

Each node advertises what it has — its OS and which of a fixed list of
programs it finds on PATH at start (bash, git, rg, jq, curl, ssh,
sqlite3, tclsh, podman, systemd-nspawn, firecracker, jail,
agent-browser, edge-tts, xclip/xsel/wl-paste, python3, node, proot) —
in its registry row, which gossip carries like the rest. `veles nodes`
prints them; `veles nodes whoami` prints this node's. Override the probe
where it is wrong:

```toml
[node.caps]
tools = ["bash", "rg", "podman"]   # replaces the probe's list
os = "android"
```

With no `[tools.home]` rule for a tool, a call whose program this node
lacks goes to a live `[cluster] task_peers` node that advertises one,
least loaded first, and the result says `[<tool> ran on node <id>]`.
A node whose last live auth probe failed (see "How `any` and `gpu`
choose" below; the failure stands for a minute) is tried after the
others, not first. With no other candidate it is still tried, and the
error names it. A re-homed call that never reached the node (no
connection, or turned away with 401, 403 or 429) counts as such a
failure and passes the call to the next home; one that was answered
counts as a pass:

| tool | needs one of |
|---|---|
| `search_files` | rg |
| `browser_*` | agent-browser |
| `text_to_speech` | edge-tts (not with `[agent] tts_provider` set) |
| `clipboard_*` | xclip, xsel, wl-paste |
| `execute_code` | tclsh |
| `terminal` | bash, sh |

A rule wins: `"search_files" = "local"` (or a session's `/tools home
search_files local`) keeps it here whatever this node lacks. `[tools]
auto_home = false` turns automatic homes off. A node that advertises
nothing (an older build) is never chosen, and a node that cannot say
what it has itself runs everything here. `delegate_task` takes `needs =
["podman"]` the same way: `gpu`/`any` choose among nodes that have them
all, a named node without one is an error naming it, and `needs` alone
means `any`.

### How `any` and `gpu` choose

Every heartbeat carries the node's 1-minute load per core (0-100), its
core count, its disk IO pressure, and its delegate work: the children
whose process runs there, the ones placed there and not started yet, and
which node asked for each. Windows keeps no load average: a Windows node
sends its CPU busy share since its previous heartbeat instead (0-100
across every core, from `GetSystemTimes`), so it is ranked by its CPU
like any other node. Before 0.2.2 it sent nothing and ranked after every
node that reports a load. IO pressure is the kernel's pressure-stall
figure (`/proc/pressure/io`, `some` and `full`, 10-second average). It
is read on Linux and, where the app may read it, on Android. Windows,
macOS and the BSDs report it as unknown, and so does a Linux kernel
without PSI. A 0.1.6 node sends none of these and is read as unknown,
never as 0.

`any` ranks the live nodes this node can reach by:

- its load per core, plus one core's worth (100 / cores points) for each
  child counted there. The count is what the node reports, plus the
  children this node placed there that the node has not reported yet,
  so a child is never counted twice. That is why a batch, or a run of
  background children, spreads out instead of landing on the node whose
  last heartbeat looked idlest. A node that reports no cores is counted
  as 4, so one child is 25 points.
- plus its IO pressure (`some`), point for point.

`delegate_task workload` shifts the weights. `cpu` (compile, encode,
test) halves the IO term. `io` (copy, scan, dump, download) doubles it,
and a node at or over 20% IO pressure is chosen only when no other
candidate is left. A node whose IO is unknown ranks after one with a
measured low figure. A node of unknown load ranks after every node with
a known load. Equal candidates break by sessions served and then by id,
so the same registry always gives the same order. `gpu` ranks its GPU
nodes the same way. A named backend is never moved. A named node with
high IO pressure still takes `io` work, and the result says its disk is
busy.

Reachable means this node, or a node with an `[a2a_agents]` entry that
passed a live auth probe: an authenticated `tasks/get` for a task that
does not exist. Every veles peer answers it once the token and the
trusted-peer list let the caller in. A pass stands for 5 minutes and a
failure for 1. A refused token (401), a caller missing from the trusted
list (403), a rate limit (429) and no answer within 4 seconds are all
failures. Real traffic counts too: a successful gossip exchange is a
pass, and a gossip exchange, a delegate child or a re-homed tool call
that never reached the node (no connection, or turned away with 401,
403 or 429, or a task the peer rejected because its `[cluster]
task_peers` does not name this node) is a failure. The probe is not
"use" for an idle phone, so it never keeps one awake. `delegate_task`
with `any` or `gpu`, and the `nodes` tool, re-probe expired routes
before they choose, all at once, so a call can wait up to 4 seconds for
a peer that has gone quiet.

So a phone that stopped after five idle minutes, or a peer whose token
was rotated, is skipped once a probe, a gossip exchange or a call has
found it so. When `any` or `gpu` sends a child to such a node before
that (its last pass is still standing), the child goes to the next
candidate, this node included: nothing ran on the first node, since the
connection never opened or the peer turned the call away before
starting anything. The result's `skipped` names each node passed over
with its error, and `backend` names where the child ran. A child that
reached a node and then failed is not sent anywhere else (it may have
run there), and a named backend is never moved: its failure is the
answer.

The counts live in this node's `state.db` (`placement_work`), which
every process on the node shares, so a TUI's delegates and the
gateway's see each other. Each row ends with its process: a claim with
the process that placed it, a running child with the child's own pid.
A claim also ends when it is older than any claim can be held (the
child's 15-minute cap, the transport's 2 minutes on top, and a minute
more), so a release that failed while the disk was busy is not counted
until the gateway's next restart.

A re-homed tool call (an automatic home or a `[tools.home]` rule) is
counted the same way: the calling node holds a claim on the node while
the call is pending, so a burst of calls spreads over the homes, and
the node that runs it counts it under the caller while it runs, so a
long command run for a peer shows in its report. A tool run does not
publish early (most end within a second); a long one shows at the next
heartbeat. Its count is bound to the gateway that serves it, so, like a
claim, it ends when it is older than any call is waited for.

A child placed here takes over its own claim when its process starts,
so it is counted once. A gateway restart therefore keeps counting
children that are still running, and the boot reconciliation drops the
claims and children whose process is gone (or whose PID now belongs to
another process). It logs what it kept and dropped. The same pruning
runs on every heartbeat and before every `any`/`gpu` choice. A peer's
figures are taken as reported but cannot rank it first: a count below
0 is read as 0, a percentage is held to 0-100, 0 cores is unknown, a
figure no machine has is held to 4,096 cores or 100,000 children (a
child count near the integer limit overflowed the score, and a billion
cores made a child weigh nothing), and its count of this node's
children is held to the children it runs, so a report cannot hide the
ones this node placed there. A node counts a
peer's child under the node gossip bound that peer to, not under the
origin the request names, so one peer cannot speak for another. A
gossiped heartbeat more than a minute ahead of this node's clock is
held to now, so a node whose clock runs fast neither stays fresh after
it stops nor has its later heartbeats refused as older than the stored
one (which froze its load and work figures).

A node's report travels in its registry row, which the gateway writes
and gossips every `[cluster] gossip_interval_secs` (30 by default). A
change to the node's own work does not wait for that: when a child
starts or ends there, or a placement on the node itself is made or
released, the gateway writes the row and gossips it to its
`gossip_peers` about a second later. Changes in that second go out
together, and two such publishes are at least 5 seconds apart (15 while
the node's own IO pressure is at or over 20%: every publish is a gossip
exchange, a write on both sides, and a stalling disk should not pay it
every 5 seconds). So when
two nodes place `any` work at nearly the same time, the second one
usually sees the first one's child already counted on its target. It
does not when both choose within the same second or two, and a node
that hears of a peer only through a third node waits for that node's
next regular tick. Only the gateway publishes early. Children started
by a TUI on the same node are published at the gateway's next tick,
from the shared table.

The `nodes` tool shows, for every node, the figures above (`cores`,
`load_per_core_percent`, `io_pressure_percent`, `children_running`,
`children_queued`, `placed_from_here_unreported`, the projected load per
core), how its route probe went, and the order `any` would pick for
mixed, cpu and io work. A node it cannot reach is never called
eligible. `veles nodes list` prints `cores=… io=…% children=…` on each
line, with `?` for unknown.

Splitting one job into parts is the model's decision. The `delegate_task`
and `nodes` descriptions, and the system prompt, tell it when to split:
independent parts that each take minutes, sent as one `tasks` batch with
`backend='any'` and a `workload`. They also tell it to keep short,
sequential or same-file work where it is. veles does not split a task by
itself.

What a part can reach depends on where it lands. A part placed on
another node (by `any`, `gpu` or a node name) carries only its goal and
context: it runs in that node's sandbox at the User level, even when the
caller is the owner, and it sees none of the placing node's files, nor
the other node's host files. Its sandbox workspace (`/work`)
persists per caller on that node. So the parts worth sending are
self-contained: fetches and lookups, work on a URL or a git remote the
part can clone, and computation from what its goal and context carry.
Work on the placing node's files (building or testing a checkout there,
scanning its trees, encoding its files) stays there as local children
(no `backend`), or goes to a named node whose sandbox already holds the
same checkout. The guidance says so. Nothing ships files between nodes
for a delegate child yet (`docs/issues/open-items/pool-platform.md`).

A `tasks` batch holds at most 3 parts and returns when all of them have
finished. For more parts, the guidance says to start each as its own
`background: true` child with `backend='any'`: each is placed and counted
as it starts, so they spread like a batch, and each reports back on its
own as `[BACKGROUND CHILD COMPLETE]`.

### The route a child runs on

A delegate child takes the default text route (`/defaults model`), never
the parent's session route: a delegate is not a continuation of the
parent's conversation, and a rate-limited parent route would take a
parallel batch down with it. `[agent] delegate_provider`,
`delegate_model` and `delegate_reasoning` set that default for every
child whose call names no route of its own; a call's explicit
`model`/`provider`/`reasoning` wins over them, and an `agent` preset's
own frontmatter wins over everything.

`[agent] delegate_allowed` is a list of `"provider/model"` pairs. When
it is non-empty, `delegate_task` refuses — before anything spawns, in
every mode (single, batch, background, placed) — a child whose resolved
pair is not listed, with an error naming the pair it got and every
allowed pair. The pair is resolved, not read off the call: naming
nothing falls through to the configured default and that pair is
judged, so the list cannot be bypassed by omission. An empty list is
no restriction.

For example, to run ordinary delegate children on one route and heavy
ones on another, an operator might set `delegate_provider` and
`delegate_model` to a default pair with `delegate_reasoning = "max"`,
and list the pairs it permits in `delegate_allowed` (for instance
`["my-provider/my-light-model", "my-provider/my-heavy-model"]`). The
tool's `model`/`provider`/`reasoning` arguments, or an agent preset,
override the default per call.

### A raised delegation

A part that needs the other node's host (its files, its services, a host
shell) asks for it: `delegate_task` with a node name as `backend` and
`raise: true`. The placing node writes a ticket request for exactly that
delegation: the tool `delegate_task`, the goal and the context, itself as
the origin, the named node as the target, and the caller's own level as
the grant. It puts the request to whoever is attached to the session and
to the headless signers, as for any ticket, and you read the goal and the
context in full before you sign. With the ticket the child runs on that
node at the granted level, outside its sandbox; an owner ticket is the
owner's surface there for the length of that child. Without one nothing
is placed, and the tool's answer says whether anybody could have been
asked.

- `raise` needs a named node. `any` and `gpu` pick the node when the part
  is placed, and a ticket names one node.
- It asks for the caller's own level and never more. A session whose
  caller is at the user level has nothing to be raised to.
- It is for one delegation, not for a `tasks` batch: each raised part is
  one ticket you read.
- The target checks the ticket against its own `[cluster.ticket_signers]`.
  Nothing the placing node says raises the child.
- A part placed without it that is refused something there is told to say
  so in its result, so the agent that placed it can ask again with
  `raise`.

## A node without a sandbox

A phone has no container runtime, so a call that belongs in a sandbox
cannot run there: `execute_code{sandbox}`, or an IRC, Telegram or peer
caller's terminal and file tools. Name a node that has one:

```toml
[cluster]
sandbox_home = "<laptop id>"
```

Those calls (terminal, read_file, write_file, patch, search_files and
execute_code, when their zone is a sandbox) go there as peer calls, and
land in a box of their own on that node, never on its host. An explicit
`[tools.home]` rule still wins. A background shell is refused by name:
shells live in one process, and the home keeps none for another node.

Without `sandbox_home`, a node that advertises no runtime (podman,
systemd-nspawn, firecracker, jail) sends those calls to the least loaded
task peer that does (the automatic homes above; `[tools] auto_home =
false` or a `[tools.home]` rule for the tool keeps them here). With no
such peer the call fails, naming the missing runtime and this setting.

## Memory replicates on its own

```toml
[cluster]
memsync_auto = true
memsync_peers = ["laptop", "vps"]
```

Each node pushes its memory revisions to every `memsync_peers` entry, on
the store sync's cadence, past a cursor per peer that moves only once
the peer has stored them; a peer that was down gets the backlog. The
receiver applies them at once: new paths and fast-forwards land. A path
both sides changed is a **conflict**: the local content stays, the offer
stays in the inbox (`veles memory inbox`), and `veles memory apply
--inbox` is where you pick. Revisions travel on, so memory reaches a
node whose only link is through another. Without the setting, sync is
by hand: `veles memory push <peer>`, then `veles memory apply --inbox`
there.

## What a node tells the others is on its disk first

Since 0.2.6 a node answers a write to its session store before the write
is synced to the disk, and syncs it in the background (`docs/install.md`,
"When a write to `state.db` reaches the disk"). Between nodes that would
be dangerous without one rule. A peer that has applied row 900 of this
node's store log must never see this node come back from a power cut at
row 880 and hand out 881 again: the peer's copy would then hold rows this
node never wrote, under numbers it will write differently.

So nothing leaves the node before it is on the disk. Before a request
goes to another node (gossip, the store and memory pushes, config sync, a
placed child, a lease), and before another node's request is answered,
the node waits until everything written to its store so far is synced.
The wait holds no lock, so it delays that one message and nothing else,
and when nothing was written since the last sync it is no wait at all. A
request that cannot be synced within two minutes is not sent.

If a sync fails, the node stops talking: requests are not sent, peers are
answered with an error instead of a result, and this stays so until the
node is restarted. After a failed sync the operating system may have
dropped what it could not write, and a later sync that succeeds says
nothing about that.

The rule holds on a node that keeps the sync on every write
(`VELES_STORE_SYNC=full`) too.

## The owner's questions follow you to Telegram

`[notify] ask_relay` sends an approval, a clarify or a failover question
nobody answered to your Telegram home chat. In a pool the Telegram
adapter runs on whichever node holds its lease. A question born
elsewhere, say on the laptop's desktop, asks the arbiter who that is
and goes there over A2A. That node posts it in its own home chat (never
a chat the asker names), and only for a peer in its `task_peers`. The
first answer anywhere decides, and the other legs close. Secrets are
never relayed.

The home chat is the ops chat (2026-10-21). Point
`[platforms.telegram.home_channel] chat_id` at a private group with the
bot and your DM stays a working session: relayed questions go to the
group, so does cron output with `deliver = "home"` (the default for a
job made in a chat whose platform has a home chat; `deliver = "origin"`
keeps it in the chat), and so do the signer's tickets once
`[telegram] chat_id` in signer.toml names the same group. A plain reply
in the home chat answers the question waiting there, no reply-to and no
@mention needed, and starts no turn; with no question waiting a plain
message starts nothing either, since the home chat keeps the same
@mention gate as any group (the ops chat and the chat sessions split
cleanly, 2026-10-21). The adapter names the home chat at boot, beside
the door.

The questions a node holds for you about sync (a config change to a
security section, a memory conflict, a vault join) go the same way, and
they wait for you even when the node that asked has stopped. A phone
stops five minutes after its last use, usually long before you answer.
The node that posted the question keeps it open and keeps your answer;
the next time the phone runs, it asks again in the same round, takes
the answer, and acts on it. You are asked once per round, however often
the phone restarts in between. A button on a question that is no longer
open says "no longer waiting".

## A three-node pool: the VPS as the hub

The laptop, the phone, and an always-on VPS that holds the arbiter,
Telegram, IRC and cron (deploy/README.md builds it). Each node lists
the other two; one token per direction (`[a2a_agents.X].auth.token` is
what this node sends X, `A2A_PEER_TOKENS` what each peer sends here).
The phone's half:

```toml
[a2a_agents.laptop]
url = "http://10.0.30.2:9900"
auth = { type = "bearer", token = "<phone→laptop>" }

[a2a_agents.vps]
url = "http://10.0.30.1:9900"
auth = { type = "bearer", token = "<phone→vps>" }

[cluster]
arbiter = "<vps id>"
gossip_peers = ["laptop", "vps"]
memsync_peers = ["laptop", "vps"]
task_peers = ["laptop", "vps"]
storesync_peers = ["laptop", "vps"]
storesync_auto = true
memsync_auto = true
failover = true
signers = ["http://10.0.30.1:9911"]   # the headless signer beside the VPS
sandbox_home = "<laptop id>"           # the phone only

[cluster.ticket_signers.vps-signer]
key = "rsa4096:…"
[cluster.ticket_signers.laptop]
key = "rsa4096:…"

[tools.home]
"web_*" = ["<laptop id>", "<vps id>"]
"browser_*" = "<laptop id>"
```

and in its `.env`: `A2A_PEER_TOKENS=laptop:<laptop→phone>,vps:<vps→phone>`,
`VELES_SIGNER_TOKEN=<its token at the signer>`; and in its own
config.toml, `[platforms.a2a.extra] host = "10.0.30.3"` (node-local: configsync
never ships it; `A2A_HOST` in the environment or `.env` still overrides it).
A node that must not run IRC sets `IRC_ENABLED=false` (the `.env` wins
over the shared config's `enabled = true`), and only the VPS's `.env`
holds `TELEGRAM_BOT_TOKEN`.

**Moving the arbiter** to a fresh node is one window: stop the others,
start the new arbiter, start the others with its id as `arbiter`. Wait
until every `veles nodes list` names all three, then restart the laptop
and the phone once more. They booted while the new arbiter's registry
was empty, so their fences refused; the restart arms them, and each
then holds its node lease there. `nix run .#pool-three-rehearsal` is
this whole pool on one machine.

**Accepted limits.** When the VPS is down, IRC, Telegram, cron and
dreaming stop, and no node can take a session over: the arbiter and
those duties share one process. Turns on the laptop and the phone go
on. Skills and plugins stay per node. The phone's sandboxed calls fail
while the laptop is down: `sandbox_home` names one node.

**Config sync is automatic** (`[cluster] configsync_auto`, on by
default, with `memsync_peers` as the peer list). A node notices an edit
to its own `config.toml` on the next sync tick and pushes the changed
keys to its peers, which apply them as they arrive. A key that describes
the machine stays on it even inside a shared section: the IRC
`media_public_dir`; `web.backends`, `searxng_url`, `searxng_wake_cmd`
and the `others*` egress keys; and the fence itself — `sandbox.backend`,
`image`, `kernel_path`, `extra_args` and `mounts` (a Windows node's
`native` must not become the hub's) — while the sandbox *policy*
(memory, network, capabilities, zones) is shared
(`configsync::NODE_KEYS`). Two kinds of change wait instead:

- a change to `acl`, `approvals`, `sandbox`, `hooks`, `plugins` or
  `mcp_servers` — who may do what, what runs without asking, and what
  code is loaded;
- an offer whose keys two nodes wrote within two minutes of each other
  (a conflict; the later write is put in the file, the decision is yours).

The desktop's status line counts what waits. `/configsync` lists it,
`/configsync apply` lands it and `/configsync drop` sets it aside — the
answer for a change that is right on its own node and wrong here (a
peer's `[sandbox]` for its own runtime). A default route that should
differ per node belongs in `[node.overrides]`, which never travels.
Before a first sync between two nodes, `veles configsync apply
--dry-run <offer>` shows what would change. An offer that could not be
applied when it came (an older binary parked it) gets another try on
the next sync tick after the gateway starts, or when the next one
arrives.

**The vault travels the same way.** A `veles secret set` (or any vault
write, admit or revoke) goes to every `memsync_peers` peer that lacks
it, on the next sync tick, as the whole vault file: it is small, and
what a peer already has is skipped (the receiver records the rows each
sender holds, so nothing is sent back). A peer that already has the
vault merges it on arrival; a row still counts only when a member
signed it. Two steps stay yours, because each needs a fingerprint read
off the other machine: admitting a node (`veles vault admit <node>
--fingerprint …`) and a node's first sync (`veles vault apply --inbox
--trust <root fingerprint>`). Until then its inbox keeps only the
newest offer from each peer. `veles vault push <peer>` still works by
hand.

**The phone yields.** Its gateway runs `--exit-when-idle 300` (the
APK's GatewayService): five minutes after anyone last used it — a
desktop request, an inbound message, a turn in flight — the engine
stops, the service with it, and opening the app starts it again. A
reboot or an update starts nothing (no boot receiver). The desktop,
backgrounded, stops its polls, the banner's animation and every
session's event stream, so an idle phone holds no socket and wakes no
radio. Peers see it as away: their gossip says so once, and their
pushes to it back off. When it answers gossip again they clear that
backoff, so what it is owed goes on their next sync tick while it is
up, not after a wait that outlasts its five minutes. A gateway that
stops when idle never asks for the cron lease, nor stands by for a
Telegram or IRC lease; a node that stays up holds those (the laptop
stays the VPS's standby). It fires its own cron jobs regardless — cron
state is per node, and nothing else would — and its service's alarm
starts it for the next one (docs/phone.md "The next cron job"). Backgrounded, the desktop's own runtime
(AndroWish's SDL and Tk) looks for events 4 times a second instead of
polling hundreds of times. Its battery draw
before this matched the charger's supply (2026-10-04).

**Sync offers are compressed** (`enc:z` in the fence: base64 over a
DEFLATE stream; a 500-row chunk is ~4.7× smaller). A node from before
it cannot read one and refuses it ("payload is not base64"); the
sender then sends that peer the plain layout until it restarts, so a
pool upgraded one node at a time keeps syncing.

**Forgetting a node is fleet-wide** (0.2.0). `veles nodes forget`,
`/fleet forget` and the Instances tab remove the row and keep a
tombstone (node id, time forgotten) that rides every gossip exchange,
in both directions. A 0.2.0 peer drops the row, keeps the tombstone and
refuses every copy of the row whose heartbeat is not newer than the
forget, so a retired machine does not come back through a third node.
A machine that does come back and heartbeats is registered again. A
peer older than 0.2.0 ignores the tombstone and keeps its row, and the
0.2.0 nodes do not take it back from that peer. The tombstone list is an
added field of the gossip message, so the two versions still exchange
gossip. Tombstones are kept for 90 days.

**Peers answer fleet requests from their cluster peers only.** The
command center's log tail, metrics and config fingerprint (the `veles/fleet`
JSON-RPC method, docs/command-center.md "Observing nodes") are answered
only for a peer named in `[cluster] memsync_peers`, the same list that
gates gossip and the sync inboxes.

## Joining by invite (a QR code)

A new machine — a phone, most often — joins the whole pool from one
invite, instead of hand-written tokens on every side.

1. **On the arbiter**, `veles pool invite <name>` (the name the pool will
   call the newcomer: a-z, 0-9, -). It refuses on any other node. It
   needs `[node] endpoint` set: the newcomer dials the arbiter there.
   - With `[pool.wireguard]` set, the hub also mints the newcomer's
     tunnel. It generates a key pair, a pre-shared key for that one
     pair and the next free address in the subnet, queues the hub's side
     for the root helper, and prints the WireGuard app's code first.
   - Without it, `--url http://<its address>:9900` says how the pool
     will reach the newcomer.
   - The veles code follows. `--png <dir>` also writes both codes as
     pictures; `--text` prints only the invite's text, for pasting.
2. **On the newcomer**: on a phone, use the Phone page's *Join a pool*
   and the camera (docs/phone.md). Anywhere else, run `veles pool join
   '<text>'` (or a file holding it, or a photo of the code). Joining shows
   what it will write and asks first.
3. The newcomer's first call **redeems** the invite at the arbiter with
   its new bearer token. Until then that token opens nothing but this
   one call. The arbiter writes its own side of the link, then
   **introduces** the newcomer to every member in its peer lists: a
   fresh token pair per member, sent over the link it already has. A
   member takes an introduction only from its `[cluster] arbiter`, over
   the link it dials the arbiter at. The arbiter answers with the
   members, and the newcomer writes its side of every link. It also
   writes `[cluster] arbiter`, the signers, `[node] endpoint`,
   `[platforms.a2a] enabled` and `[platforms.a2a.extra] host` (its bind
   address, from the invite URL; node-local), and seeds its registry with
   the arbiter and the members, so its first boot finds them.
4. Restart the newcomer, so its A2A server starts.

An invite holds credentials. It is good for 10 minutes (`--ttl`), once.
Show it only on your own screen. `veles pool invites` lists them, and
`--revoke <name>` drops an open one and queues its tunnel's removal.

A join introduces the newcomer only to the members that answer at that
moment; an ephemeral node that is off then (a phone asleep, a
workstation powered down) never gets the link, and the two see each
other only through the hub. **`veles pool introduce <a> <b>`, on the
arbiter**, closes that gap later: it mints one fresh token pair and
sends each member its side over the arbiter's own link, exactly as a
join does. Both must answer. The same command **rotates** a pair's
tokens: a member that already has the peer, at the same url, takes the
new tokens in place of the old (a peer at another url is refused — an
introduction never re-points a link). A gateway accepts the new tokens
at once (`.env` is read per call); restart one whose peer lists gained
a name, so it gossips with its new peer.

What joining does **not** widen: what a peer may do. A newcomer is a
User on every node (see "What a peer may do without asking") until you
name it higher or a ticket says more. Vault admission stays your own
step: `veles vault admit`, with a fingerprint read off the other machine.
`pool` is one of the sections the agent's `config` tool may read but
never write.

**The hub's WireGuard** (`[pool.wireguard]` on the arbiter):

```toml
[pool.wireguard]
subnet = "10.0.30.0/24"
address = "10.0.30.1"              # the hub's own address in it
endpoint = "vps.example.org:51820"    # where peers dial the hub
public_key = "<wg show wg0 public-key>"
# interface = "wg0", keepalive = 25 (the defaults)
```

The gateway cannot touch `wg0`: it runs rootless. It queues each new peer
in `<data dir>/pool/wg-pending/`. On the VPS, `setup.sh --with-wg-peers`
installs `veles-wg-peers`, a root path unit that applies the queue.
It accepts only a valid key and a /32 inside the subnet that no peer
already holds, so a gateway cannot take over another node's address. It
reads no symlinks and rewrites the interface's config from what it
parsed. `scripts/test-wg-peers.sh` pins those refusals.

WireGuard's key exchange is Curve25519, and the protocol offers no
other. What it does offer is a **pre-shared key**: 32 random bytes that
both ends hold and that go into every handshake, so the tunnel's keys do
not rest on the curve alone. Every tunnel the hub mints has one of its
own (`PresharedKey` in the WireGuard app's code and in the hub's peer).
The helper refuses a queued peer without one, hands the key to `wg` on
standard input, and deletes the queued file once applied: on the hub
the key is kept only in the interface's config, which is root's. The
`pool-member` installer refuses a client config without one too. A
tunnel made before veles 0.3.1, or by hand, has a pre-shared key only if
you gave it one: `wg show <interface> preshared-keys` lists `(none)` for
a peer without.

## A node whose home was lost

A member keeps little only on itself: its sessions are in its peers'
replicas of its store, its memory in theirs, its config in every node's
config log. On the arbiter, `veles pool invite <name> --recover` mints a
recovery invite for that member — the node id this arbiter binds the
name to, the url it links it at. On the bare machine, `veles recover
'<invite>' --as <name>` takes that id back, re-links the whole pool with
new tokens (the redeem rotates the arbiter's side, the introduction each
member's), folds its sessions back from the peer's replica, pulls its
memory and config, copies the peer's skills and commands where none are,
and sends the vault a join request a member admits. It ends by listing
what it could not restore. The whole procedure, from a bare machine:
[docs/recovery.md](recovery.md).

The peer answers a recovery ask only for the node it binds the asker to,
and each kind of data only to the list that already carries it
(`storesync_peers` for the replica, `memsync_peers` for memory and
config); skills and commands, which no sync carries, only for a day after
a recovery invite re-linked that peer.

## Bot challenges (captchas)

A page behind a "verify you are human" check — Cloudflare's interstitial
or Turnstile, reCAPTCHA, hCaptcha, DataDome, PerimeterX, or a generic
gate — is put to you to solve for the agent, wherever you are talking to
it. The agent never tries to solve one itself.

- `web_extract` does not hand the model the challenge page as if it were
  the page: it opens the same URL in a browser and puts the challenge to
  a person itself. An owner's session uses the agent's browser; anyone
  else's uses the guest browser, behind its own proxy, with no cookies of
  the owner's.
- A browser tool that lands on a challenge asks the people on the
  session instead of answering at once. You see the page as a picture and
  act on it; each action returns a fresh picture, until the check is gone
  or you say `solved` or `give up`. The model then gets the real page,
  told whether you solved it or it cleared on its own — or, if you gave
  up or nobody answered, the challenge and why.

Where you answer:

| surface  | what you get |
|----------|--------------|
| desktop  | a dialog with the picture: click on it where you would click on the page; Type, Enter, Tab; Solved, Give up, and Open a window where the browser's node has a display |
| Telegram | the picture, the question, and a link to the relay page |
| IRC      | the question and a link to the relay page |
| TUI, CLI | the question; answer `click X Y`, `type TEXT`, `key Enter`, `solved`, `give up` |

**The relay page** is a small web page the gateway serves for as long as
the relay runs, at `/challenge/<token>` on its desktop API listener: the
picture, the same buttons, a click on the picture sent in the page's own
pixels. Its random token is its only credential (a chat client has no
bearer token to send) and it is gone the moment the relay ends. The link
names `http://127.0.0.1:<port>` unless you set `VELES_CHALLENGE_URL` to
the address your phone reaches the gateway at — over WireGuard, say:

```sh
VELES_CHALLENGE_URL=http://10.8.0.1:9900
```

The page is in English only for now.

**A real window.** Where the node running the browser has a display,
*Open a window* restarts the browser headed with its cookies and storage,
you solve the check there and answer `solved`, and it goes back to
headless with what you earned. The state it carries across lives in the
data directory (mode 0700) only for that moment.

**With a re-homed browser** (`"browser_*" = "laptop"`), the pictures and
the clicks travel to the laptop and the question stays with the session:
a session on the phone gets the laptop's browser and residential IP, and
the check still reaches you on the phone.

**The browser does not say it is automated.** Both browsers launch
without Chrome's automation flag (`navigator.webdriver` is false) and move
the pointer like a hand: Cloudflare turned down every solve in a browser
that said it was automated. `[web] browser_webdriver = true` puts the flag
back for a site that treats a declared automaton better; the browser
relaunches when it changes, and the page it had open is gone.

**A page left unsolved is not asked about again** in the same session for
30 minutes — given up on, unanswered, or out of time. The model is told
so, and that it should tell you or find the content elsewhere.

Limits: a relay gives up after 40 rounds or 15 minutes, and each question
after 10 minutes unanswered.

## Downloads (PDFs)

`web_extract` reads web pages; a PDF it downloads instead, and so does a
relay whose solved page turns out to be one (the browser fetches it from
inside the page, with the cookies the solve earned). The file lands where
the session's commands run — its sandbox at `/work/downloads/<name>`, or
`~/.cache/veles/downloads/` on the host for a session that runs there —
and the model is told the path and to read it with `pdftotext`. The
sandbox image carries `pdftotext` and `file`.

A file is downloaded on whichever node runs the tool (the laptop, with
`"web_*" = "laptop"`) and brought to the session's node with the call's
answer: up to 8 MiB inside it, a larger one in 8 MiB parts the session's
node pulls after it and checks against its sha256. A download may be up
to 128 MiB, and has five minutes to arrive.
