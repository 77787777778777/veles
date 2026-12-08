//! Tickets: cross-node calls that a FRONTEND authorized
//! (PLAN-pool-round.md Part D3; USER 2026-09-29).
//!
//! A peer may ask this node to run what the ACL's User role may run, plus
//! browser tools and read-only file tools, without asking anyone. Anything
//! more needs a ticket, which authorizes ONE exact call — the tool, the
//! sha256 of its canonical arguments, the target node, the origin node,
//! the session, the grant level and an expiry — signed with a key that a
//! frontend holds. The point (USER): "not cross-node confidentiality but
//! rather limiting the blast radius of a node compromise".
//!
//! **Gateways only verify.** They hold public keys
//! (`[cluster.ticket_signers]`, [`KEY_PREFIX`] and base64url), never a
//! private key and never a passphrase, so a node cannot authorize itself.
//! A gateway that received a ticket may forward it with the call, and the
//! target verifies it again.
//!
//! **Where a key lives does not matter.** A key on the requesting node's
//! own machine signs that node's calls like any other (USER 2026-09-30):
//! a compromised gateway already runs anything on its own machine, and
//! what a ticket must stop is that gateway compromising its PEERS at once.
//! It holds no key, so every raised call waits on a person reading the
//! exact call. A rule refusing same-machine keys (in the plan until
//! 2026-09-30) bought little more than that, and it broke the two-device
//! pool: with the arbiter gone, the survivor's own key is the only one
//! left to sign its takeover.
//!
//! **No elliptic curves** (USER 2026-12-07; PLAN-pq.md D2, D3). Tickets
//! are signed with RSA-4096 (RSASSA-PSS, SHA-512). A forged signature
//! needs the break at the moment of forging, so nothing signed today is
//! at risk from a later one, and a key in config carries its algorithm as
//! a tag (`rsa4096:`) so a later scheme can replace RSA without a new wire
//! format. The algorithm lives in one place, the `alg` module at the end
//! of this file: key generation, the key file's PKCS#8, signing,
//! verifying, what a public key must be, and the signature length
//! everything else here derives its bounds from. Ed25519 keys and
//! `veles-ticket:1.` tickets, which older releases made, are refused with
//! what to do about them: a signing device runs `veles ticket keygen`
//! again and the gateways take its new key. Until then no raised
//! cross-node call is ticketed.
//!
//! **Wire shape.** A ticket is one token with no whitespace in it (the
//! paste path: the owner signs on any key-holding device and pastes the
//! ticket as a plain chat message):
//!
//! ```text
//! veles-ticket:2.<key id>.<base64url payload>.<base64url signature>
//! ```
//!
//! A 512-byte signature makes a ticket about 830 characters. That fits
//! one Telegram message, and takes two or three IRC lines (512 bytes with
//! the command): no signature without a curve fits one, RSA-2048 alone
//! being 342 characters of base64url (PLAN-pq.md D2). The owner's client
//! cuts a pasted ticket into several messages; [`cut_short`] and
//! [`continues_ticket`] are what `ask::reply_for_chat` puts it back
//! together with, on any chat surface, and [`MAX_TICKET_CHARS`] is the
//! longest ticket a surface must carry.
//!
//! The payload carries only what the verifier cannot know on its own —
//! the ticket id, session, tool, grant and expiry. The SIGNED bytes are
//! the full call ([`signing_bytes`]): the verifier rebuilds them from the
//! payload plus its own node id, the authenticated peer's node id and the
//! hash of the arguments it was actually handed. A ticket for any other
//! call, node or argument fails the signature, however its payload reads.
//!
//! A request (what a signer is shown and asked to sign) is the other
//! direction and may be long: it carries the arguments IN FULL, so the
//! person approving reads what will run, not a summary written by the
//! node asking.

use anyhow::{Context, Result};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

pub const TICKET_PREFIX: &str = "veles-ticket:2.";
/// The Ed25519 tickets of older releases: still recognised as tickets, so
/// a paste of one is refused with what to do instead of going to the
/// model as a prompt, and never verified.
pub const LEGACY_TICKET_PREFIX: &str = "veles-ticket:1.";
pub const REQUEST_PREFIX: &str = "veles-ticket-request:1.";
/// What a signer key starts with in `[cluster.ticket_signers]`.
pub const KEY_PREFIX: &str = alg::CONFIG_PREFIX;
/// The signature algorithm's name, for messages.
pub const ALGORITHM: &str = alg::NAME;
/// The signature as a ticket carries it: base64url, unpadded.
const SIGNATURE_B64_LEN: usize = (alg::SIGNATURE_LEN * 4).div_ceil(3);
/// The longest payload a ticket carries, encoded. The payload is an id,
/// a session id, a tool name, a grant and a time: a few hundred
/// characters. The bound is what lets a paste cut into pieces be told
/// from a stream of base64 that never ends.
const MAX_PAYLOAD_CHARS: usize = 2048;
/// The longest ticket: prefix, key id, payload, signature and the dots.
pub const MAX_TICKET_CHARS: usize =
    TICKET_PREFIX.len() + 16 + MAX_PAYLOAD_CHARS + SIGNATURE_B64_LEN + 2;
/// How long a ticket is good for, unless the request says otherwise.
pub const DEFAULT_TTL_SECS: i64 = 600;
/// Clock slack a verifier allows past `exp` — the signer's clock and the
/// target's are different machines.
pub const CLOCK_SKEW_SECS: i64 = 60;

/// What a person holding something an older veles made is told to do.
const REKEY: &str = "run `veles ticket keygen <name>` on the signing device and put the key \
                     it prints in [cluster.ticket_signers] on every gateway that should accept \
                     its tickets";

/// The roles a ticket may grant, lowest first. A ticket never grants more
/// than the target's own ACL gives that role.
pub const GRANTS: [&str; 4] = ["user", "trusted", "admin", "owner"];

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
}

/// JSON with every object's keys sorted, compact — the one byte form an
/// argument set hashes to, whatever order a model or a surface wrote the
/// keys in.
pub fn canonical_json(v: &serde_json::Value) -> String {
    fn walk(v: &serde_json::Value, out: &mut String) {
        match v {
            serde_json::Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                out.push('{');
                for (i, k) in keys.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&serde_json::to_string(k).unwrap_or_default());
                    out.push(':');
                    walk(&m[k.as_str()], out);
                }
                out.push('}');
            }
            serde_json::Value::Array(a) => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    walk(x, out);
                }
                out.push(']');
            }
            other => out.push_str(&other.to_string()),
        }
    }
    let mut out = String::new();
    walk(v, &mut out);
    out
}

/// sha256 of the canonical arguments, hex.
pub fn args_hash(args: &serde_json::Value) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(canonical_json(args).as_bytes());
    format!("{:x}", h.finalize())
}

/// A signer key's id: the first 8 bytes of sha256(public key), hex. It
/// names the key in a ticket; the key itself comes from config.
pub fn key_id_of(public: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(public);
    d[..8].iter().map(|b| format!("{b:02x}")).collect()
}

fn random_id() -> Result<String> {
    let mut buf = [0u8; 9];
    aws_lc_rs::rand::fill(&mut buf).map_err(|_| anyhow::anyhow!("no system randomness"))?;
    Ok(b64().encode(buf))
}

// ── the request: what a signer is shown ────────────────────────────

/// One call, in full, as a signer is asked to authorize it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TicketRequest {
    /// Becomes the ticket's id — the unit a target spends.
    pub id: String,
    /// The node that will make the call (full node id).
    pub origin: String,
    /// The node that will run it (full node id).
    pub target: String,
    pub session: String,
    pub tool: String,
    /// The arguments, in full.
    pub args: serde_json::Value,
    /// The role the call runs as on the target (see [`GRANTS`]).
    pub grant: String,
    /// Unix seconds after which no target accepts the ticket.
    pub exp: i64,
}

impl TicketRequest {
    /// A new request for `tool(args)` from `origin` to `target`, good for
    /// `ttl_secs` from now.
    pub fn new(
        origin: &str,
        target: &str,
        session: &str,
        tool: &str,
        args: serde_json::Value,
        grant: &str,
        ttl_secs: i64,
    ) -> Result<Self> {
        anyhow::ensure!(GRANTS.contains(&grant), "unknown grant {grant:?}");
        Ok(Self {
            id: random_id()?,
            origin: origin.to_string(),
            target: target.to_string(),
            session: session.to_string(),
            tool: tool.to_string(),
            args,
            grant: grant.to_string(),
            exp: chrono::Utc::now().timestamp() + ttl_secs,
        })
    }

    /// The request as one pasteable token.
    pub fn encode(&self) -> Result<String> {
        Ok(format!(
            "{REQUEST_PREFIX}{}",
            b64().encode(serde_json::to_vec(self)?)
        ))
    }

    /// Parse a pasted request (surrounding text ignored: the token is
    /// found wherever it sits in the line).
    pub fn decode(text: &str) -> Result<Self> {
        let start = text
            .find(REQUEST_PREFIX)
            .context("no ticket request in this text")?;
        let body: String = text[start + REQUEST_PREFIX.len()..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        let bytes = b64()
            .decode(body.as_bytes())
            .context("the ticket request is not base64url")?;
        serde_json::from_slice(&bytes).context("the ticket request is not a request")
    }

    /// What the person approving reads: the call, the nodes, the grant.
    /// The arguments are shown in full up to `max_arg_chars`, and the
    /// remainder is counted, never silently cut.
    pub fn describe(&self, max_arg_chars: usize) -> String {
        let args = serde_json::to_string_pretty(&self.args).unwrap_or_default();
        let total = args.chars().count();
        let shown: String = args.chars().take(max_arg_chars).collect();
        let more = if total > max_arg_chars {
            format!(
                "\n… {} more characters (sha256 {})",
                total - max_arg_chars,
                args_hash(&self.args)
            )
        } else {
            String::new()
        };
        format!(
            "{tool} on node {target}, asked by node {origin} for session {session}, as {grant}, \
             until {exp}\nargs:\n{shown}{more}",
            tool = self.tool,
            target = self.target,
            origin = self.origin,
            session = self.session,
            grant = self.grant,
            exp = chrono::DateTime::from_timestamp(self.exp, 0)
                .map(|t| t.to_rfc3339())
                .unwrap_or_else(|| self.exp.to_string()),
        )
    }
}

/// The exact bytes a signature covers: the whole call. Built the same way
/// by the signer (from the request) and by the verifier (from the ticket's
/// payload, its own knowledge of both nodes, and the arguments it holds).
#[allow(clippy::too_many_arguments)]
pub fn signing_bytes(
    id: &str,
    origin: &str,
    target: &str,
    session: &str,
    tool: &str,
    args_sha256: &str,
    grant: &str,
    exp: i64,
) -> Vec<u8> {
    format!(
        "veles-ticket-v2\n{id}\n{origin}\n{target}\n{session}\n{tool}\n{args_sha256}\n{grant}\n{exp}\n"
    )
    .into_bytes()
}

// ── the ticket: what a target verifies ─────────────────────────────

/// The part of the call a ticket carries on the wire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Payload {
    i: String,
    s: String,
    n: String,
    g: String,
    e: i64,
}

/// A parsed ticket (not yet verified).
#[derive(Debug, Clone, PartialEq)]
pub struct Ticket {
    pub key_id: String,
    pub id: String,
    pub session: String,
    pub tool: String,
    pub grant: String,
    pub exp: i64,
    sig: Vec<u8>,
}

/// A character a ticket's token is made of: base64url, and the dots
/// between its parts.
fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')
}

/// Refuse a signature that is not exactly a signature long, before any
/// verifying: a paste cut short (one IRC line of several) decodes as
/// base64url often enough, and must be named for what it is rather than
/// fail as a forgery.
fn signature_whole(sig: &[u8]) -> Result<()> {
    anyhow::ensure!(
        sig.len() == alg::SIGNATURE_LEN,
        "the ticket's signature is {} bytes and an {ALGORITHM} signature is {}: the ticket is \
         incomplete (a paste cut short?) or damaged",
        sig.len(),
        alg::SIGNATURE_LEN
    );
    Ok(())
}

/// Where the first ticket in `text` starts, this release's or an older
/// one's.
fn ticket_at(text: &str) -> Option<usize> {
    [TICKET_PREFIX, LEGACY_TICKET_PREFIX]
        .iter()
        .filter_map(|p| text.find(p))
        .min()
}

impl Ticket {
    /// Find and parse the first ticket in `text`. A ticket an older veles
    /// signed with Ed25519 is refused here, with what to do about it.
    pub fn parse(text: &str) -> Result<Self> {
        let Some(start) = text.find(TICKET_PREFIX) else {
            anyhow::ensure!(
                !text.contains(LEGACY_TICKET_PREFIX),
                "this ticket was signed by an older veles with an Ed25519 key, which tickets \
                 no longer accept: {REKEY}, then sign the request again"
            );
            anyhow::bail!("no ticket in this text");
        };
        let token: String = text[start + TICKET_PREFIX.len()..]
            .chars()
            .take_while(|c| is_token_char(*c))
            .collect();
        let token = token.trim_end_matches('.');
        let mut parts = token.split('.');
        let (Some(key_id), Some(payload), Some(sig), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            anyhow::bail!("a ticket is <key id>.<payload>.<signature>");
        };
        let p: Payload = serde_json::from_slice(
            &b64()
                .decode(payload.as_bytes())
                .context("ticket payload is not base64url")?,
        )
        .context("ticket payload is not a ticket")?;
        let sig = b64().decode(sig.as_bytes()).context(
            "the ticket's signature is not base64url: the ticket is incomplete (a paste cut \
                 short?) or damaged",
        )?;
        signature_whole(&sig)?;
        Ok(Self {
            key_id: key_id.to_string(),
            id: p.i,
            session: p.s,
            tool: p.n,
            grant: p.g,
            exp: p.e,
            sig,
        })
    }

    /// Is `text` (a chat line, a pasted message) carrying a ticket? An
    /// older release's counts: it is refused, not read as a prompt.
    pub fn is_in(text: &str) -> bool {
        ticket_at(text).is_some()
    }

    /// Is `text` a pasted ticket, the token alone or with a few words
    /// around it ("here you go: …")? A ticket quoted inside a longer
    /// message, such as a pasted log or a question about a refusal, is not:
    /// that message is a prompt like any other.
    pub fn is_pasted(text: &str) -> bool {
        let Some(at) = ticket_at(text) else {
            return false;
        };
        let end = text[at..]
            .find(char::is_whitespace)
            .map_or(text.len(), |n| at + n);
        text[..at].split_whitespace().count() + text[end..].split_whitespace().count() <= 6
    }
}

// ── a ticket pasted in pieces (PLAN-pq.md D2) ──────────────────────
//
// A ticket is longer than one IRC line, and may be longer than one chat
// message: a client cuts a paste wherever its limit falls, and every
// piece after the first is bare base64url, perhaps with a dot.
// `ask::reply_for_chat` holds the pieces; these two say what a piece is.

/// The start of a ticket that `text` was cut short of: the token, from
/// its prefix to the end of the message, when the message holds the
/// ticket and a few words before it, nothing after it, and less
/// signature than a whole ticket has. `None` for a whole ticket, for
/// anything else, and for a token already longer than any ticket.
pub fn cut_short(text: &str) -> Option<&str> {
    let t = text.trim();
    let at = t.find(TICKET_PREFIX)?;
    if t[..at].split_whitespace().count() > 6 {
        return None; // quoted inside something longer: a prompt
    }
    let token = &t[at..];
    if token.len() > MAX_TICKET_CHARS || !token[TICKET_PREFIX.len()..].chars().all(is_token_char) {
        return None;
    }
    let parts: Vec<&str> = token[TICKET_PREFIX.len()..].split('.').collect();
    let short = match parts.as_slice() {
        [key] => key.len() <= 16,
        [key, payload] => key.len() == 16 && payload.len() <= MAX_PAYLOAD_CHARS,
        [key, payload, sig] => {
            key.len() == 16 && payload.len() <= MAX_PAYLOAD_CHARS && sig.len() < SIGNATURE_B64_LEN
        }
        _ => false,
    };
    short.then_some(token)
}

/// May `text` be a later piece of a ticket: base64url characters and
/// dots, and nothing else?
pub fn continues_ticket(text: &str) -> bool {
    let t = text.trim();
    !t.is_empty() && t.len() <= MAX_TICKET_CHARS && t.chars().all(is_token_char)
}

/// A public key this node trusts to sign tickets.
#[derive(Debug, Clone)]
pub struct TrustedSigner {
    pub name: String,
    pub key_id: String,
    pub public: Vec<u8>,
}

impl TrustedSigner {
    /// From a config entry: `key = "<KEY_PREFIX><base64url>"`, what
    /// `veles ticket keygen` prints.
    pub fn from_config(name: &str, key: &str) -> Result<Self> {
        let key = key.trim();
        anyhow::ensure!(
            !key.starts_with("ed25519:"),
            "ticket signer {name}: Ed25519 signer keys are no longer accepted; {REKEY}"
        );
        let b = key.strip_prefix(KEY_PREFIX).with_context(|| {
            format!("ticket signer {name}: the key must start with {KEY_PREFIX}")
        })?;
        let public = b64()
            .decode(b.trim().as_bytes())
            .with_context(|| format!("ticket signer {name}: the key is not base64url"))?;
        alg::check_public(&public).with_context(|| {
            format!("ticket signer {name}: the key is not an {ALGORITHM} public key")
        })?;
        Ok(Self {
            name: name.to_string(),
            key_id: key_id_of(&public),
            public,
        })
    }
}

/// The signers this node trusts, from `[cluster.ticket_signers]`. An
/// entry that does not parse is skipped with a warning — it can only ever
/// refuse tickets, never grant one.
pub fn trusted_signers(cfg: &crate::config::VelesConfig) -> Vec<TrustedSigner> {
    cfg.cluster
        .ticket_signers
        .iter()
        .filter_map(|(name, e)| match TrustedSigner::from_config(name, &e.key) {
            Ok(t) => Some(t),
            Err(err) => {
                tracing::warn!("[cluster.ticket_signers.{name}] ignored: {err:#}");
                None
            }
        })
        .collect()
}

/// Everything a verifier knows about the call in front of it.
pub struct CallContext<'a> {
    /// This node's id — the ticket's target must be it.
    pub me: &'a str,
    /// The authenticated peer's node id — the ticket's origin must be it.
    pub origin: &'a str,
    pub session: &'a str,
    pub tool: &'a str,
    pub args: &'a serde_json::Value,
    pub now: i64,
}

/// What a verified ticket allows.
#[derive(Debug, Clone, PartialEq)]
pub struct Verified {
    pub id: String,
    pub grant: String,
    pub signer: String,
    pub exp: i64,
}

/// Verify `ticket` for exactly the call in `ctx`. Every check names what
/// failed — a refusal is read by a person deciding what to do next.
pub fn verify(ticket: &Ticket, trusted: &[TrustedSigner], ctx: &CallContext) -> Result<Verified> {
    let signer = trusted
        .iter()
        .find(|s| s.key_id == ticket.key_id)
        .with_context(|| {
            format!(
                "ticket signed by key {} — not in [cluster.ticket_signers] here",
                ticket.key_id
            )
        })?;
    anyhow::ensure!(
        GRANTS.contains(&ticket.grant.as_str()),
        "ticket grants {:?}, which is not a role",
        ticket.grant
    );
    anyhow::ensure!(
        ticket.tool == ctx.tool && ticket.session == ctx.session,
        "ticket is for {} in session {} — this call is {} in {}",
        ticket.tool,
        ticket.session,
        ctx.tool,
        ctx.session
    );
    anyhow::ensure!(
        ctx.now <= ticket.exp + CLOCK_SKEW_SECS,
        "ticket expired at {} (now {})",
        ticket.exp,
        ctx.now
    );
    let msg = signing_bytes(
        &ticket.id,
        ctx.origin,
        ctx.me,
        ctx.session,
        ctx.tool,
        &args_hash(ctx.args),
        &ticket.grant,
        ticket.exp,
    );
    signature_whole(&ticket.sig)?;
    anyhow::ensure!(
        alg::verify(&signer.public, &msg, &ticket.sig),
        "ticket signature does not match this call — a different node, session, tool or \
         argument set was signed"
    );
    Ok(Verified {
        id: ticket.id.clone(),
        grant: ticket.grant.clone(),
        signer: signer.name.clone(),
        exp: ticket.exp,
    })
}

/// Record a verified ticket as used. A ticket is good for ONE call: a
/// second presentation is refused by id. Expired ids are pruned on the
/// way (they could not verify again anyway).
pub fn spend(store: &crate::store::Store, v: &Verified, now: i64) -> Result<()> {
    let conn = store.conn();
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS ticket_spent (
            id TEXT PRIMARY KEY,
            exp INTEGER NOT NULL,
            spent_at TEXT DEFAULT (datetime('now'))
        );",
    )?;
    conn.execute(
        "DELETE FROM ticket_spent WHERE exp < ?1",
        rusqlite::params![now - CLOCK_SKEW_SECS],
    )?;
    let n = conn.execute(
        "INSERT OR IGNORE INTO ticket_spent (id, exp) VALUES (?1, ?2)",
        rusqlite::params![v.id, v.exp],
    )?;
    anyhow::ensure!(
        n == 1,
        "ticket {} was already used — a ticket runs one call",
        v.id
    );
    Ok(())
}

// ── keys: held by frontends, never by a gateway ────────────────────

/// A signing key, decrypted, in a frontend's memory for its unlock window.
pub struct SignerKey {
    pair: alg::Pair,
}

impl SignerKey {
    /// A fresh key: the key pair, and its PKCS#8 bytes to store encrypted.
    pub fn generate() -> Result<(Self, Vec<u8>)> {
        let (pair, pkcs8) = alg::generate()?;
        Ok((Self { pair }, pkcs8))
    }

    pub fn from_pkcs8(pkcs8: &[u8]) -> Result<Self> {
        Ok(Self {
            pair: alg::from_pkcs8(pkcs8)?,
        })
    }

    /// The public key as a config value: `<KEY_PREFIX><base64url>`.
    pub fn public_config(&self) -> String {
        format!("{KEY_PREFIX}{}", b64().encode(self.pair.public()))
    }

    pub fn key_id(&self) -> String {
        key_id_of(self.pair.public())
    }

    /// Keys for tests, made once per test process and handed out by
    /// index: key `i` is the same key every time, and keys of different
    /// indices differ (two signers in one test take 0 and 1). An RSA-4096
    /// key takes seconds to make in a debug build, and tests across the
    /// workspace need signers by the dozen. Each is an ordinary freshly
    /// generated key, shared within the process; nothing outside tests
    /// calls this.
    #[doc(hidden)]
    pub fn test_key(i: usize) -> (Self, Vec<u8>) {
        static KEYS: std::sync::OnceLock<std::sync::Mutex<Vec<Vec<u8>>>> =
            std::sync::OnceLock::new();
        let mut keys = KEYS
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        while keys.len() <= i {
            keys.push(alg::generate().expect("a test key").1);
        }
        let pkcs8 = keys[i].clone();
        (Self::from_pkcs8(&pkcs8).expect("a test key"), pkcs8)
    }

    /// Sign `req`, producing the one-line ticket.
    pub fn sign(&self, req: &TicketRequest) -> Result<String> {
        anyhow::ensure!(
            GRANTS.contains(&req.grant.as_str()),
            "unknown grant {:?}",
            req.grant
        );
        let msg = signing_bytes(
            &req.id,
            &req.origin,
            &req.target,
            &req.session,
            &req.tool,
            &args_hash(&req.args),
            &req.grant,
            req.exp,
        );
        let payload = b64().encode(serde_json::to_vec(&Payload {
            i: req.id.clone(),
            s: req.session.clone(),
            n: req.tool.clone(),
            g: req.grant.clone(),
            e: req.exp,
        })?);
        // Bounded so that every ticket signed here can be put back
        // together from a paste cut into pieces (`cut_short`).
        anyhow::ensure!(
            payload.len() <= MAX_PAYLOAD_CHARS,
            "the session id and tool name are too long for a ticket ({} characters encoded, \
             at most {MAX_PAYLOAD_CHARS})",
            payload.len()
        );
        let sig = self.pair.sign(&msg)?;
        Ok(format!(
            "{TICKET_PREFIX}{}.{payload}.{}",
            self.key_id(),
            b64().encode(sig)
        ))
    }
}

/// Where a device keeps its signing key: `veles-signer/` beside the
/// gateway's config dir, NOT inside it. The file is encrypted to a
/// passphrase either way; keeping it apart is so nothing mistakes it for
/// gateway state (a backup, a configsync, a scratch copy).
pub fn key_dir() -> std::path::PathBuf {
    let cfg = crate::config::config_dir();
    cfg.parent()
        .map(|p| p.join("veles-signer"))
        .unwrap_or_else(|| cfg.join("signer"))
}

/// Encrypt `pkcs8` to `passphrase` (age, scrypt) and write it 0600.
pub fn save_key(path: &std::path::Path, pkcs8: &[u8], passphrase: &str) -> Result<()> {
    anyhow::ensure!(
        passphrase.chars().count() >= 8,
        "the passphrase must be at least 8 characters"
    );
    let recipient = age::scrypt::Recipient::new(passphrase.to_string().into());
    let enc = age::encrypt(&recipient, pkcs8).context("encrypting the key")?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let armored = format!(
        "# veles ticket signing key (age, passphrase)\n{}\n",
        b64().encode(enc)
    );
    crate::setup::write_private(path, &armored)
}

/// Decrypt a key file with `passphrase`.
pub fn load_key(path: &std::path::Path, passphrase: &str) -> Result<SignerKey> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading the signing key {}", path.display()))?;
    let body: String = text
        .lines()
        .filter(|l| !l.starts_with('#'))
        .collect::<Vec<_>>()
        .join("");
    let enc = b64()
        .decode(body.trim().as_bytes())
        .context("the key file is not a veles signing key")?;
    let identity = age::scrypt::Identity::new(passphrase.to_string().into());
    let pkcs8 = age::decrypt(&identity, &enc)
        .map_err(|_| anyhow::anyhow!("wrong passphrase (or not a veles signing key)"))?;
    SignerKey::from_pkcs8(&pkcs8).map_err(|e| {
        // The Ed25519 OID (1.3.101.112), as older releases' PKCS#8 has it.
        if pkcs8
            .windows(5)
            .any(|w| w == [0x06, 0x03, 0x2b, 0x65, 0x70])
        {
            anyhow::anyhow!(
                "{} is an Ed25519 key from an older veles, which tickets no longer accept: \
                 {REKEY}",
                path.display()
            )
        } else {
            e
        }
    })
}

// ── the signature algorithm ────────────────────────────────────────

/// Everything that depends on the signature algorithm, and nothing else:
/// key generation, the PKCS#8 a key file holds, signing, verifying, what
/// a public key in config must be, and the signature length the rest of
/// the file derives its bounds from (PLAN-pq.md D2).
///
/// RSA-4096 with RSASSA-PSS over SHA-512, from AWS-LC. A quantum computer
/// that breaks RSA one day cannot reach back: a forged ticket needs the
/// break at the moment of forging, and a ticket is good for minutes. The
/// key in config carries its algorithm as a tag ([`CONFIG_PREFIX`]), so a
/// later scheme can stand beside this one, and the ticket's key id names
/// the key: the wire format does not change with the algorithm.
mod alg {
    use anyhow::Result;
    use aws_lc_rs::encoding::AsDer as _;
    use aws_lc_rs::signature::KeyPair as _;

    /// Its name, as messages print it.
    pub const NAME: &str = "RSA-4096";
    /// A public key in `[cluster.ticket_signers]` starts with this tag.
    pub const CONFIG_PREFIX: &str = "rsa4096:";
    /// Every signature is exactly the modulus long: 4096 bits.
    pub const SIGNATURE_LEN: usize = 512;

    /// Held so that it is freed inside this crate (pitfall 396).
    pub struct Pair(crate::rsa4096::HeldPair);

    /// A fresh key pair and its PKCS#8. Slow: seconds on a laptop, more
    /// on a phone, and far more in a debug build (tests take theirs from
    /// `super::test_key`).
    pub fn generate() -> Result<(Pair, Vec<u8>)> {
        let pair = aws_lc_rs::rsa::KeyPair::generate(aws_lc_rs::rsa::KeySize::Rsa4096)
            .map_err(|_| anyhow::anyhow!("key generation failed"))?;
        let pkcs8 = pair
            .as_der()
            .map_err(|_| anyhow::anyhow!("key generation produced an unwritable key"))?;
        let pkcs8 = pkcs8.as_ref().to_vec();
        Ok((Pair(crate::rsa4096::HeldPair::new(pair)), pkcs8))
    }

    pub fn from_pkcs8(pkcs8: &[u8]) -> Result<Pair> {
        let pair = aws_lc_rs::rsa::KeyPair::from_pkcs8(pkcs8)
            .map_err(|_| anyhow::anyhow!("not an {NAME} key"))?;
        anyhow::ensure!(
            pair.public_modulus_len() == SIGNATURE_LEN,
            "an RSA key of {} bits, and a ticket key is {NAME}",
            pair.public_modulus_len() * 8
        );
        Ok(Pair(crate::rsa4096::HeldPair::new(pair)))
    }

    /// Is `public` a key this algorithm verifies with: an RSA public key
    /// (DER, RFC 8017) with a 4096-bit modulus?
    pub fn check_public(public: &[u8]) -> Result<()> {
        let key = aws_lc_rs::rsa::PublicKey::from_der(public)
            .map_err(|_| anyhow::anyhow!("not an RSA public key"))?;
        anyhow::ensure!(
            key.modulus_len() == SIGNATURE_LEN,
            "an RSA key of {} bits, and a ticket signer's is {NAME}",
            key.modulus_len() * 8
        );
        Ok(())
    }

    impl Pair {
        /// The public key as config carries it: DER (RFC 8017
        /// `RSAPublicKey`).
        pub fn public(&self) -> &[u8] {
            self.0.public_key().as_ref()
        }

        pub fn sign(&self, msg: &[u8]) -> Result<Vec<u8>> {
            let mut sig = vec![0u8; self.0.public_modulus_len()];
            self.0
                .sign(
                    &aws_lc_rs::signature::RSA_PSS_SHA512,
                    &aws_lc_rs::rand::SystemRandom::new(),
                    msg,
                    &mut sig,
                )
                .map_err(|_| anyhow::anyhow!("signing failed"))?;
            Ok(sig)
        }
    }

    /// Does `sig` sign `msg` under the public key `public`?
    pub fn verify(public: &[u8], msg: &[u8], sig: &[u8]) -> bool {
        aws_lc_rs::signature::UnparsedPublicKey::new(
            &aws_lc_rs::signature::RSA_PSS_2048_8192_SHA512,
            public,
        )
        .verify(msg, sig)
        .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A paste is the ticket and a few words; a ticket inside a longer
    /// message leaves that message a prompt.
    #[test]
    fn a_paste_is_the_ticket_and_a_few_words() {
        // An older release's ticket is still a paste: it is refused, not
        // sent to the model as a prompt.
        assert!(Ticket::is_pasted("veles-ticket:1.key.payload.signature"));
        assert!(Ticket::is_in("look: veles-ticket:1.key.payload.signature"));
        let t = "veles-ticket:2.key.payload.signature";
        assert!(Ticket::is_pasted(t));
        assert!(Ticket::is_pasted(&format!("  {t}\n")));
        assert!(Ticket::is_pasted(&format!("here you go: {t}")));
        assert!(Ticket::is_pasted(&format!("{t} — signed it, thanks")));
        assert!(!Ticket::is_pasted("no ticket in this message"));
        assert!(!Ticket::is_pasted(&format!(
            "the gateway log says it refused {t} at 11:02, what does that mean for the deploy?"
        )));
        assert!(!Ticket::is_pasted(&format!(
            "error: ticket refused\n  input: {t}\n  reason: expired\n  at remotetool.rs:520"
        )));
    }

    /// Signer `i` of the test pool, and the trust a gateway gives it.
    fn signer(i: usize) -> (SignerKey, TrustedSigner) {
        let (k, _) = SignerKey::test_key(i);
        let t = TrustedSigner::from_config("phone-app", &k.public_config()).unwrap();
        (k, t)
    }

    fn a_signer() -> (SignerKey, TrustedSigner) {
        signer(0)
    }

    fn req() -> TicketRequest {
        TicketRequest::new(
            "node-laptop",
            "node-phone",
            "20260929_120000_abcdef",
            "terminal",
            serde_json::json!({"command": "rm -rf build", "timeout": 30}),
            "owner",
            DEFAULT_TTL_SECS,
        )
        .unwrap()
    }

    fn ctx<'a>(r: &'a TicketRequest, args: &'a serde_json::Value) -> CallContext<'a> {
        CallContext {
            me: &r.target,
            origin: &r.origin,
            session: &r.session,
            tool: &r.tool,
            args,
            now: chrono::Utc::now().timestamp(),
        }
    }

    #[test]
    fn a_ticket_verifies_for_exactly_its_call_fits_telegram_and_takes_irc_lines() {
        let (key, trusted) = a_signer();
        let r = req();
        let line = key.sign(&r).unwrap();
        assert!(line.starts_with("veles-ticket:2."), "{line}");
        // One Telegram message with a few words around it; more than one
        // IRC line, which is why a paste is put back together (D2).
        assert!(line.len() < 1000, "{} chars: {line}", line.len());
        assert!(line.len() > 450, "{} chars", line.len());
        assert!(line.len() <= MAX_TICKET_CHARS);
        let t = Ticket::parse(&format!("here you go: {line} thanks")).unwrap();
        let v = verify(&t, &[trusted], &ctx(&r, &r.args)).unwrap();
        assert_eq!(v.grant, "owner");
        assert_eq!(v.signer, "phone-app");
    }

    /// What config carries is the public key's DER, tagged `rsa4096:`:
    /// those bytes verify a signature on their own. Anything that is not
    /// an RSA key with a 4096-bit modulus is refused, saying so.
    #[test]
    fn the_key_in_config_is_a_tagged_rsa_4096_public_key() {
        let (key, trusted) = a_signer();
        let cfg = key.public_config();
        let der = b64()
            .decode(cfg.strip_prefix("rsa4096:").expect("the tag").as_bytes())
            .unwrap();
        assert_eq!(trusted.public, der);
        let sig = key.pair.sign(b"veles-ticket-v2\nmilo\n").unwrap();
        assert_eq!(sig.len(), 512);
        assert!(alg::verify(&der, b"veles-ticket-v2\nmilo\n", &sig));
        assert!(!alg::verify(&der, b"veles-ticket-v2\nash\n", &sig));

        let refused =
            |key: &str| format!("{:#}", TrustedSigner::from_config("ash", key).unwrap_err());
        let e = refused(&format!("rsa4096:{}", b64().encode(&der[..der.len() - 1])));
        assert!(e.contains("not an RSA public key"), "{e}");
        let e = refused("rsa:AAAA");
        assert!(e.contains("must start with rsa4096:"), "{e}");
        // A smaller RSA key, in config and as a key file.
        let small = aws_lc_rs::rsa::KeyPair::generate(aws_lc_rs::rsa::KeySize::Rsa2048).unwrap();
        let small_public = {
            use aws_lc_rs::signature::KeyPair as _;
            small.public_key().as_ref().to_vec()
        };
        let e = refused(&format!("rsa4096:{}", b64().encode(&small_public)));
        assert!(e.contains("2048 bits") && e.contains("RSA-4096"), "{e}");
        let small_pkcs8 = {
            use aws_lc_rs::encoding::AsDer as _;
            small.as_der().unwrap().as_ref().to_vec()
        };
        let e = match SignerKey::from_pkcs8(&small_pkcs8) {
            Ok(_) => panic!("a 2048-bit key loaded"),
            Err(e) => e.to_string(),
        };
        assert!(e.contains("2048 bits"), "{e}");
    }

    /// D3: an Ed25519 key in config and a v1 ticket are each refused, and
    /// each refusal says what to do.
    #[test]
    fn what_an_older_veles_made_is_refused_with_what_to_do() {
        let e = TrustedSigner::from_config(
            "orla",
            "ed25519:11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo",
        )
        .unwrap_err()
        .to_string();
        assert!(
            e.contains("Ed25519 signer keys are no longer accepted")
                && e.contains("veles ticket keygen")
                && e.contains("[cluster.ticket_signers]"),
            "{e}"
        );
        let e = Ticket::parse("here: veles-ticket:1.0011223344556677.eyJpIjoiIn0.c2ln")
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("older veles with an Ed25519 key") && e.contains("veles ticket keygen"),
            "{e}"
        );
        assert_eq!(
            Ticket::parse("nothing here").unwrap_err().to_string(),
            "no ticket in this text"
        );
    }

    /// D3: a key file an older veles wrote is refused by name.
    #[cfg(unix)]
    #[test]
    fn an_ed25519_key_file_is_refused_with_what_to_do() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.key");
        let old = ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new())
            .unwrap();
        save_key(&path, old.as_ref(), "correct horse battery").unwrap();
        let e = match load_key(&path, "correct horse battery") {
            Ok(_) => panic!("an Ed25519 key loaded"),
            Err(e) => e.to_string(),
        };
        assert!(
            e.contains("Ed25519 key from an older veles") && e.contains("veles ticket keygen"),
            "{e}"
        );
    }

    /// A ticket whose signature is cut short is named for what it is
    /// before any verifying, never taken for a forgery.
    #[test]
    fn a_signature_cut_short_is_refused_before_verifying() {
        let (key, _) = a_signer();
        let line = key.sign(&req()).unwrap();
        // Cut where the base64url still decodes (whole 4-character
        // groups: 510 of the 512 bytes), and where it does not.
        let sig_chars = line.rsplit('.').next().unwrap().len();
        let clean = line.len() - sig_chars % 4;
        let e = Ticket::parse(&line[..clean]).unwrap_err().to_string();
        assert!(
            e.contains("is 510 bytes") && e.contains("incomplete"),
            "{e}"
        );
        let e = Ticket::parse(&line[..line.len() - 5])
            .unwrap_err()
            .to_string();
        assert!(e.contains("incomplete"), "{e}");
        let whole = Ticket::parse(&line).unwrap();
        // And `verify` takes no such signature either, however the ticket
        // in front of it was made.
        let (_, trusted) = a_signer();
        let r = req();
        let mut short = whole.clone();
        short.sig.truncate(alg::SIGNATURE_LEN - 1);
        let e = verify(&short, std::slice::from_ref(&trusted), &ctx(&r, &r.args))
            .unwrap_err()
            .to_string();
        assert!(e.contains("incomplete"), "{e}");
    }

    /// The pieces of a paste: the first holds the prefix and is shorter
    /// than a ticket; the rest are base64url and dots.
    #[test]
    fn a_ticket_cut_into_pieces_is_known_by_its_start() {
        let (key, _) = a_signer();
        let line = key.sign(&req()).unwrap();
        for cut in [
            TICKET_PREFIX.len(),
            20,
            40,
            150,
            line.len() / 2,
            line.len() - 1,
        ] {
            assert_eq!(
                cut_short(&format!("here you go: {}", &line[..cut])),
                Some(&line[..cut]),
                "cut at {cut}"
            );
            assert!(continues_ticket(&line[cut..]), "the rest after {cut}");
        }
        assert_eq!(cut_short(&line), None, "a whole ticket");
        assert_eq!(cut_short(&format!("{line}AAAA")), None, "longer than one");
        assert_eq!(
            cut_short(&format!("{} thanks", &line[..200])),
            None,
            "words after it: not cut by a client"
        );
        assert_eq!(
            cut_short(&format!(
                "the log from this morning on the laptop says it refused {}",
                &line[..200]
            )),
            None,
            "quoted inside something longer"
        );
        assert!(!continues_ticket("thanks, milo"));
        assert!(!continues_ticket("   "));
    }

    /// Every ticket signed here can be put back together: one longer than
    /// the bound the pieces are held to is not made.
    #[test]
    fn a_ticket_too_long_to_put_back_together_is_not_signed() {
        let (key, _) = a_signer();
        let mut r = req();
        r.session = "s".repeat(MAX_PAYLOAD_CHARS);
        let e = key.sign(&r).unwrap_err().to_string();
        assert!(e.contains("too long for a ticket"), "{e}");
    }

    #[test]
    fn argument_order_does_not_matter_but_their_content_does() {
        let (key, trusted) = a_signer();
        let r = req();
        let t = Ticket::parse(&key.sign(&r).unwrap()).unwrap();
        let reordered = serde_json::json!({"timeout": 30, "command": "rm -rf build"});
        assert!(verify(&t, std::slice::from_ref(&trusted), &ctx(&r, &reordered)).is_ok());
        let other = serde_json::json!({"command": "rm -rf /", "timeout": 30});
        let e = verify(&t, &[trusted], &ctx(&r, &other))
            .unwrap_err()
            .to_string();
        assert!(e.contains("does not match this call"), "{e}");
    }

    #[test]
    fn a_ticket_is_refused_for_another_node_session_tool_signer_or_time() {
        let (key, trusted) = a_signer();
        let r = req();
        let t = Ticket::parse(&key.sign(&r).unwrap()).unwrap();
        let tr = std::slice::from_ref(&trusted);
        let mut c = ctx(&r, &r.args);
        c.me = "node-other";
        assert!(verify(&t, tr, &c).is_err(), "wrong audience");
        let mut c = ctx(&r, &r.args);
        c.origin = "node-rogue";
        assert!(verify(&t, tr, &c).is_err(), "wrong origin");
        let mut c = ctx(&r, &r.args);
        c.tool = "write_file";
        assert!(verify(&t, tr, &c).is_err(), "wrong tool");
        let mut c = ctx(&r, &r.args);
        c.session = "another";
        assert!(verify(&t, tr, &c).is_err(), "wrong session");
        let mut c = ctx(&r, &r.args);
        c.now = r.exp + CLOCK_SKEW_SECS + 1;
        assert!(verify(&t, tr, &c)
            .unwrap_err()
            .to_string()
            .contains("expired"));
        let (_, stranger) = signer(1);
        assert!(
            verify(&t, &[stranger], &ctx(&r, &r.args)).is_err(),
            "unknown key"
        );
        let mut forged = t.clone();
        forged.grant = "admin".into();
        assert!(
            verify(&forged, tr, &ctx(&r, &r.args)).is_err(),
            "a raised grant breaks the signature"
        );
    }

    #[test]
    fn a_ticket_runs_one_call() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(&dir.path().join("s.db")).unwrap();
        let (key, trusted) = a_signer();
        let r = req();
        let t = Ticket::parse(&key.sign(&r).unwrap()).unwrap();
        let v = verify(&t, &[trusted], &ctx(&r, &r.args)).unwrap();
        let now = chrono::Utc::now().timestamp();
        spend(&store, &v, now).expect("first use");
        let e = spend(&store, &v, now).unwrap_err().to_string();
        assert!(e.contains("already used"), "{e}");
    }

    #[test]
    fn a_request_round_trips_and_shows_the_call_in_full() {
        let r = req();
        let back =
            TicketRequest::decode(&format!("ticket needed: {} (paste)", r.encode().unwrap()))
                .unwrap();
        assert_eq!(back, r);
        let d = r.describe(1000);
        assert!(
            d.contains("rm -rf build") && d.contains("node-phone"),
            "{d}"
        );
        let short = r.describe(10);
        assert!(short.contains("more characters"), "{short}");
    }

    #[cfg(unix)]
    #[test]
    fn a_key_file_needs_its_passphrase() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k.key");
        // The one real generation in this file; what it costs is printed
        // (`--nocapture`), since tests elsewhere take pooled keys.
        let t0 = std::time::Instant::now();
        let (key, pkcs8) = SignerKey::generate().unwrap();
        eprintln!("an {ALGORITHM} key took {:?} to generate", t0.elapsed());
        assert!(key.public_config().starts_with("rsa4096:"));
        save_key(&path, &pkcs8, "correct horse battery").unwrap();
        assert!(load_key(&path, "wrong passphrase").is_err());
        let back = load_key(&path, "correct horse battery").unwrap();
        assert_eq!(back.key_id(), key.key_id());
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(
            save_key(&path, &pkcs8, "short").is_err(),
            "a real passphrase"
        );
    }
}
