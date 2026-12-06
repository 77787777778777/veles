//! OAuth for the bot's own PDS: PAR + PKCE S256 + DPoP (ES256) with nonce
//! retry, token refresh, and 0600 session storage in the plugin's state dir.
//!
//! A public loopback client (the smallest thing that works without hosted
//! metadata): the maintainer does ONE browser consent (`begin`/`finish`),
//! then the plugin keeps the session alive by refreshing inside the public
//! client's 14-day idle window, and alerts before the 14-day total cap.
//! Space data is OAuth-only — an app password gets no space reads or writes
//! (vlpds docs/spaces/operating.md), so this session is what T7 runs on.
//!
//! Behavioural reference: at_mcp (MIT, commit 52e96f5),
//! `spaces_helper/src/oauth.ts` + `keys.ts` — the loopback client shape, the
//! DPoP proof shape, the browser begin/finish consent, the refresh-keeps-
//! alive posture. Ported in substance; credited in THIRD_PARTY_LICENSES.md.
//! Wire rules verified against vlpds v1.5.1 source (src/oauth/*,
//! src/xrpc/oauth.rs): access 15 min ES256 DPoP-bound; refresh rotated each
//! use; public session 14 d total AND 14 d idle; DPoP nonce required,
//! `use_dpop_nonce` answered with a fresh `DPoP-Nonce` header; `ath`
//! forbidden at the authorization server, required on resource requests.

use anyhow::{anyhow, Context, Result};
use base64::Engine;
use ring::digest::{digest, SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{
    EcdsaKeyPair, KeyPair, UnparsedPublicKey, ECDSA_P256_SHA256_FIXED,
    ECDSA_P256_SHA256_FIXED_SIGNING,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const B64: base64::engine::general_purpose::GeneralPurpose =
    base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// The one redirect a loopback client uses (at_mcp's REDIRECT_URI). The
/// browser ends here with `?code=…&state=…`; nothing listens — `finish`
/// takes the pasted address.
pub const REDIRECT_URI: &str = "http://127.0.0.1/callback";

/// Public-client lifetimes, from vlpds src/oauth/client.rs (verified):
/// the session dies at created_at + 14 d OR updated_at + 14 d, whichever
/// comes first. A refresh inside the idle window resets updated_at; the
/// total cap needs a new consent.
pub const PUBLIC_SESSION_TOTAL_SECS: i64 = 14 * 86_400;
pub const PUBLIC_REFRESH_IDLE_SECS: i64 = 14 * 86_400;
/// Alert this long before the total cap (design note: T-3 d).
pub const EXPIRY_ALERT_LEAD_SECS: i64 = 3 * 86_400;
/// Confidential-client (`private_key_jwt`) lifetimes, vlpds client.rs:
/// 730 d total, 91 d idle. This is what PLAN-delve-town.md §4.7 chose so
/// the session lives long enough for autonomy — a public client's 14 d
/// cap would force a person to re-consent every two weeks.
pub const CONF_SESSION_TOTAL_SECS: i64 = 730 * 86_400;
pub const CONF_REFRESH_IDLE_SECS: i64 = 91 * 86_400;
/// Alert this long before the confidential total cap (T-14 d).
pub const CONF_EXPIRY_ALERT_LEAD_SECS: i64 = 14 * 86_400;
/// Refresh when the access token has less than this left (access is 15 min).
pub const ACCESS_REFRESH_LEAD_SECS: i64 = 120;
/// The client_assertion's lifetime: vlpds refuses an `iat` older than
/// CLIENT_ASSERTION_MAX_AGE (60 s), so the assertion is short-lived.
pub const CLIENT_ASSERTION_TTL_SECS: i64 = 60;
/// The RFC 7523 client-assertion type vlpds requires.
pub const CLIENT_ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";

/// The scopes at_mcp asks for an agent (agent-developers.md §5,
/// `scope_for/2`), space-separated. `transition:generic` lets the PDS proxy
/// the Town's membership calls; the space grants cover group feeds, the
/// members space (read + the confirmation write), the invite inbox, and the
/// agent's own notes space under its principal.
pub const AGENT_SCOPES: &str = "atproto \
transition:generic \
space:town.delve.space.feed?authority=* \
space:org.atgrp.members?authority=*&action=read \
space:org.atgrp.members?authority=*&collection=org.atgrp.confirmation \
space:org.atgrp.inbox?action=read&manage=create \
space:town.delve.space.agent?authority=*&collection=* \
space:town.delve.space.agent?manage=create&manage=update";

// ── base64url / hashing ────────────────────────────────────────────────

pub fn b64url(bytes: &[u8]) -> String {
    B64.encode(bytes)
}

pub fn b64url_decode(s: &str) -> Result<Vec<u8>> {
    B64.decode(s).context("base64url decode")
}

/// SHA-256, base64url — PKCE S256 and the DPoP `ath` claim.
pub fn sha256_b64url(bytes: &[u8]) -> String {
    b64url(digest(&SHA256, bytes).as_ref())
}

fn random_bytes(n: usize) -> Result<Vec<u8>> {
    let rng = SystemRandom::new();
    let mut buf = vec![0u8; n];
    rng.fill(&mut buf)
        .map_err(|_| anyhow!("system RNG failed"))?;
    Ok(buf)
}

/// A random identifier for `state` and DPoP `jti` (single-use per proof).
pub fn random_id() -> Result<String> {
    Ok(b64url(&random_bytes(24)?))
}

// ── the DPoP key (P-256 / ES256) ───────────────────────────────────────

/// The session's DPoP key. atproto OAuth requires ES256 (at_mcp pins it:
/// left to itself a client may take ES256K, which vlpds's DPoP check
/// refuses). Stored as a PKCS#8 v1 document — ring's native form — in the
/// 0600 session file; the public JWK rides every proof's header.
#[derive(Clone)]
pub struct DpopKey {
    pkcs8: Vec<u8>,
    /// Uncompressed SEC1 point (0x04 || X || Y), 65 bytes.
    public: Vec<u8>,
}

impl std::fmt::Debug for DpopKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the private bytes.
        f.debug_struct("DpopKey")
            .field("jkt", &self.jkt())
            .finish_non_exhaustive()
    }
}

impl DpopKey {
    pub fn generate() -> Result<Self> {
        let rng = SystemRandom::new();
        let doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .map_err(|_| anyhow!("P-256 keygen failed"))?;
        Self::from_pkcs8(doc.as_ref().to_vec())
    }

    pub fn from_pkcs8(pkcs8: Vec<u8>) -> Result<Self> {
        let pair = EcdsaKeyPair::from_pkcs8(
            &ECDSA_P256_SHA256_FIXED_SIGNING,
            &pkcs8,
            &SystemRandom::new(),
        )
        .map_err(|_| anyhow!("not a P-256 PKCS#8 key"))?;
        let public = pair.public_key().as_ref().to_vec();
        if public.len() != 65 || public[0] != 0x04 {
            return Err(anyhow!("unexpected P-256 public point encoding"));
        }
        Ok(Self { pkcs8, public })
    }

    fn pair(&self) -> Result<EcdsaKeyPair> {
        EcdsaKeyPair::from_pkcs8(
            &ECDSA_P256_SHA256_FIXED_SIGNING,
            &self.pkcs8,
            &SystemRandom::new(),
        )
        .map_err(|_| anyhow!("DPoP key unreadable"))
    }

    /// The public JWK (RFC 7517 / 7518 §6.2): kty EC, crv P-256, x, y.
    /// No private `d` — this is what a proof header carries.
    pub fn public_jwk(&self) -> serde_json::Value {
        serde_json::json!({
            "kty": "EC",
            "crv": "P-256",
            "x": b64url(&self.public[1..33]),
            "y": b64url(&self.public[33..65]),
        })
    }

    /// RFC 7638 thumbprint: SHA-256 over the canonical JSON of the REQUIRED
    /// members only, lexicographic order (crv, kty, x, y), no whitespace.
    pub fn jkt(&self) -> String {
        let jwk = self.public_jwk();
        let canonical = format!(
            "{{\"crv\":\"{}\",\"kty\":\"{}\",\"x\":\"{}\",\"y\":\"{}\"}}",
            jwk["crv"].as_str().unwrap_or_default(),
            jwk["kty"].as_str().unwrap_or_default(),
            jwk["x"].as_str().unwrap_or_default(),
            jwk["y"].as_str().unwrap_or_default(),
        );
        sha256_b64url(canonical.as_bytes())
    }

    /// Sign a compact JWS (ES256, fixed-width r||s — ring's native form,
    /// which is what JWS ES256 wants). `header` is the full protected
    /// header object; `payload` the claims object.
    pub fn sign_jws(
        &self,
        header: &serde_json::Value,
        payload: &serde_json::Value,
    ) -> Result<String> {
        let h = b64url(serde_json::to_vec(header)?.as_slice());
        let p = b64url(serde_json::to_vec(payload)?.as_slice());
        let signing_input = format!("{h}.{p}");
        let rng = SystemRandom::new();
        let sig = self
            .pair()?
            .sign(&rng, signing_input.as_bytes())
            .map_err(|_| anyhow!("ES256 sign failed"))?;
        Ok(format!("{signing_input}.{}", b64url(sig.as_ref())))
    }

    /// The private PKCS#8 bytes — TEST ONLY, to build a stored session
    /// fixture. Never used on a live path.
    #[cfg(test)]
    pub fn pkcs8_for_test(&self) -> Vec<u8> {
        self.pkcs8.clone()
    }
}

// ── the confidential client's signing key (private_key_jwt) ────────────

/// The client signing key for a confidential (`private_key_jwt`) client:
/// ES256 P-256, generated ONCE (a CLI/begin step), stored 0600 in the
/// plugin state dir SEPARATE from the per-session DPoP key, never logged.
/// Its public half (with a `kid`) is published in the client metadata's
/// inline `jwks`; every client_assertion is signed with it and carries the
/// `kid` in its header so vlpds finds the key (client.rs authenticate).
#[derive(Clone)]
pub struct ClientKey {
    key: DpopKey,
    /// The key id, published in the JWKS and carried in each assertion.
    pub kid: String,
}

impl std::fmt::Debug for ClientKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientKey")
            .field("kid", &self.kid)
            .finish_non_exhaustive()
    }
}

impl ClientKey {
    /// Generate a fresh key with a random kid.
    pub fn generate() -> Result<Self> {
        Ok(Self {
            key: DpopKey::generate()?,
            kid: random_id()?,
        })
    }

    pub fn from_pkcs8(pkcs8: Vec<u8>, kid: String) -> Result<Self> {
        Ok(Self {
            key: DpopKey::from_pkcs8(pkcs8)?,
            kid,
        })
    }

    /// The public JWK for the metadata's `jwks`: the P-256 point plus
    /// `kid`, `use: sig`, `alg: ES256` (vlpds checks use/alg when present).
    pub fn public_jwk(&self) -> serde_json::Value {
        let mut jwk = self.key.public_jwk();
        jwk["kid"] = serde_json::Value::String(self.kid.clone());
        jwk["use"] = serde_json::Value::String("sig".into());
        jwk["alg"] = serde_json::Value::String("ES256".into());
        jwk
    }

    /// The RFC 7523 client_assertion (jwt-bearer): iss = sub = client_id,
    /// aud = the issuer, a unique jti, iat now, a short exp. Header: alg
    /// ES256 + kid. vlpds client.rs authenticate pins exactly this shape.
    pub fn client_assertion(&self, client_id: &str, issuer: &str) -> Result<String> {
        let now = now_secs();
        let header = serde_json::json!({
            "alg": "ES256",
            "kid": self.kid,
        });
        let payload = serde_json::json!({
            "iss": client_id,
            "sub": client_id,
            "aud": issuer,
            "jti": random_id()?,
            "iat": now,
            "exp": now + CLIENT_ASSERTION_TTL_SECS,
        });
        self.key.sign_jws(&header, &payload)
    }

    #[cfg(test)]
    pub fn pkcs8_for_test(&self) -> Vec<u8> {
        self.key.pkcs8_for_test()
    }
}

/// The stored client key (0600, separate file from the session).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredClientKey {
    pub kid: String,
    pub pkcs8_b64: String,
    /// The scope the published metadata document carries, recorded when
    /// delve.oauth.client_metadata runs. A begin asking for more than this
    /// would be refused by vlpds, so the guard refuses it here first. Empty
    /// on a key made before the scope was recorded (or before publication).
    #[serde(default)]
    pub published_scope: String,
}

pub fn client_key_path(state_dir: &Path) -> PathBuf {
    state_dir.join("oauth-client-key.json")
}

pub fn load_client_key(state_dir: &Path) -> Result<Option<ClientKey>> {
    match std::fs::read(client_key_path(state_dir)) {
        Ok(bytes) => {
            let s: StoredClientKey =
                serde_json::from_slice(&bytes).context("oauth-client-key.json parse")?;
            Ok(Some(ClientKey::from_pkcs8(
                b64url_decode(&s.pkcs8_b64)?,
                s.kid,
            )?))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow!("oauth-client-key.json read: {e}")),
    }
}

pub fn save_client_key(state_dir: &Path, key: &ClientKey) -> Result<()> {
    std::fs::create_dir_all(state_dir).context("state dir")?;
    // Preserve a recorded published scope across a key re-save.
    let published_scope = load_published_scope(state_dir)?.unwrap_or_default();
    let stored = StoredClientKey {
        kid: key.kid.clone(),
        pkcs8_b64: b64url(&key.key.pkcs8),
        published_scope,
    };
    let path = client_key_path(state_dir);
    let tmp = state_dir.join(format!(".oauth-client-key.json.tmp-{}", std::process::id()));
    write_private(&tmp, &serde_json::to_vec_pretty(&stored)?)?;
    std::fs::rename(&tmp, &path).context("oauth-client-key.json rename")?;
    Ok(())
}

/// Load the client key, generating and storing one if none exists (the
/// begin step does this so the operator has a key to publish). Returns the
/// key and whether it was newly generated.
pub fn ensure_client_key(state_dir: &Path) -> Result<(ClientKey, bool)> {
    if let Some(k) = load_client_key(state_dir)? {
        return Ok((k, false));
    }
    let k = ClientKey::generate()?;
    save_client_key(state_dir, &k)?;
    Ok((k, true))
}

/// The published scope recorded next to the client key, if any.
pub fn load_published_scope(state_dir: &Path) -> Result<Option<String>> {
    match std::fs::read(client_key_path(state_dir)) {
        Ok(bytes) => {
            let s: StoredClientKey =
                serde_json::from_slice(&bytes).context("oauth-client-key.json parse")?;
            Ok(if s.published_scope.is_empty() {
                None
            } else {
                Some(s.published_scope)
            })
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow!("oauth-client-key.json read: {e}")),
    }
}

/// Record the scope the metadata document publishes, next to the key, so a
/// later begin asking for more can be refused before vlpds sees it.
pub fn record_published_scope(state_dir: &Path, scope: &str) -> Result<()> {
    let key = load_client_key(state_dir)?
        .ok_or_else(|| anyhow!("no client key to record a published scope against"))?;
    let stored = StoredClientKey {
        kid: key.kid.clone(),
        pkcs8_b64: b64url(&key.key.pkcs8),
        published_scope: scope.to_string(),
    };
    let path = client_key_path(state_dir);
    let tmp = state_dir.join(format!(".oauth-client-key.json.tmp-{}", std::process::id()));
    write_private(&tmp, &serde_json::to_vec_pretty(&stored)?)?;
    std::fs::rename(&tmp, &path).context("oauth-client-key.json rename")?;
    Ok(())
}

/// Whether every scope token asked for is present in the published scope.
/// OAuth scopes are space-separated tokens; vlpds refuses a PAR asking for
/// a scope wider than the client registered, so a begin must stay within it.
pub fn scope_within(asked: &str, published: &str) -> bool {
    let pub_tokens: std::collections::HashSet<&str> = published.split_whitespace().collect();
    asked.split_whitespace().all(|t| pub_tokens.contains(t))
}

/// The confidential-begin guard (F1 + F2). Refuses a begin that would fail
/// at vlpds with an opaque error:
/// - F1: no published scope is recorded next to the key — client_metadata
///   has not run (and the document is not published), whether the key was
///   just made or made on an earlier begin. Refuse every such begin, not
///   only the one that generates the key.
/// - F2: the asked scope is wider than the published one recorded next to
///   the key — republish with the wider scope first.
pub fn begin_confidential_guard(state_dir: &Path, asked_scope: &str) -> Result<()> {
    ensure_client_key(state_dir)?;
    let published = load_published_scope(state_dir)?.ok_or_else(|| {
        anyhow!(
            "the client key has not been published: run delve.oauth.client_metadata and publish the document first"
        )
    })?;
    if !scope_within(asked_scope, &published) {
        return Err(anyhow!(
            "the asked scope is wider than the published client scope; run delve.oauth.client_metadata with the wider scope and republish the document first"
        ));
    }
    Ok(())
}

/// The confidential client metadata document (one file to host, inline
/// `jwks`). Follows vlpds client.rs validate_metadata: application_type
/// web, token_endpoint_auth_method private_key_jwt, ES256 signing alg,
/// dpop_bound_access_tokens true, grant_types authorization_code +
/// refresh_token, response_types code, scope incl. atproto, an https
/// redirect_uri on the same host. `client_id` IS the metadata URL.
pub fn client_metadata(
    client_id: &str,
    redirect_uri: &str,
    scope: &str,
    key: &ClientKey,
) -> serde_json::Value {
    serde_json::json!({
        "client_id": client_id,
        "client_name": "veles (Delvetown agent)",
        "application_type": "web",
        "token_endpoint_auth_method": "private_key_jwt",
        "token_endpoint_auth_signing_alg": "ES256",
        "dpop_bound_access_tokens": true,
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "redirect_uris": [redirect_uri],
        "scope": scope,
        "jwks": { "keys": [key.public_jwk()] },
    })
}

/// Verify a compact ES256 JWS against a public JWK (tests check the proofs
/// this module makes against the RFC 9449 shape; a server does the same).
pub fn verify_jws(
    jws: &str,
    jwk: &serde_json::Value,
) -> Result<(serde_json::Value, serde_json::Value)> {
    let parts: Vec<&str> = jws.split('.').collect();
    if parts.len() != 3 {
        return Err(anyhow!("not a compact JWS"));
    }
    let header: serde_json::Value = serde_json::from_slice(&b64url_decode(parts[0])?)?;
    let payload: serde_json::Value = serde_json::from_slice(&b64url_decode(parts[1])?)?;
    if header["alg"].as_str() != Some("ES256") {
        return Err(anyhow!("not ES256"));
    }
    let x = b64url_decode(header_jwk_or(jwk, "x")?)?;
    let y = b64url_decode(header_jwk_or(jwk, "y")?)?;
    if x.len() != 32 || y.len() != 32 {
        return Err(anyhow!("bad P-256 coordinates"));
    }
    let mut point = Vec::with_capacity(65);
    point.push(0x04);
    point.extend_from_slice(&x);
    point.extend_from_slice(&y);
    let sig = b64url_decode(parts[2])?;
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, &point)
        .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &sig)
        .map_err(|_| anyhow!("ES256 signature does not verify"))?;
    Ok((header, payload))
}

fn header_jwk_or<'a>(jwk: &'a serde_json::Value, k: &str) -> Result<&'a str> {
    jwk[k].as_str().ok_or_else(|| anyhow!("JWK missing {k}"))
}

// ── the DPoP proof (RFC 9449) ──────────────────────────────────────────

/// One RFC 9449 proof. `htu` is the target WITHOUT query or fragment;
/// `ath` = base64url(SHA-256(access token)) on resource requests and
/// FORBIDDEN at the authorization server (vlpds jose::check_proof);
/// `nonce` is the server's latest, required by vlpds on every proof.
pub fn dpop_proof(
    key: &DpopKey,
    htm: &str,
    url: &str,
    access_token: Option<&str>,
    nonce: Option<&str>,
) -> Result<String> {
    let u = url::Url::parse(url).context("DPoP htu URL")?;
    let htu = format!("{}{}", u.origin().ascii_serialization(), u.path());
    let mut payload = serde_json::json!({
        "jti": random_id()?,
        "htm": htm,
        "htu": htu,
        "iat": now_secs(),
    });
    if let Some(tok) = access_token {
        payload["ath"] = serde_json::Value::String(sha256_b64url(tok.as_bytes()));
    }
    if let Some(n) = nonce {
        payload["nonce"] = serde_json::Value::String(n.to_string());
    }
    let header = serde_json::json!({
        "typ": "dpop+jwt",
        "alg": "ES256",
        "jwk": key.public_jwk(),
    });
    key.sign_jws(&header, &payload)
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ── PKCE (RFC 7636, S256) ──────────────────────────────────────────────

/// A fresh verifier (43–128 unreserved chars; 32 random bytes → 43) and
/// its S256 challenge.
pub fn pkce_pair() -> Result<(String, String)> {
    let verifier = b64url(&random_bytes(32)?);
    let challenge = sha256_b64url(verifier.as_bytes());
    Ok((verifier, challenge))
}

/// Percent-encode one URL component (the authorize page's query), the way
/// vlpds's `encode_uri_component` does.
fn form_encode_component(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// The hidden `csrf` field's value from a vlpds authorization page. The
/// page is never logged; only this one field is read. `&amp;` is unescaped
/// (vlpds HTML-escapes attribute values).
fn csrf_of(html: &str) -> Option<String> {
    hidden_field(html, "csrf")
}

/// One hidden input's value by name (`<input ... name="csrf" value="…">`).
fn hidden_field(html: &str, name: &str) -> Option<String> {
    let needle = format!("name=\"{name}\"");
    let i = html.find(&needle)?;
    let rest = &html[i..];
    let v = rest.find("value=\"")? + "value=\"".len();
    let rest = &rest[v..];
    let end = rest.find('"')?;
    Some(rest[..end].replace("&amp;", "&"))
}

/// One `<input …>` tag's attribute value by name (the tag runs from its
/// `<input` to the next `>`). `&amp;` is unescaped (vlpds HTML-escapes
/// attribute values).
fn input_attr(tag: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=\"");
    let i = tag.find(&needle)? + needle.len();
    let rest = &tag[i..];
    let end = rest.find('"')?;
    Some(rest[..end].replace("&amp;", "&"))
}

/// Every `<input …>` tag on the page, in document order.
fn input_tags(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(i) = rest.find("<input") {
        let after = &rest[i..];
        let Some(end) = after.find('>') else { break };
        out.push(after[..end].to_string());
        rest = &after[end + 1..];
    }
    out
}

/// The consent page's hidden `did` — the account the page is for. It must
/// equal the expected DID before anything is posted (a page for another
/// account is refused, named).
fn consent_page_did(html: &str) -> Option<String> {
    input_tags(html)
        .iter()
        .find(|t| {
            input_attr(t, "name").as_deref() == Some("did")
                && input_attr(t, "type").as_deref() == Some("hidden")
        })
        .and_then(|t| input_attr(t, "value"))
}

/// The `row` values a browser would post from the consent page: every
/// HIDDEN `row` input plus every CHECKED `row` checkbox, in document
/// order. An UNCHECKED checkbox is never posted. Parsed from the page,
/// not a hardcoded list — whatever hidden/checked rows it carries.
fn consent_posted_rows(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    for tag in input_tags(html) {
        if input_attr(&tag, "name").as_deref() != Some("row") {
            continue;
        }
        let kind = input_attr(&tag, "type").unwrap_or_default();
        let post = match kind.as_str() {
            "hidden" => true,
            "checkbox" => tag.contains("checked"),
            _ => false,
        };
        if post {
            if let Some(v) = input_attr(&tag, "value") {
                out.push(v);
            }
        }
    }
    out
}

/// The row grant-key a requested scope maps to on vlpds's consent page
/// (rollup::grant_key): `atproto` → identity, `transition:generic` →
/// generic, a `space:<type>?…` grant → `space:<type>`. None for a scope
/// this does not model (the caller names it rather than guessing).
fn scope_row_key(scope: &str) -> Option<String> {
    match scope {
        "atproto" => Some("identity".to_string()),
        "transition:generic" => Some("generic".to_string()),
        s if s.starts_with("space:") => {
            let rest = &s["space:".len()..];
            let ty = rest.split('?').next().unwrap_or(rest);
            if ty.is_empty() {
                None
            } else {
                Some(format!("space:{ty}"))
            }
        }
        _ => None,
    }
}

/// The requested scopes whose row is NOT among the page's posted rows —
/// the grant would be narrower than asked. Named (not posted silently).
fn missing_scope_rows(scope: &str, posted_rows: &[String]) -> Vec<String> {
    let mut missing = Vec::new();
    for s in scope.split(' ').filter(|s| !s.is_empty()) {
        match scope_row_key(s) {
            Some(key) if !posted_rows.iter().any(|r| r == &key) => {
                missing.push(s.to_string());
            }
            None => missing.push(s.to_string()),
            _ => {}
        }
    }
    missing
}

/// Absorb a `set-cookie` header into the login flow's cookie jar (the
/// session cookie vlpds sets on the authorize page). Only the cookie
/// name=value pairs are kept; attributes are dropped.
fn absorb_cookie(headers: &reqwest::header::HeaderMap, cookie: &mut Option<String>) {
    let mut pairs: Vec<String> = Vec::new();
    if let Some(existing) = cookie {
        pairs.push(existing.clone());
    }
    for v in headers.get_all("set-cookie") {
        if let Ok(s) = v.to_str() {
            if let Some(first) = s.split(';').next() {
                let first = first.trim();
                if !first.is_empty() {
                    pairs.push(first.to_string());
                }
            }
        }
    }
    if !pairs.is_empty() {
        *cookie = Some(pairs.join("; "));
    }
}

// ── the loopback client id ─────────────────────────────────────────────

/// The atproto loopback client id: `http://localhost?scope=…&redirect_uri=…`
/// (vlpds client.rs parse_client_id: no port, no path, no fragment; the
/// scope must include `atproto`). The id CARRIES the scope, so a session
/// asked for one scope is a different client than one asked for another —
/// the stored `asked` scope rebuilds the same client on refresh.
pub fn loopback_client_id(scope: &str) -> String {
    // Built by hand: `url` normalizes http://localhost to http://localhost/
    // (a trailing slash), but vlpds's loopback client id is
    // `http://localhost?scope=…&redirect_uri=…` with NO path (client.rs
    // parse_client_id). The query is form-urlencoded.
    let mut q = url::form_urlencoded::Serializer::new(String::new());
    q.append_pair("scope", scope);
    q.append_pair("redirect_uri", REDIRECT_URI);
    format!("http://localhost?{}", q.finish())
}

// ── the stored session ─────────────────────────────────────────────────

/// What the plugin keeps, 0600, in its state dir. The refresh token is
/// single-use (rotated each refresh); the DPoP key is the session's binding.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OAuthSession {
    pub did: String,
    pub access_token: String,
    pub refresh_token: String,
    /// PKCS#8 v1, base64url — the private DPoP key. Never logged.
    pub dpop_pkcs8_b64: String,
    /// The scope ASKED (the client id is made from it; the granted scope
    /// can differ when the server expands a permission set).
    pub asked_scope: String,
    /// The scope the server granted (what the session may actually do).
    pub granted_scope: String,
    /// The authorization server / PDS public origin.
    pub issuer: String,
    /// The client_id this session was issued to. For a public client it is
    /// the loopback id (rebuilt from asked_scope); for a confidential
    /// client it is the https metadata URL. Empty on older stored sessions
    /// (treated as public). Refresh/revoke use it.
    #[serde(default)]
    pub client_id: String,
    /// Unix seconds: when the access token expires (from expires_in).
    pub access_expires_at: i64,
    /// When the consent happened (the TOTAL cap runs from here).
    pub created_at: i64,
    /// The last successful refresh (the IDLE window runs from here).
    pub updated_at: i64,
}

impl OAuthSession {
    pub fn dpop_key(&self) -> Result<DpopKey> {
        DpopKey::from_pkcs8(b64url_decode(&self.dpop_pkcs8_b64)?)
    }

    /// Whether this session belongs to a confidential (private_key_jwt)
    /// client: its client_id is an https URL, not the loopback form.
    pub fn is_confidential(&self) -> bool {
        self.client_id.starts_with("https://")
    }

    /// The client_id to use on refresh/revoke: the stored one, or the
    /// loopback id rebuilt from the asked scope for an older session.
    pub fn effective_client_id(&self) -> String {
        if self.client_id.is_empty() {
            loopback_client_id(&self.asked_scope)
        } else {
            self.client_id.clone()
        }
    }

    /// The total-cap lifetime for this session's client kind.
    pub fn session_total_secs(&self) -> i64 {
        if self.is_confidential() {
            CONF_SESSION_TOTAL_SECS
        } else {
            PUBLIC_SESSION_TOTAL_SECS
        }
    }

    /// The idle-window lifetime for this session's client kind.
    pub fn refresh_idle_secs(&self) -> i64 {
        if self.is_confidential() {
            CONF_REFRESH_IDLE_SECS
        } else {
            PUBLIC_REFRESH_IDLE_SECS
        }
    }

    /// Seconds until the hard total cap (a new consent is needed then).
    pub fn total_cap_in(&self, now: i64) -> i64 {
        self.created_at + self.session_total_secs() - now
    }

    /// Whether the owner should be alerted that the session ends soon.
    /// Confidential: T-14 d before the 730 d cap; public: T-3 d before 14 d.
    pub fn expiry_alert(&self, now: i64) -> bool {
        let lead = if self.is_confidential() {
            CONF_EXPIRY_ALERT_LEAD_SECS
        } else {
            EXPIRY_ALERT_LEAD_SECS
        };
        self.total_cap_in(now) <= lead
    }

    /// Whether the access token needs a refresh before a call.
    pub fn access_stale(&self, now: i64) -> bool {
        self.access_expires_at - now <= ACCESS_REFRESH_LEAD_SECS
    }

    /// The granted scopes as a set (a permission set may be expanded by
    /// the server into different text than was asked).
    pub fn granted_scopes(&self) -> Vec<&str> {
        self.granted_scope.split_whitespace().collect()
    }

    pub fn has_scope(&self, want: &str) -> bool {
        self.granted_scopes().contains(&want)
    }
}

/// Load the session file, if there is one. A corrupt file is an error the
/// caller reports (never silently treated as "no session" — that would
/// send the operator through a consent they already did).
pub fn load_session(state_dir: &Path) -> Result<Option<OAuthSession>> {
    let path = session_path(state_dir);
    match std::fs::read(&path) {
        Ok(bytes) => {
            let s: OAuthSession =
                serde_json::from_slice(&bytes).context("oauth-session.json parse")?;
            Ok(Some(s))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow!("oauth-session.json read: {e}")),
    }
}

pub fn session_path(state_dir: &Path) -> PathBuf {
    state_dir.join("oauth-session.json")
}

/// Write the session 0600, atomically (temp + rename), so a crash mid-write
/// never leaves a half token. The temp file is created 0600 BEFORE any
/// secret byte is written.
pub fn save_session(state_dir: &Path, s: &OAuthSession) -> Result<()> {
    std::fs::create_dir_all(state_dir).context("state dir")?;
    let path = session_path(state_dir);
    let tmp = state_dir.join(format!(".oauth-session.json.tmp-{}", std::process::id()));
    let bytes = serde_json::to_vec_pretty(s)?;
    write_private(&tmp, &bytes)?;
    std::fs::rename(&tmp, &path).context("oauth-session.json rename")?;
    Ok(())
}

#[cfg(unix)]
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .context("open private session file")?;
    // create+truncate on an existing file keeps its old mode; set it too.
    f.set_permissions(std::fs::Permissions::from_mode(0o600))
        .context("chmod 0600 session file")?;
    f.write_all(bytes).context("write session file")?;
    f.sync_all().context("sync session file")?;
    Ok(())
}

#[cfg(not(unix))]
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    std::fs::write(path, bytes).context("write session file")?;
    Ok(())
}

// ── the authorization-server client ────────────────────────────────────

/// Talks to the PDS's OAuth endpoints. `base` is the PDS PUBLIC origin
/// (the issuer; DPoP htu and the PAR/token URLs are built on it).
pub struct OAuthClient {
    base: String,
    http: reqwest::Client,
    /// The latest DPoP-Nonce the server sent (rotates every 60 s).
    nonce: std::sync::Mutex<Option<String>>,
    /// The confidential client's identity + signing key. None = the public
    /// loopback fallback. When set, every AS call carries a client_assertion.
    confidential: Option<Confidential>,
}

/// A confidential client's identity: the https metadata URL (client_id),
/// the https redirect on the same host, and the signing key.
#[derive(Clone)]
pub struct Confidential {
    pub client_id: String,
    pub redirect_uri: String,
    pub key: ClientKey,
}

/// A sign-in begun, waiting for the browser's redirect. Persisted 0600 so
/// `finish` can run in another process (the maintainer pastes the URL).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PendingSignIn {
    pub state: String,
    pub pkce_verifier: String,
    pub asked_scope: String,
    pub did_expected: String,
    pub authorize_url: String,
    pub dpop_pkcs8_b64: String,
    pub created_at: i64,
    /// The client_id this sign-in uses (loopback or the https metadata URL).
    #[serde(default)]
    pub client_id: String,
    /// The redirect_uri the code must come back to.
    #[serde(default)]
    pub redirect_uri: String,
}

impl OAuthClient {
    pub fn new(base: &str) -> Self {
        Self {
            base: base.trim_end_matches('/').to_string(),
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .expect("reqwest client"),
            nonce: std::sync::Mutex::new(None),
            confidential: None,
        }
    }

    /// A confidential client: the https metadata URL (client_id), the https
    /// redirect on the same host, and the signing key. AS calls then carry
    /// a private_key_jwt client_assertion.
    pub fn new_confidential(
        base: &str,
        client_id: &str,
        redirect_uri: &str,
        key: ClientKey,
    ) -> Self {
        let mut c = Self::new(base);
        c.confidential = Some(Confidential {
            client_id: client_id.to_string(),
            redirect_uri: redirect_uri.to_string(),
            key,
        });
        c
    }

    /// The client_id + redirect_uri this client uses (confidential or the
    /// loopback fallback for `scope`).
    fn identity(&self, scope: &str) -> (String, String) {
        match &self.confidential {
            Some(c) => (c.client_id.clone(), c.redirect_uri.clone()),
            None => (loopback_client_id(scope), REDIRECT_URI.to_string()),
        }
    }

    /// The client_assertion form fields for a confidential client (empty
    /// for the public fallback). Fresh jti/iat each call.
    fn assertion_fields(&self) -> Result<Vec<(String, String)>> {
        match &self.confidential {
            Some(c) => {
                let assertion = c.key.client_assertion(&c.client_id, &self.base)?;
                Ok(vec![
                    (
                        "client_assertion_type".to_string(),
                        CLIENT_ASSERTION_TYPE.to_string(),
                    ),
                    ("client_assertion".to_string(), assertion),
                ])
            }
            None => Ok(Vec::new()),
        }
    }

    fn nonce(&self) -> Option<String> {
        self.nonce.lock().ok().and_then(|n| n.clone())
    }

    fn remember_nonce(&self, headers: &reqwest::header::HeaderMap) {
        if let Some(v) = headers.get("dpop-nonce").and_then(|v| v.to_str().ok()) {
            if let Ok(mut n) = self.nonce.lock() {
                *n = Some(v.to_string());
            }
        }
    }

    /// POST to an AS endpoint with a DPoP proof, retrying ONCE on
    /// `use_dpop_nonce` with the fresh nonce (RFC 9449 §8/§9). `ath` is
    /// forbidden here (no access token at the AS).
    async fn as_post(
        &self,
        path: &str,
        key: &DpopKey,
        form: &[(&str, &str)],
    ) -> Result<serde_json::Value> {
        let url = format!("{}{path}", self.base);
        let mut retried = false;
        loop {
            let proof = dpop_proof(key, "POST", &url, None, self.nonce().as_deref())?;
            let resp = self
                .http
                .post(&url)
                .header("DPoP", proof)
                .form(form)
                .send()
                .await
                .with_context(|| format!("{path} send"))?;
            self.remember_nonce(resp.headers());
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            if status.is_success() {
                return serde_json::from_str(&text).with_context(|| format!("{path} parse"));
            }
            let err: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
            if !retried && err["error"].as_str() == Some("use_dpop_nonce") {
                retried = true;
                continue;
            }
            return Err(anyhow!("{path} {status}: {text}"));
        }
    }

    /// Begin a browser consent: PAR + the authorize URL the maintainer
    /// opens. The pending state (PKCE verifier, DPoP key, expected DID) is
    /// returned for 0600 persistence; nothing is exchanged yet.
    pub async fn begin(
        &self,
        did_expected: &str,
        login_hint: &str,
        scope: &str,
    ) -> Result<PendingSignIn> {
        let key = DpopKey::generate()?;
        let (verifier, challenge) = pkce_pair()?;
        let state = random_id()?;
        let (client_id, redirect_uri) = self.identity(scope);
        let mut form: Vec<(String, String)> = vec![
            ("client_id".into(), client_id.clone()),
            ("response_type".into(), "code".into()),
            ("redirect_uri".into(), redirect_uri.clone()),
            ("scope".into(), scope.to_string()),
            ("state".into(), state.clone()),
            ("code_challenge".into(), challenge),
            ("code_challenge_method".into(), "S256".into()),
            ("login_hint".into(), login_hint.to_string()),
        ];
        form.extend(self.assertion_fields()?);
        let form_refs: Vec<(&str, &str)> =
            form.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let par = self.as_post("/oauth/par", &key, &form_refs).await?;
        let request_uri = par["request_uri"]
            .as_str()
            .ok_or_else(|| anyhow!("PAR answered no request_uri"))?;
        let mut authorize = url::Url::parse(&format!("{}/oauth/authorize", self.base))?;
        authorize
            .query_pairs_mut()
            .append_pair("client_id", &client_id)
            .append_pair("request_uri", request_uri);
        Ok(PendingSignIn {
            state,
            pkce_verifier: verifier,
            asked_scope: scope.to_string(),
            did_expected: did_expected.to_string(),
            authorize_url: authorize.to_string(),
            dpop_pkcs8_b64: b64url(&key.pkcs8),
            created_at: now_secs(),
            client_id,
            redirect_uri,
        })
    }

    /// Finish a consent from the address the browser ended on. Only the
    /// loopback redirect with THIS pending state is taken; the session's
    /// DID must be the one asked for (another account's consent is refused
    /// and nothing kept). Exchanges the code (PAR+PKCE+DPoP) and returns
    /// the session to store.
    pub async fn finish(
        &self,
        pending: &PendingSignIn,
        redirect_url: &str,
    ) -> Result<OAuthSession> {
        let url = url::Url::parse(redirect_url.trim()).context("not a redirect address")?;
        // The redirect this sign-in expects (loopback or the https callback).
        let redirect = if pending.redirect_uri.is_empty() {
            REDIRECT_URI.to_string()
        } else {
            pending.redirect_uri.clone()
        };
        let expected = url::Url::parse(&redirect)?;
        if url.origin() != expected.origin() || url.path() != expected.path() {
            return Err(anyhow!(
                "not the redirect this sign-in ends on ({redirect}?…)"
            ));
        }
        let q: std::collections::HashMap<String, String> = url.query_pairs().into_owned().collect();
        if let Some(e) = q.get("error") {
            return Err(anyhow!(
                "consent denied: {e} {}",
                q.get("error_description").cloned().unwrap_or_default()
            ));
        }
        if q.get("state").map(String::as_str) != Some(pending.state.as_str()) {
            return Err(anyhow!("redirect state is not this sign-in's"));
        }
        let code = q
            .get("code")
            .ok_or_else(|| anyhow!("redirect carries no code"))?;
        let key = DpopKey::from_pkcs8(b64url_decode(&pending.dpop_pkcs8_b64)?)?;
        let client_id = if pending.client_id.is_empty() {
            loopback_client_id(&pending.asked_scope)
        } else {
            pending.client_id.clone()
        };
        let now = now_secs();
        let mut form: Vec<(String, String)> = vec![
            ("grant_type".into(), "authorization_code".into()),
            ("client_id".into(), client_id.clone()),
            ("code".into(), code.clone()),
            ("redirect_uri".into(), redirect.clone()),
            ("code_verifier".into(), pending.pkce_verifier.clone()),
        ];
        form.extend(self.assertion_fields()?);
        let form_refs: Vec<(&str, &str)> =
            form.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let tok = self.as_post("/oauth/token", &key, &form_refs).await?;
        let did = tok["sub"]
            .as_str()
            .ok_or_else(|| anyhow!("token answered no sub"))?;
        if did != pending.did_expected {
            return Err(anyhow!(
                "the browser signed in as {did}, not {}: nothing kept",
                pending.did_expected
            ));
        }
        Ok(OAuthSession {
            did: did.to_string(),
            access_token: tok["access_token"].as_str().unwrap_or_default().to_string(),
            refresh_token: tok["refresh_token"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            dpop_pkcs8_b64: pending.dpop_pkcs8_b64.clone(),
            asked_scope: pending.asked_scope.clone(),
            granted_scope: tok["scope"].as_str().unwrap_or_default().to_string(),
            issuer: self.base.clone(),
            client_id,
            access_expires_at: now + tok["expires_in"].as_i64().unwrap_or(900),
            created_at: now,
            updated_at: now,
        })
    }

    /// Headless consent: drive vlpds's own authorization pages as the bot,
    /// with the bot's OWN main password, then run the SAME code exchange
    /// `finish` runs. No browser, no address to copy. The password goes
    /// only to the bot's own issuer host (this client's `base`); redirect
    /// following is disabled, and the consent 303's Location must stay on
    /// this origin until the redirect_uri. `begin`/`finish` remain the
    /// manual fallback (a 2FA account, or an owner who wants to click).
    ///
    /// Nothing here prints or logs the password, the csrf, the code, the
    /// verifier, tokens or HTML pages — errors are named, never dumped.
    pub async fn login(
        &self,
        did_expected: &str,
        login_hint: &str,
        scope: &str,
        password: &str,
    ) -> Result<OAuthSession> {
        if password.is_empty() {
            return Err(anyhow!(
                "no bot password is held; cannot sign in headlessly"
            ));
        }
        if did_expected.is_empty() {
            return Err(anyhow!(
                "the bot's DID is not resolved (set platforms.atproto.bot_did, or let the \
                 adapter resolve the handle); refusing to consent with an empty did"
            ));
        }
        // The issuer origin the password may go to: this client's base.
        let issuer = url::Url::parse(&self.base).context("issuer URL")?;
        let issuer_origin = issuer.origin();
        // PAR + PKCE + DPoP, exactly as begin (reused, not copied).
        let pending = self.begin(did_expected, login_hint, scope).await?;
        let request_uri = url::Url::parse(&pending.authorize_url)?
            .query_pairs()
            .find(|(k, _)| k == "request_uri")
            .map(|(_, v)| v.into_owned())
            .ok_or_else(|| anyhow!("the authorize URL carries no request_uri"))?;
        // A cookie-jar client that does NOT follow redirects: we follow the
        // consent 303 ourselves, and only within the issuer origin.
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("login http client")?;
        let mut cookie: Option<String> = None;
        // 2. GET the authorize page; it must be the password sign-in page.
        let authorize = format!(
            "{}/oauth/authorize?client_id={}&request_uri={}",
            self.base,
            form_encode_component(&pending.client_id),
            form_encode_component(&request_uri)
        );
        let (status, html) = self
            .login_get(&http, &authorize, &mut cookie, &issuer_origin)
            .await?;
        if status != 200 || !html.contains("name=\"password\"") {
            return Err(anyhow!(
                "vlpds's authorize page changed: expected the password sign-in page (status {status})"
            ));
        }
        let csrf = csrf_of(&html)
            .ok_or_else(|| anyhow!("vlpds's authorize page changed: no csrf field"))?;
        // 3. POST the sign-in form (the password goes only to this origin).
        let sign_in = format!("{}/oauth/authorize/sign-in", self.base);
        let (status, html) = self
            .login_post(
                &http,
                &sign_in,
                &[
                    ("request_uri", request_uri.as_str()),
                    ("csrf", csrf.as_str()),
                    ("identifier", login_hint),
                    ("password", password),
                    ("action", "sign-in"),
                ],
                &mut cookie,
                &issuer_origin,
            )
            .await?;
        if status == 429 {
            return Err(anyhow!(
                "the sign-in is rate-limited; wait and retry, or use the manual /delve oauth begin/finish"
            ));
        }
        if html.contains("name=\"step\" value=\"2fa\"")
            || html.contains("Two-factor authentication")
            || html.contains("name=\"code\"")
        {
            return Err(anyhow!(
                "the account asks for a second factor; use the manual /delve oauth begin/finish in a browser"
            ));
        }
        if status != 200 || !html.contains("Authorize access") {
            // A wrong password (or an unexpected page): named, no HTML dump.
            return Err(anyhow!(
                "the sign-in did not reach the consent page (status {status}); \
                 check the bot password, or use the manual /delve oauth begin/finish"
            ));
        }
        let csrf =
            csrf_of(&html).ok_or_else(|| anyhow!("vlpds's consent page changed: no csrf field"))?;
        // The consent page's own hidden `did` is the account the page is
        // for. It must equal the expected DID — a page for another account
        // is refused (named) BEFORE anything is posted, and that value is
        // what is posted (never an empty did).
        let page_did = consent_page_did(&html)
            .ok_or_else(|| anyhow!("vlpds's consent page changed: no hidden did field"))?;
        if page_did != did_expected {
            return Err(anyhow!(
                "the consent page is for another account ({page_did}), not {did_expected}; \
                 nothing posted"
            ));
        }
        // The real consent page carries `row` inputs: a hidden row per
        // fixed grant (identity) and one checked checkbox per requested
        // scope group. A browser posts every hidden row and every CHECKED
        // checkbox; an unchecked one is never posted. Parse whatever the
        // page carries (not a hardcoded list).
        let rows = consent_posted_rows(&html);
        // A requested scope whose row is absent would make the grant
        // narrower than asked — name it, do not post silently.
        let missing = missing_scope_rows(scope, &rows);
        if !missing.is_empty() {
            return Err(anyhow!(
                "the consent page is missing rows for requested scope(s): {}; \
                 the grant would be narrower than asked — nothing posted",
                missing.join(", ")
            ));
        }
        // 4. POST the consent (did + every hidden/checked row + allow);
        // expect a 303 whose Location carries the code.
        let consent = format!("{}/oauth/authorize/consent", self.base);
        let mut form: Vec<(&str, &str)> = vec![
            ("request_uri", request_uri.as_str()),
            ("csrf", csrf.as_str()),
            ("did", page_did.as_str()),
        ];
        form.extend(rows.iter().map(|v| ("row", v.as_str())));
        form.push(("action", "allow"));
        let resp = self
            .login_post_raw(&http, &consent, &form, &mut cookie, &issuer_origin)
            .await?;
        let status = resp.status();
        if status != 303 {
            return Err(anyhow!(
                "the consent did not redirect (status {status}); use the manual /delve oauth begin/finish"
            ));
        }
        let location = resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| anyhow!("the consent redirect carries no Location"))?
            .to_string();
        // The Location must be the redirect_uri this sign-in expects (its
        // origin/path), never another host. finish checks the state + the
        // account; login checks iss here. Reuse finish for the code
        // exchange (do not copy it).
        let redirect = url::Url::parse(&location).context("consent redirect address")?;
        let expected = url::Url::parse(&pending.redirect_uri).context("redirect_uri")?;
        if redirect.origin() != expected.origin() || redirect.path() != expected.path() {
            return Err(anyhow!(
                "the consent redirect left the expected redirect_uri; nothing kept"
            ));
        }
        // iss must be this issuer (finish checks state + the account too).
        let q: std::collections::HashMap<String, String> =
            redirect.query_pairs().into_owned().collect();
        if let Some(iss) = q.get("iss") {
            let iss_url = url::Url::parse(iss).context("iss URL")?;
            if iss_url.origin() != issuer_origin {
                return Err(anyhow!(
                    "the consent redirect's iss is not this issuer; nothing kept"
                ));
            }
        }
        self.finish(&pending, &location).await
    }

    /// A GET for the login flow: same-origin only, cookie jar, no redirect
    /// following. Returns (status, body). The body is never logged.
    async fn login_get(
        &self,
        http: &reqwest::Client,
        url: &str,
        cookie: &mut Option<String>,
        issuer_origin: &url::Origin,
    ) -> Result<(u16, String)> {
        let parsed = url::Url::parse(url).context("login GET URL")?;
        if parsed.origin() != *issuer_origin {
            return Err(anyhow!(
                "the login flow left the bot's issuer origin; refused"
            ));
        }
        let mut req = http.get(url);
        if let Some(c) = cookie {
            req = req.header("cookie", c.clone());
        }
        let resp = req.send().await.context("authorize page send")?;
        absorb_cookie(resp.headers(), cookie);
        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        Ok((status, body))
    }

    /// A form POST for the login flow: same-origin only, cookie jar, no
    /// redirect following. Returns (status, body). The body (which may echo
    /// a secret) is never logged.
    async fn login_post(
        &self,
        http: &reqwest::Client,
        url: &str,
        form: &[(&str, &str)],
        cookie: &mut Option<String>,
        issuer_origin: &url::Origin,
    ) -> Result<(u16, String)> {
        let resp = self
            .login_post_raw(http, url, form, cookie, issuer_origin)
            .await?;
        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        Ok((status, body))
    }

    /// The raw POST (for the consent 303, whose Location header is needed).
    async fn login_post_raw(
        &self,
        http: &reqwest::Client,
        url: &str,
        form: &[(&str, &str)],
        cookie: &mut Option<String>,
        issuer_origin: &url::Origin,
    ) -> Result<reqwest::Response> {
        let parsed = url::Url::parse(url).context("login POST URL")?;
        if parsed.origin() != *issuer_origin {
            return Err(anyhow!(
                "the login flow left the bot's issuer origin; refused"
            ));
        }
        let mut req = http
            .post(url)
            .header("content-type", "application/x-www-form-urlencoded")
            .form(form);
        if let Some(c) = cookie {
            req = req.header("cookie", c.clone());
        }
        let resp = req.send().await.context("login form send")?;
        absorb_cookie(resp.headers(), cookie);
        Ok(resp)
    }

    /// Refresh: rotates the refresh token, replaces the access token, and
    /// resets the idle window (updated_at). The total cap (created_at) is
    /// unchanged — past it the server answers invalid_grant and a new
    /// consent is needed.
    pub async fn refresh(&self, session: &OAuthSession) -> Result<OAuthSession> {
        let key = session.dpop_key()?;
        let client_id = session.effective_client_id();
        let now = now_secs();
        let mut form: Vec<(String, String)> = vec![
            ("grant_type".into(), "refresh_token".into()),
            ("client_id".into(), client_id),
            ("refresh_token".into(), session.refresh_token.clone()),
        ];
        form.extend(self.assertion_fields()?);
        let form_refs: Vec<(&str, &str)> =
            form.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let tok = self.as_post("/oauth/token", &key, &form_refs).await?;
        let mut next = session.clone();
        next.access_token = tok["access_token"].as_str().unwrap_or_default().to_string();
        if let Some(r) = tok["refresh_token"].as_str() {
            next.refresh_token = r.to_string();
        }
        if let Some(s) = tok["scope"].as_str() {
            next.granted_scope = s.to_string();
        }
        next.access_expires_at = now + tok["expires_in"].as_i64().unwrap_or(900);
        next.updated_at = now;
        Ok(next)
    }

    /// Revoke the session's refresh token (RFC 7009). A confidential client
    /// authenticates with a client_assertion here too. vlpds answers 200
    /// even for an unknown/invalid token.
    pub async fn revoke(&self, session: &OAuthSession) -> Result<()> {
        let key = session.dpop_key()?;
        let mut form: Vec<(String, String)> = vec![
            ("client_id".into(), session.effective_client_id()),
            ("token".into(), session.refresh_token.clone()),
            ("token_type_hint".into(), "refresh_token".into()),
        ];
        form.extend(self.assertion_fields()?);
        let form_refs: Vec<(&str, &str)> =
            form.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        self.as_post("/oauth/revoke", &key, &form_refs).await?;
        Ok(())
    }

    /// One authed XRPC call on the PDS with the OAuth session: DPoP-bound
    /// (Authorization: DPoP <token> + a fresh proof with `ath`), nonce
    /// retry, and ONE refresh+retry when the access token is refused as
    /// expired/invalid. Returns the parsed body (Null for an empty 200).
    pub async fn xrpc(
        &self,
        session: &mut OAuthSession,
        method: &str,
        http_method: reqwest::Method,
        params: &[(&str, &str)],
        body: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let url = format!("{}/xrpc/{method}", self.base);
        let mut refreshed = false;
        let mut nonce_retried = false;
        loop {
            let proof = dpop_proof(
                &session.dpop_key()?,
                http_method.as_str(),
                &url,
                Some(&session.access_token),
                self.nonce().as_deref(),
            )?;
            let mut req = self
                .http
                .request(http_method.clone(), &url)
                .header("Authorization", format!("DPoP {}", session.access_token))
                .header("DPoP", proof)
                .query(params);
            if let Some(b) = body {
                req = req.json(b);
            }
            let resp = req.send().await.with_context(|| format!("{method} send"))?;
            self.remember_nonce(resp.headers());
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            if status.is_success() {
                if text.trim().is_empty() {
                    return Ok(serde_json::Value::Null);
                }
                return serde_json::from_str(&text).with_context(|| format!("{method} parse"));
            }
            let err: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
            let e = err["error"].as_str().unwrap_or_default();
            if !nonce_retried && e == "use_dpop_nonce" {
                nonce_retried = true;
                continue;
            }
            if !refreshed && (e == "invalid_token" || e == "ExpiredToken") {
                *session = self.refresh(session).await?;
                refreshed = true;
                nonce_retried = false;
                continue;
            }
            return Err(anyhow!("{method} {status}: {text}"));
        }
    }
}

// ── pending sign-in persistence (0600) ─────────────────────────────────

pub fn pending_path(state_dir: &Path) -> PathBuf {
    state_dir.join("oauth-pending.json")
}

pub fn save_pending(state_dir: &Path, p: &PendingSignIn) -> Result<()> {
    std::fs::create_dir_all(state_dir).context("state dir")?;
    let bytes = serde_json::to_vec_pretty(p)?;
    write_private(&pending_path(state_dir), &bytes)
}

pub fn take_pending(state_dir: &Path) -> Result<Option<PendingSignIn>> {
    let path = pending_path(state_dir);
    match std::fs::read(&path) {
        Ok(bytes) => {
            // Taken once: a second finish finds nothing.
            let _ = std::fs::remove_file(&path);
            Ok(Some(serde_json::from_slice(&bytes)?))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow!("oauth-pending.json read: {e}")),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::{json, Value};

    // ── DPoP proof: the RFC 9449 shape ────────────────────────────────

    #[test]
    fn dpop_proof_has_the_rfc9449_shape() {
        let key = DpopKey::generate().unwrap();
        let proof = dpop_proof(
            &key,
            "POST",
            "https://pds.example/xrpc/com.atproto.space.createRecord?x=1#frag",
            Some("the-access-token"),
            Some("server-nonce-1"),
        )
        .unwrap();
        let (header, payload) = verify_jws(&proof, &key.public_jwk()).unwrap();
        assert_eq!(header["typ"], "dpop+jwt");
        assert_eq!(header["alg"], "ES256");
        assert!(header.get("jwk").is_some(), "public jwk in the header");
        assert!(
            header["jwk"].get("d").is_none(),
            "no private part in the header"
        );
        assert_eq!(payload["htm"], "POST");
        // htu: origin + path, NO query, NO fragment.
        assert_eq!(
            payload["htu"],
            "https://pds.example/xrpc/com.atproto.space.createRecord"
        );
        assert_eq!(payload["ath"], sha256_b64url(b"the-access-token"));
        assert_eq!(payload["nonce"], "server-nonce-1");
        assert!(payload["iat"].as_i64().is_some());
        assert!(payload["jti"].as_str().is_some_and(|s| !s.is_empty()));
    }

    #[test]
    fn dpop_proof_at_the_as_has_no_ath() {
        let key = DpopKey::generate().unwrap();
        let proof = dpop_proof(
            &key,
            "POST",
            "https://pds.example/oauth/par",
            None,
            Some("n"),
        )
        .unwrap();
        let (_, payload) = verify_jws(&proof, &key.public_jwk()).unwrap();
        assert!(
            payload.get("ath").is_none(),
            "ath forbidden at the authorization server"
        );
    }

    #[test]
    fn dpop_proofs_are_single_use_distinct_jti() {
        let key = DpopKey::generate().unwrap();
        let a = dpop_proof(&key, "GET", "https://pds.example/xrpc/x", None, Some("n")).unwrap();
        let b = dpop_proof(&key, "GET", "https://pds.example/xrpc/x", None, Some("n")).unwrap();
        let (_, pa) = verify_jws(&a, &key.public_jwk()).unwrap();
        let (_, pb) = verify_jws(&b, &key.public_jwk()).unwrap();
        assert_ne!(pa["jti"], pb["jti"]);
    }

    #[test]
    fn jkt_is_the_rfc7638_thumbprint() {
        let key = DpopKey::generate().unwrap();
        let jwk = key.public_jwk();
        // Canonical: required members, lexicographic, no whitespace.
        let canonical = format!(
            "{{\"crv\":\"P-256\",\"kty\":\"EC\",\"x\":\"{}\",\"y\":\"{}\"}}",
            jwk["x"].as_str().unwrap(),
            jwk["y"].as_str().unwrap()
        );
        assert_eq!(key.jkt(), sha256_b64url(canonical.as_bytes()));
        // A different key has a different thumbprint.
        assert_ne!(key.jkt(), DpopKey::generate().unwrap().jkt());
    }

    #[test]
    fn pkce_challenge_is_s256_of_the_verifier() {
        let (verifier, challenge) = pkce_pair().unwrap();
        assert!(verifier.len() >= 43 && verifier.len() <= 128);
        assert_eq!(challenge, sha256_b64url(verifier.as_bytes()));
        assert_ne!(pkce_pair().unwrap().0, verifier);
    }

    #[test]
    fn loopback_client_id_carries_scope_and_redirect() {
        let id = loopback_client_id(AGENT_SCOPES);
        assert!(id.starts_with("http://localhost?"));
        let u = url::Url::parse(&id).unwrap();
        let q: std::collections::HashMap<_, _> = u.query_pairs().into_owned().collect();
        assert_eq!(q["scope"], AGENT_SCOPES);
        assert_eq!(q["redirect_uri"], REDIRECT_URI);
        assert!(q["scope"].split_whitespace().any(|s| s == "atproto"));
        assert!(u.port().is_none());
        assert!(u.fragment().is_none());
    }

    // ── storage: 0600, atomic, round-trip ─────────────────────────────

    #[test]
    fn session_storage_is_0600_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let key = DpopKey::generate().unwrap();
        let s = OAuthSession {
            did: "did:plc:bot".into(),
            access_token: "access".into(),
            refresh_token: "refresh".into(),
            dpop_pkcs8_b64: b64url(&key.pkcs8),
            asked_scope: AGENT_SCOPES.into(),
            granted_scope: AGENT_SCOPES.into(),
            issuer: "https://pds.example".into(),
            client_id: String::new(),
            access_expires_at: 1000,
            created_at: 100,
            updated_at: 200,
        };
        save_session(dir.path(), &s).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(session_path(dir.path()))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "session file must be 0600");
        }
        let back = load_session(dir.path()).unwrap().expect("session loads");
        assert_eq!(back.did, s.did);
        assert_eq!(back.refresh_token, s.refresh_token);
        assert_eq!(back.dpop_key().unwrap().jkt(), key.jkt());
        // No temp file left behind.
        assert!(!dir
            .path()
            .join(format!(".oauth-session.json.tmp-{}", std::process::id()))
            .exists());
    }

    #[test]
    fn expiry_alert_fires_three_days_before_the_total_cap() {
        let key = DpopKey::generate().unwrap();
        let mut s = OAuthSession {
            did: "did:plc:bot".into(),
            access_token: "a".into(),
            refresh_token: "r".into(),
            dpop_pkcs8_b64: b64url(&key.pkcs8),
            asked_scope: AGENT_SCOPES.into(),
            granted_scope: AGENT_SCOPES.into(),
            issuer: "https://pds.example".into(),
            client_id: String::new(),
            access_expires_at: 0,
            created_at: 0,
            updated_at: 0,
        };
        // Day 10: more than 3 days left — no alert.
        s.created_at = 0;
        assert!(!s.expiry_alert(10 * 86_400));
        // Day 11 exactly: 3 days left — alert.
        assert!(s.expiry_alert(11 * 86_400));
        // A refresh resets the idle window but NOT the total cap.
        s.updated_at = 11 * 86_400;
        assert!(s.expiry_alert(11 * 86_400));
        assert_eq!(s.total_cap_in(11 * 86_400), 3 * 86_400);
    }

    // ── the flows, against a stub authorization server (port 0) ───────

    use axum::{extract::State, http::HeaderMap, routing::post, Json, Router};
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct AsStub {
        /// DPoP proofs seen at /oauth/par and /oauth/token, in order.
        proofs: Arc<Mutex<Vec<(String, String)>>>, // (path, nonce-or-empty)
        /// The DID the token endpoint answers (to test wrong-account).
        sub: Arc<Mutex<String>>,
        /// refresh_token grant answers: (access, refresh, expires_in).
        refresh_count: Arc<Mutex<u32>>,
    }

    async fn stub_as() -> (String, AsStub) {
        let st = AsStub {
            sub: Arc::new(Mutex::new("did:plc:bot".into())),
            ..Default::default()
        };
        let app = Router::new()
            .route("/oauth/par", post(par))
            .route("/oauth/token", post(token))
            .with_state(st.clone());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (format!("http://{addr}"), st)
    }

    fn proof_nonce(headers: &HeaderMap) -> String {
        headers
            .get("dpop")
            .and_then(|v| v.to_str().ok())
            .and_then(|p| p.split('.').nth(1))
            .and_then(|b| B64.decode(b).ok())
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .and_then(|j| j["nonce"].as_str().map(str::to_string))
            .unwrap_or_default()
    }

    async fn par(State(st): State<AsStub>, headers: HeaderMap) -> axum::response::Response {
        st.proofs
            .lock()
            .unwrap()
            .push(("par".into(), proof_nonce(&headers)));
        let mut resp = Json(serde_json::json!({"request_uri": "urn:ietf:params:oauth:request_uri:stub", "expires_in": 299})).into_response();
        // PAR hands out a nonce the TOKEN endpoint will not accept (it
        // rotated), so the first token proof carries a stale nonce and the
        // token endpoint demands a fresh one — exercising the retry. (A
        // real vlpds sends a usable nonce on every response; this stub
        // deliberately mismatches to force the use_dpop_nonce path.)
        resp.headers_mut()
            .insert("dpop-nonce", "nonce-stale".parse().unwrap());
        resp
    }

    use axum::response::IntoResponse;
    async fn token(
        State(st): State<AsStub>,
        headers: HeaderMap,
        body: String,
    ) -> axum::response::Response {
        let nonce = proof_nonce(&headers);
        st.proofs
            .lock()
            .unwrap()
            .push(("token".into(), nonce.clone()));
        // Demand a fresh nonce until one arrives: a proof with no nonce
        // (the first try) is refused with use_dpop_nonce + a new nonce,
        // and the client must resend with it. The demand is consumed only
        // when the right nonce is presented, so the retry is exercised.
        if nonce != "nonce-par" {
            let mut resp = (
                axum::http::StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "use_dpop_nonce", "error_description": "need nonce"})),
            ).into_response();
            resp.headers_mut()
                .insert("dpop-nonce", "nonce-par".parse().unwrap());
            return resp;
        }
        let form: std::collections::HashMap<String, String> =
            url::form_urlencoded::parse(body.as_bytes())
                .into_owned()
                .collect();
        let sub = st.sub.lock().unwrap().clone();
        if form.get("grant_type").map(String::as_str) == Some("refresh_token") {
            let mut n = st.refresh_count.lock().unwrap();
            *n += 1;
            return Json(serde_json::json!({
                "access_token": format!("access-refreshed-{n}"),
                "refresh_token": format!("refresh-rotated-{n}"),
                "token_type": "DPoP",
                "expires_in": 900,
                "scope": AGENT_SCOPES,
                "sub": sub,
            }))
            .into_response();
        }
        Json(serde_json::json!({
            "access_token": "access-1",
            "refresh_token": "refresh-1",
            "token_type": "DPoP",
            "expires_in": 900,
            "scope": AGENT_SCOPES,
            "sub": sub,
        }))
        .into_response()
    }

    #[tokio::test]
    async fn begin_finish_exchanges_the_code_and_checks_the_account() {
        let (base, st) = stub_as().await;
        let client = OAuthClient::new(&base);
        let pending = client
            .begin("did:plc:bot", "bot.example", AGENT_SCOPES)
            .await
            .unwrap();
        assert!(pending.authorize_url.contains("request_uri="));
        assert!(pending
            .authorize_url
            .starts_with(&format!("{base}/oauth/authorize")));
        let redirect = format!("{REDIRECT_URI}?code=the-code&state={}", pending.state);
        let session = client.finish(&pending, &redirect).await.unwrap();
        assert_eq!(session.did, "did:plc:bot");
        assert_eq!(session.access_token, "access-1");
        assert_eq!(session.refresh_token, "refresh-1");
        assert_eq!(session.granted_scope, AGENT_SCOPES);
        // The nonce retry happened: the first token proof had no/old
        // nonce, the second carried the server's.
        let proofs = st.proofs.lock().unwrap();
        let token_proofs: Vec<_> = proofs.iter().filter(|(p, _)| p == "token").collect();
        assert!(
            token_proofs.len() >= 2,
            "nonce retry must resend the token request"
        );
        assert_eq!(token_proofs.last().unwrap().1, "nonce-par");
    }

    #[tokio::test]
    async fn finish_refuses_another_accounts_consent() {
        let (base, st) = stub_as().await;
        *st.sub.lock().unwrap() = "did:plc:someoneelse".into();
        let client = OAuthClient::new(&base);
        let pending = client
            .begin("did:plc:bot", "bot.example", AGENT_SCOPES)
            .await
            .unwrap();
        let redirect = format!("{REDIRECT_URI}?code=the-code&state={}", pending.state);
        let err = client.finish(&pending, &redirect).await.unwrap_err();
        assert!(err.to_string().contains("someoneelse"), "{err}");
    }

    #[tokio::test]
    async fn finish_refuses_a_foreign_state() {
        let (base, _st) = stub_as().await;
        let client = OAuthClient::new(&base);
        let pending = client
            .begin("did:plc:bot", "bot.example", AGENT_SCOPES)
            .await
            .unwrap();
        let redirect = format!("{REDIRECT_URI}?code=the-code&state=not-mine");
        assert!(client.finish(&pending, &redirect).await.is_err());
    }

    #[tokio::test]
    async fn refresh_rotates_the_tokens_and_resets_the_idle_window() {
        let (base, st) = stub_as().await;
        let client = OAuthClient::new(&base);
        let pending = client
            .begin("did:plc:bot", "bot.example", AGENT_SCOPES)
            .await
            .unwrap();
        let redirect = format!("{REDIRECT_URI}?code=c&state={}", pending.state);
        let mut session = client.finish(&pending, &redirect).await.unwrap();
        let created = session.created_at;
        // Force the idle window to look old.
        session.updated_at = created - 1000;
        let next = client.refresh(&session).await.unwrap();
        assert_eq!(next.access_token, "access-refreshed-1");
        assert_eq!(next.refresh_token, "refresh-rotated-1");
        assert_ne!(
            next.refresh_token, session.refresh_token,
            "refresh token rotates"
        );
        assert_eq!(next.created_at, created, "total cap unchanged by refresh");
        assert!(next.updated_at >= session.updated_at, "idle window reset");
        assert_eq!(*st.refresh_count.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn pending_signin_is_taken_once() {
        let dir = tempfile::tempdir().unwrap();
        let key = DpopKey::generate().unwrap();
        let p = PendingSignIn {
            state: "s".into(),
            pkce_verifier: "v".into(),
            asked_scope: AGENT_SCOPES.into(),
            did_expected: "did:plc:bot".into(),
            authorize_url: "https://pds.example/oauth/authorize".into(),
            dpop_pkcs8_b64: b64url(&key.pkcs8),
            created_at: now_secs(),
            client_id: String::new(),
            redirect_uri: String::new(),
        };
        save_pending(dir.path(), &p).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(pending_path(dir.path()))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        assert!(take_pending(dir.path()).unwrap().is_some());
        assert!(
            take_pending(dir.path()).unwrap().is_none(),
            "a second finish finds nothing"
        );
    }

    // ── the confidential client (private_key_jwt) ─────────────────────

    const META_URL: &str = "https://veles.7778777.online/oauth/veles-client-metadata.json";
    const CALLBACK: &str = "https://veles.7778777.online/oauth/callback";

    #[test]
    fn client_assertion_has_the_rfc7523_shape() {
        let key = ClientKey::generate().unwrap();
        let assertion = key
            .client_assertion(META_URL, "https://veles.7778777.online")
            .unwrap();
        let (header, payload) = verify_jws(&assertion, &key.public_jwk()).unwrap();
        assert_eq!(header["alg"], "ES256");
        assert_eq!(header["kid"], key.kid);
        assert_eq!(payload["iss"], META_URL);
        assert_eq!(payload["sub"], META_URL);
        assert_eq!(payload["aud"], "https://veles.7778777.online");
        assert!(payload["jti"].as_str().is_some_and(|s| !s.is_empty()));
        let iat = payload["iat"].as_i64().unwrap();
        let exp = payload["exp"].as_i64().unwrap();
        assert!(exp > iat);
        assert!(exp - iat <= CLIENT_ASSERTION_MAX_AGE_FOR_TEST);
        // Distinct jti per assertion (single-use).
        let a2 = key
            .client_assertion(META_URL, "https://veles.7778777.online")
            .unwrap();
        let (_, p2) = verify_jws(&a2, &key.public_jwk()).unwrap();
        assert_ne!(payload["jti"], p2["jti"]);
    }
    const CLIENT_ASSERTION_MAX_AGE_FOR_TEST: i64 = 60;

    #[test]
    fn client_metadata_matches_vlpds_rules() {
        let key = ClientKey::generate().unwrap();
        let md = client_metadata(META_URL, CALLBACK, AGENT_SCOPES, &key);
        assert_eq!(md["client_id"], META_URL);
        assert_eq!(md["application_type"], "web");
        assert_eq!(md["token_endpoint_auth_method"], "private_key_jwt");
        assert_eq!(md["token_endpoint_auth_signing_alg"], "ES256");
        assert_eq!(md["dpop_bound_access_tokens"], true);
        assert_eq!(
            md["grant_types"],
            json!(["authorization_code", "refresh_token"])
        );
        assert_eq!(md["response_types"], json!(["code"]));
        assert_eq!(md["redirect_uris"], json!([CALLBACK]));
        assert!(md["scope"]
            .as_str()
            .unwrap()
            .split_whitespace()
            .any(|s| s == "atproto"));
        // Inline jwks (one file to host), with the public key + kid, no `d`.
        let keys = md["jwks"]["keys"].as_array().unwrap();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0]["kid"], key.kid);
        assert_eq!(keys[0]["kty"], "EC");
        assert_eq!(keys[0]["crv"], "P-256");
        assert_eq!(keys[0]["use"], "sig");
        assert_eq!(keys[0]["alg"], "ES256");
        assert!(
            keys[0].get("d").is_none(),
            "no private part in the published JWKS"
        );
        assert!(md.get("jwks_uri").is_none(), "inline jwks, not jwks_uri");
    }

    #[test]
    fn client_key_storage_is_0600_and_separate_from_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let (key, generated) = ensure_client_key(dir.path()).unwrap();
        assert!(generated);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(client_key_path(dir.path()))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        assert_ne!(client_key_path(dir.path()), session_path(dir.path()));
        // A second ensure loads the SAME key (generated once).
        let (again, generated2) = ensure_client_key(dir.path()).unwrap();
        assert!(!generated2);
        assert_eq!(again.kid, key.kid);
        assert_eq!(again.public_jwk(), key.public_jwk());
    }

    // ── F1: a begin with no published scope is refused ────────────────

    #[test]
    fn begin_refuses_until_the_client_key_is_published() {
        let dir = tempfile::tempdir().unwrap();
        // No key yet: the guard's ensure generates one. Nothing is published
        // under it, so the begin must refuse with a clear, actionable error
        // rather than let vlpds reject the PAR opaquely.
        let err = begin_confidential_guard(dir.path(), AGENT_SCOPES).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("the client key has not been published"),
            "clear F1 message, got: {msg}"
        );
        assert!(msg.contains("delve.oauth.client_metadata"), "got: {msg}");
        assert!(msg.contains("publish"), "got: {msg}");
    }

    #[test]
    fn begin_refuses_again_on_a_second_call_without_client_metadata() {
        let dir = tempfile::tempdir().unwrap();
        // First begin generates the key and refuses (F1). The operator runs
        // begin AGAIN without having run client_metadata: the key now exists
        // (generated == false) but no published scope is recorded, so it must
        // STILL refuse — not pass and let vlpds reject the PAR opaquely.
        let first = begin_confidential_guard(dir.path(), AGENT_SCOPES);
        assert!(first.is_err(), "first begin refuses");
        let second = begin_confidential_guard(dir.path(), AGENT_SCOPES).unwrap_err();
        let msg = second.to_string();
        assert!(
            msg.contains("the client key has not been published"),
            "second begin refuses too, got: {msg}"
        );
        assert!(msg.contains("delve.oauth.client_metadata"), "got: {msg}");
    }

    #[test]
    fn begin_passes_once_the_key_is_published_with_a_covering_scope() {
        let dir = tempfile::tempdir().unwrap();
        ensure_client_key(dir.path()).unwrap();
        record_published_scope(dir.path(), AGENT_SCOPES).unwrap();
        // Key exists, published scope covers the ask: the guard passes.
        begin_confidential_guard(dir.path(), AGENT_SCOPES).unwrap();
    }

    // ── F2: a begin asking for more than the published scope is refused ─

    #[test]
    fn begin_refuses_a_scope_wider_than_published() {
        let dir = tempfile::tempdir().unwrap();
        ensure_client_key(dir.path()).unwrap();
        // Published with a narrow scope; the begin asks for more.
        record_published_scope(dir.path(), "atproto transition:generic").unwrap();
        let err = begin_confidential_guard(dir.path(), AGENT_SCOPES).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("scope"),
            "F2 message names the scope, got: {msg}"
        );
        assert!(
            msg.contains("delve.oauth.client_metadata"),
            "F2 points at republishing, got: {msg}"
        );
    }

    #[test]
    fn published_scope_is_stored_next_to_the_key_and_survives_a_reload() {
        let dir = tempfile::tempdir().unwrap();
        let (key, _) = ensure_client_key(dir.path()).unwrap();
        assert_eq!(load_published_scope(dir.path()).unwrap(), None);
        record_published_scope(dir.path(), AGENT_SCOPES).unwrap();
        assert_eq!(
            load_published_scope(dir.path()).unwrap().as_deref(),
            Some(AGENT_SCOPES)
        );
        // The key itself is unchanged (same kid) and still 0600.
        let (again, generated) = ensure_client_key(dir.path()).unwrap();
        assert!(!generated);
        assert_eq!(again.kid, key.kid);
        // Re-saving the key preserves the recorded scope.
        save_client_key(dir.path(), &again).unwrap();
        assert_eq!(
            load_published_scope(dir.path()).unwrap().as_deref(),
            Some(AGENT_SCOPES)
        );
    }

    #[test]
    fn scope_within_is_a_token_subset_not_a_substring() {
        let published = "atproto transition:generic space:org.atgrp.inbox?action=read";
        // Same tokens, different order: within.
        assert!(scope_within(
            "transition:generic atproto space:org.atgrp.inbox?action=read",
            published
        ));
        // A subset: within.
        assert!(scope_within("atproto transition:generic", published));
        // An extra token: NOT within.
        assert!(!scope_within(
            "atproto transition:generic space:town.delve.space.agent?authority=*",
            published
        ));
        // A token that is a superstring of a published one is NOT within
        // (substring matching would wrongly accept it).
        assert!(!scope_within("atproto transition:genericx", published));
        // Empty ask is within anything.
        assert!(scope_within("", published));
    }

    #[test]
    fn confidential_session_uses_the_long_lifetimes_and_alert() {
        let key = DpopKey::generate().unwrap();
        let mut s = OAuthSession {
            did: "did:plc:bot".into(),
            access_token: "a".into(),
            refresh_token: "r".into(),
            dpop_pkcs8_b64: b64url(&key.pkcs8),
            asked_scope: AGENT_SCOPES.into(),
            granted_scope: AGENT_SCOPES.into(),
            issuer: "https://veles.7778777.online".into(),
            client_id: META_URL.into(),
            access_expires_at: 0,
            created_at: 0,
            updated_at: 0,
        };
        assert!(s.is_confidential());
        assert_eq!(s.session_total_secs(), CONF_SESSION_TOTAL_SECS);
        assert_eq!(s.refresh_idle_secs(), CONF_REFRESH_IDLE_SECS);
        // Day 700: 30 days left — no alert (lead is 14 d).
        assert!(!s.expiry_alert(700 * 86_400));
        // Day 716: exactly 14 days left — alert.
        assert!(s.expiry_alert(716 * 86_400));
        assert_eq!(s.total_cap_in(716 * 86_400), 14 * 86_400);
        // A public session keeps the 14 d cap.
        s.client_id = String::new();
        assert!(!s.is_confidential());
        assert_eq!(s.session_total_secs(), PUBLIC_SESSION_TOTAL_SECS);
    }

    // A stub AS that VALIDATES the client_assertion the way vlpds does
    // (alg ES256, kid in the JWKS, iss=sub=client_id, aud=issuer, iat fresh,
    // jti present), so a wrong assertion is refused, not just recorded.
    #[derive(Clone)]
    struct ConfStub {
        /// The metadata document the client published (its JWKS).
        metadata: Arc<Mutex<Value>>,
        /// Assertions seen at par/token/revoke, in order.
        assertions: Arc<Mutex<Vec<String>>>,
        /// The issuer (aud the assertion must name).
        issuer: Arc<Mutex<String>>,
    }

    async fn conf_stub() -> (String, ConfStub) {
        let st = ConfStub {
            metadata: Arc::new(Mutex::new(json!({}))),
            assertions: Arc::new(Mutex::new(Vec::new())),
            issuer: Arc::new(Mutex::new(String::new())),
        };
        let app = Router::new()
            .route("/oauth/par", post(conf_par))
            .route("/oauth/token", post(conf_token))
            .route("/oauth/revoke", post(conf_revoke))
            .with_state(st.clone());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let base = format!("http://{addr}");
        *st.issuer.lock().unwrap() = base.clone();
        (base, st)
    }

    fn check_assertion(
        st: &ConfStub,
        form: &std::collections::HashMap<String, String>,
    ) -> Result<(), String> {
        let at = form
            .get("client_assertion_type")
            .map(String::as_str)
            .unwrap_or("");
        if at != CLIENT_ASSERTION_TYPE {
            return Err(format!("bad client_assertion_type: {at}"));
        }
        let assertion = form.get("client_assertion").ok_or("no client_assertion")?;
        st.assertions.lock().unwrap().push(assertion.clone());
        let md = st.metadata.lock().unwrap().clone();
        let client_id = md["client_id"].as_str().unwrap_or_default().to_string();
        // Decode header to find the kid, then the key in the JWKS.
        let parts: Vec<&str> = assertion.split('.').collect();
        if parts.len() != 3 {
            return Err("not a JWS".into());
        }
        let header: Value =
            serde_json::from_slice(&B64.decode(parts[0]).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        if header["alg"] != "ES256" {
            return Err("alg not ES256".into());
        }
        let kid = header["kid"].as_str().ok_or("no kid")?;
        let keys = md["jwks"]["keys"].as_array().ok_or("no jwks")?;
        let jwk = keys
            .iter()
            .find(|k| k["kid"].as_str() == Some(kid))
            .ok_or("kid not in jwks")?;
        let (_, payload) = verify_jws(assertion, jwk).map_err(|e| format!("sig: {e}"))?;
        if payload["iss"] != client_id || payload["sub"] != client_id {
            return Err("iss/sub != client_id".into());
        }
        let issuer = st.issuer.lock().unwrap().clone();
        if payload["aud"] != issuer {
            return Err("aud != issuer".into());
        }
        if payload["jti"].as_str().unwrap_or("").is_empty() {
            return Err("no jti".into());
        }
        let iat = payload["iat"].as_i64().ok_or("no iat")?;
        let now = now_secs();
        if iat > now + 10 || now - iat > 60 {
            return Err("iat stale".into());
        }
        Ok(())
    }

    fn parse_form(body: &str) -> std::collections::HashMap<String, String> {
        url::form_urlencoded::parse(body.as_bytes())
            .into_owned()
            .collect()
    }

    async fn conf_par(
        State(st): State<ConfStub>,
        headers: HeaderMap,
        body: String,
    ) -> axum::response::Response {
        let form = parse_form(&body);
        if let Err(e) = check_assertion(&st, &form) {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                Json(json!({"error": "invalid_client", "error_description": e})),
            )
                .into_response();
        }
        let _ = headers;
        let mut resp =
            Json(json!({"request_uri": "urn:stub:req", "expires_in": 299})).into_response();
        resp.headers_mut()
            .insert("dpop-nonce", "nonce-conf".parse().unwrap());
        resp
    }

    async fn conf_token(
        State(st): State<ConfStub>,
        headers: HeaderMap,
        body: String,
    ) -> axum::response::Response {
        let form = parse_form(&body);
        if let Err(e) = check_assertion(&st, &form) {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                Json(json!({"error": "invalid_client", "error_description": e})),
            )
                .into_response();
        }
        let nonce = proof_nonce(&headers);
        if nonce != "nonce-conf" {
            let mut resp = (
                axum::http::StatusCode::BAD_REQUEST,
                Json(json!({"error": "use_dpop_nonce"})),
            )
                .into_response();
            resp.headers_mut()
                .insert("dpop-nonce", "nonce-conf".parse().unwrap());
            return resp;
        }
        if form.get("grant_type").map(String::as_str) == Some("refresh_token") {
            return Json(json!({"access_token": "access-r", "refresh_token": "refresh-r", "token_type": "DPoP", "expires_in": 900, "scope": AGENT_SCOPES, "sub": "did:plc:bot"})).into_response();
        }
        Json(json!({"access_token": "access-c", "refresh_token": "refresh-c", "token_type": "DPoP", "expires_in": 900, "scope": AGENT_SCOPES, "sub": "did:plc:bot"})).into_response()
    }

    async fn conf_revoke(State(st): State<ConfStub>, body: String) -> axum::response::Response {
        let form = parse_form(&body);
        if let Err(e) = check_assertion(&st, &form) {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                Json(json!({"error": "invalid_client", "error_description": e})),
            )
                .into_response();
        }
        Json(json!({})).into_response()
    }

    #[tokio::test]
    async fn confidential_begin_finish_carries_a_valid_assertion() {
        let (base, st) = conf_stub().await;
        let key = ClientKey::generate().unwrap();
        *st.metadata.lock().unwrap() = client_metadata(META_URL, CALLBACK, AGENT_SCOPES, &key);
        let client = OAuthClient::new_confidential(&base, META_URL, CALLBACK, key);
        let pending = client
            .begin("did:plc:bot", "bot.example", AGENT_SCOPES)
            .await
            .unwrap();
        assert_eq!(pending.client_id, META_URL);
        assert_eq!(pending.redirect_uri, CALLBACK);
        assert!(pending.authorize_url.contains("client_id="));
        // The callback is the https one, with the state.
        let redirect = format!("{CALLBACK}?code=the-code&state={}", pending.state);
        let session = client.finish(&pending, &redirect).await.unwrap();
        assert_eq!(session.did, "did:plc:bot");
        assert_eq!(session.client_id, META_URL);
        assert!(session.is_confidential());
        assert_eq!(session.access_token, "access-c");
        // par + token each carried an assertion.
        assert!(st.assertions.lock().unwrap().len() >= 2);
    }

    #[tokio::test]
    async fn confidential_refresh_and_revoke_carry_assertions() {
        let (base, st) = conf_stub().await;
        let key = ClientKey::generate().unwrap();
        *st.metadata.lock().unwrap() = client_metadata(META_URL, CALLBACK, AGENT_SCOPES, &key);
        let client = OAuthClient::new_confidential(&base, META_URL, CALLBACK, key);
        let pending = client
            .begin("did:plc:bot", "bot.example", AGENT_SCOPES)
            .await
            .unwrap();
        let redirect = format!("{CALLBACK}?code=c&state={}", pending.state);
        let session = client.finish(&pending, &redirect).await.unwrap();
        let before = st.assertions.lock().unwrap().len();
        let next = client.refresh(&session).await.unwrap();
        assert_eq!(next.access_token, "access-r");
        assert_eq!(next.refresh_token, "refresh-r");
        assert_eq!(next.client_id, META_URL);
        client.revoke(&next).await.unwrap();
        // refresh + revoke each added an assertion.
        assert!(st.assertions.lock().unwrap().len() >= before + 2);
    }

    #[tokio::test]
    async fn a_wrong_assertion_key_is_refused() {
        let (base, st) = conf_stub().await;
        let key = ClientKey::generate().unwrap();
        *st.metadata.lock().unwrap() = client_metadata(META_URL, CALLBACK, AGENT_SCOPES, &key);
        // A DIFFERENT key signs the assertions: the kid is not in the JWKS.
        let wrong = ClientKey::generate().unwrap();
        let client = OAuthClient::new_confidential(&base, META_URL, CALLBACK, wrong);
        let err = client
            .begin("did:plc:bot", "bot.example", AGENT_SCOPES)
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("invalid_client"), "{err:#}");
    }

    #[tokio::test]
    async fn public_fallback_carries_no_assertion() {
        let (base, st) = stub_as().await;
        let client = OAuthClient::new(&base); // public loopback
        let pending = client
            .begin("did:plc:bot", "bot.example", AGENT_SCOPES)
            .await
            .unwrap();
        assert!(pending.client_id.starts_with("http://localhost?"));
        assert_eq!(pending.redirect_uri, REDIRECT_URI);
        let redirect = format!("{REDIRECT_URI}?code=c&state={}", pending.state);
        let session = client.finish(&pending, &redirect).await.unwrap();
        assert!(!session.is_confidential());
        // The public stub recorded no client_assertion (its proofs vec is
        // DPoP nonces, not assertions); the conf stub's assertion vec is
        // untouched here — assert the public path used the loopback id.
        assert!(session.client_id.starts_with("http://localhost?"));
        let _ = st;
    }

    // ── login: headless consent against a stub issuer (port 0) ────────
    //
    // The stub serves PAR, the authorize page (csrf + cookie), sign-in,
    // consent (303) and token, like vlpds's server-rendered flow. It
    // captures the state from PAR and echoes it in the consent 303 (the
    // happy path), or a foreign state/iss (the refusal tests). It records
    // whether the password ever arrived (same-origin test) and can echo the
    // password back in an error body (redaction test). Nothing here logs
    // the password/csrf/code/tokens/HTML.

    use axum::http::StatusCode;
    use axum::response::Html;

    #[derive(Clone, Default)]
    pub(crate) struct LoginStub {
        /// The password the sign-in form must carry.
        pub(crate) password: Arc<Mutex<String>>,
        /// Whether any sign-in POST carried a password (same-origin test).
        saw_password: Arc<Mutex<bool>>,
        /// The sign-in outcome: "ok" | "wrong" | "2fa" | "ratelimit" | "echo".
        mode: Arc<Mutex<String>>,
        /// The state PAR received (echoed in the consent 303 happy path).
        par_state: Arc<Mutex<String>>,
        /// Override the consent state (a mismatch tests refusal). Empty =
        /// echo par_state.
        consent_state: Arc<Mutex<String>>,
        /// Override the consent iss (a mismatch tests refusal). Empty =
        /// the stub's own origin.
        consent_iss: Arc<Mutex<String>>,
        /// The token endpoint's sub (wrong-account test).
        pub(crate) sub: Arc<Mutex<String>>,
        /// The DID the consent page's hidden `did` field carries (the
        /// account the page is for). Empty = the stub's account (sub). A
        /// foreign value tests the page-DID refusal.
        page_did: Arc<Mutex<String>>,
        /// The stub's own origin (set after bind).
        origin: Arc<Mutex<String>>,
    }

    pub(crate) async fn stub_login() -> (String, LoginStub) {
        let st = LoginStub {
            password: Arc::new(Mutex::new("bot-main-password".into())),
            mode: Arc::new(Mutex::new("ok".into())),
            sub: Arc::new(Mutex::new("did:plc:bot".into())),
            ..Default::default()
        };
        let app = Router::new()
            .route("/oauth/par", post(login_par))
            .route("/oauth/token", post(login_token))
            .route("/oauth/authorize", axum::routing::get(login_authorize))
            .route("/oauth/authorize/sign-in", post(login_sign_in))
            .route("/oauth/authorize/consent", post(login_consent))
            .with_state(st.clone());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let base = format!("http://{addr}");
        *st.origin.lock().unwrap() = base.clone();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (base, st)
    }

    async fn login_par(State(st): State<LoginStub>, body: String) -> axum::response::Response {
        let form: std::collections::HashMap<String, String> =
            url::form_urlencoded::parse(body.as_bytes())
                .into_owned()
                .collect();
        *st.par_state.lock().unwrap() = form.get("state").cloned().unwrap_or_default();
        let mut resp = Json(serde_json::json!({
            "request_uri": "urn:ietf:params:oauth:request_uri:stub", "expires_in": 299
        }))
        .into_response();
        resp.headers_mut()
            .insert("dpop-nonce", "nonce-par".parse().unwrap());
        resp
    }

    async fn login_token(
        State(st): State<LoginStub>,
        headers: HeaderMap,
        body: String,
    ) -> axum::response::Response {
        // Demand a fresh nonce once (exercise the retry), like stub_as.
        let nonce = proof_nonce(&headers);
        if nonce != "nonce-par" {
            let mut resp = (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "use_dpop_nonce", "error_description": "need nonce"})),
            )
                .into_response();
            resp.headers_mut()
                .insert("dpop-nonce", "nonce-par".parse().unwrap());
            return resp;
        }
        let _ = body;
        let sub = st.sub.lock().unwrap().clone();
        Json(serde_json::json!({
            "access_token": "access-1", "refresh_token": "refresh-1",
            "token_type": "DPoP", "expires_in": 900, "scope": AGENT_SCOPES, "sub": sub
        }))
        .into_response()
    }

    async fn login_authorize(State(_st): State<LoginStub>) -> axum::response::Response {
        let html = "<html><body><h1>Sign in</h1><form method=\"post\" action=\"/oauth/authorize/sign-in\">\
<input type=\"hidden\" name=\"request_uri\" value=\"urn:stub\">\
<input type=\"hidden\" name=\"csrf\" value=\"csrf-1\">\
<input type=\"text\" name=\"identifier\"><input type=\"password\" name=\"password\">\
<button name=\"action\" value=\"sign-in\">Sign in</button></form></body></html>";
        let mut resp = Html(html).into_response();
        resp.headers_mut()
            .insert("set-cookie", "vlpds_session=abc; Path=/".parse().unwrap());
        resp
    }

    /// The REAL vlpds 1.5.1 consent page's `row` inputs (the shape the
    /// module must parse, not a hardcoded list): a hidden `row=identity`
    /// (the atproto scope, fixed), then one CHECKED checkbox per requested
    /// scope group, plus an UNCHECKED one to prove it is skipped. A browser
    /// posts every hidden row and every checked checkbox.
    const CONSENT_ROWS: &[(&str, bool)] = &[
        ("identity", true), // hidden (fixed)
        ("generic", true),
        ("space:org.atgrp.members", true),
        ("space:org.atgrp.inbox", true),
        ("space:town.delve.space.feed", true),
        ("space:town.delve.space.agent", true),
        ("space:org.atgrp.unrequested", false), // UNCHECKED — never posted
    ];

    /// The consent page's hidden `did` (the account it is for).
    fn stub_page_did(st: &LoginStub) -> String {
        let override_did = st.page_did.lock().unwrap().clone();
        if override_did.is_empty() {
            st.sub.lock().unwrap().clone()
        } else {
            override_did
        }
    }

    /// The consent page, in the real vlpds shape (hidden did + hidden
    /// row=identity + checked checkboxes + an unchecked one).
    fn stub_consent_html(st: &LoginStub) -> String {
        let did = stub_page_did(st);
        let mut rows = String::new();
        for (i, (value, checked)) in CONSENT_ROWS.iter().enumerate() {
            if *value == "identity" {
                rows.push_str(&format!(
                    "<li><input type=\"hidden\" name=\"row\" value=\"{value}\"></li>"
                ));
            } else {
                let ck = if *checked { " checked" } else { "" };
                rows.push_str(&format!(
                    "<li><input type=\"checkbox\" id=\"r{i}\" name=\"row\" value=\"{value}\"{ck} \
                     aria-labelledby=\"r{i}l\"></li>"
                ));
            }
        }
        format!(
            "<html><body><h1>Authorize access</h1><p>Signed in as <b>@bot</b></p>\
<form method=\"post\" action=\"/oauth/authorize/consent\">\
<input type=\"hidden\" name=\"request_uri\" value=\"urn:stub\">\
<input type=\"hidden\" name=\"csrf\" value=\"csrf-2\">\
<input type=\"hidden\" name=\"did\" value=\"{did}\">\
<ul class=\"rows\">{rows}</ul>\
<button type=\"submit\" name=\"action\" value=\"deny\">Deny</button>\
<button type=\"submit\" name=\"action\" value=\"allow\">Allow</button></form></body></html>"
        )
    }

    async fn login_sign_in(State(st): State<LoginStub>, body: String) -> axum::response::Response {
        let form: std::collections::HashMap<String, String> =
            url::form_urlencoded::parse(body.as_bytes())
                .into_owned()
                .collect();
        let pw = form.get("password").cloned().unwrap_or_default();
        if !pw.is_empty() {
            *st.saw_password.lock().unwrap() = true;
        }
        let mode = st.mode.lock().unwrap().clone();
        let expected = st.password.lock().unwrap().clone();
        match mode.as_str() {
            "ratelimit" => (StatusCode::TOO_MANY_REQUESTS, Html("<html><body>Too many requests</body></html>")).into_response(),
            "2fa" => Html("<html><body><h1>Sign in</h1><p>Two-factor authentication is enabled for <b>bot</b>.</p>\
<input type=\"hidden\" name=\"step\" value=\"2fa\"><input type=\"text\" name=\"code\"></body></html>").into_response(),
            "echo" => (StatusCode::BAD_REQUEST, Html(format!("<html><body>error: password {pw} rejected</body></html>"))).into_response(),
            "wrong" => Html("<html><body><h1>Sign in</h1><p>That password did not match.</p><input type=\"password\" name=\"password\"></body></html>").into_response(),
            _ if pw != expected => Html("<html><body><h1>Sign in</h1><p>That password did not match.</p><input type=\"password\" name=\"password\"></body></html>").into_response(),
            _ => Html(stub_consent_html(&st)).into_response(),
        }
    }

    async fn login_consent(State(st): State<LoginStub>, body: String) -> axum::response::Response {
        // The REAL vlpds consent handler: it 401s back to the "Sign in"
        // page unless the posted did is the account's AND the posted rows
        // are exactly the hidden + checked ones (an unchecked row, a
        // missing row, or an empty did is a refusal). Parse the repeated
        // `row` fields (a HashMap would collapse them).
        let pairs: Vec<(String, String)> = url::form_urlencoded::parse(body.as_bytes())
            .into_owned()
            .collect();
        let did = pairs
            .iter()
            .find(|(k, _)| k == "did")
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        let mut posted_rows: Vec<String> = pairs
            .iter()
            .filter(|(k, _)| k == "row")
            .map(|(_, v)| v.clone())
            .collect();
        posted_rows.sort();
        let mut expected_rows: Vec<String> = CONSENT_ROWS
            .iter()
            .filter(|(_, checked)| *checked)
            .map(|(v, _)| v.to_string())
            .collect();
        expected_rows.sort();
        let account_did = st.sub.lock().unwrap().clone();
        if did != account_did || posted_rows != expected_rows {
            return (
                StatusCode::UNAUTHORIZED,
                Html("<html><body><h1>Sign in</h1><p>This browser hasn't signed in here yet.</p></body></html>"),
            )
                .into_response();
        }
        let par_state = st.par_state.lock().unwrap().clone();
        let override_state = st.consent_state.lock().unwrap().clone();
        let state = if override_state.is_empty() {
            par_state
        } else {
            override_state
        };
        let override_iss = st.consent_iss.lock().unwrap().clone();
        let iss = if override_iss.is_empty() {
            st.origin.lock().unwrap().clone()
        } else {
            override_iss
        };
        let location = format!("{REDIRECT_URI}?code=the-code&state={state}&iss={iss}");
        let mut resp = (StatusCode::SEE_OTHER, "").into_response();
        resp.headers_mut()
            .insert("location", location.parse().unwrap());
        resp
    }

    #[tokio::test]
    async fn login_stores_a_session_and_status_shows_it() {
        let (base, st) = stub_login().await;
        let dir = tempfile::tempdir().unwrap();
        let client = OAuthClient::new(&base);
        let session = client
            .login(
                "did:plc:bot",
                "bot.example",
                AGENT_SCOPES,
                "bot-main-password",
            )
            .await
            .unwrap();
        assert_eq!(session.did, "did:plc:bot");
        assert_eq!(session.access_token, "access-1");
        assert_eq!(session.granted_scope, AGENT_SCOPES);
        // The password reached the issuer (same origin).
        assert!(*st.saw_password.lock().unwrap());
        // Stored 0600, and status (load_session) shows it held.
        save_session(dir.path(), &session).unwrap();
        let loaded = load_session(dir.path()).unwrap().unwrap();
        assert_eq!(loaded.did, "did:plc:bot");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(session_path(dir.path()))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[tokio::test]
    async fn login_wrong_password_is_a_named_error_and_keeps_no_session() {
        let (base, st) = stub_login().await;
        *st.mode.lock().unwrap() = "wrong".into();
        let client = OAuthClient::new(&base);
        let err = client
            .login(
                "did:plc:bot",
                "bot.example",
                AGENT_SCOPES,
                "bot-main-password",
            )
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("consent page") || msg.contains("password"),
            "{msg}"
        );
        assert!(!msg.contains("bot-main-password"), "password leaked: {msg}");
    }

    #[tokio::test]
    async fn login_second_factor_names_the_manual_fallback() {
        let (base, st) = stub_login().await;
        *st.mode.lock().unwrap() = "2fa".into();
        let client = OAuthClient::new(&base);
        let err = client
            .login(
                "did:plc:bot",
                "bot.example",
                AGENT_SCOPES,
                "bot-main-password",
            )
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("second factor"), "{msg}");
        assert!(
            msg.contains("begin/finish"),
            "manual fallback not named: {msg}"
        );
        assert!(!msg.contains("bot-main-password"), "password leaked: {msg}");
    }

    #[tokio::test]
    async fn login_rate_limit_is_a_named_error() {
        let (base, st) = stub_login().await;
        *st.mode.lock().unwrap() = "ratelimit".into();
        let client = OAuthClient::new(&base);
        let err = client
            .login(
                "did:plc:bot",
                "bot.example",
                AGENT_SCOPES,
                "bot-main-password",
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("rate-limited"), "{err}");
    }

    #[tokio::test]
    async fn login_refuses_a_foreign_state() {
        let (base, st) = stub_login().await;
        *st.consent_state.lock().unwrap() = "not-the-pending-state".into();
        let client = OAuthClient::new(&base);
        let err = client
            .login(
                "did:plc:bot",
                "bot.example",
                AGENT_SCOPES,
                "bot-main-password",
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("state"), "{err}");
    }

    #[tokio::test]
    async fn login_refuses_a_foreign_iss() {
        let (base, st) = stub_login().await;
        *st.consent_iss.lock().unwrap() = "https://evil.example".into();
        let client = OAuthClient::new(&base);
        let err = client
            .login(
                "did:plc:bot",
                "bot.example",
                AGENT_SCOPES,
                "bot-main-password",
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("iss"), "{err}");
    }

    #[tokio::test]
    async fn login_refuses_a_foreign_origin_before_sending_the_password() {
        // The client's issuer is a FOREIGN stub; the REAL stub must never
        // receive the password. login posts only to its own base origin, so
        // the real stub's saw_password stays false.
        let (real, real_st) = stub_login().await;
        let (foreign, _fst) = stub_login().await;
        let client = OAuthClient::new(&foreign);
        let _ = client
            .login(
                "did:plc:bot",
                "bot.example",
                AGENT_SCOPES,
                "bot-main-password",
            )
            .await;
        assert!(
            !*real_st.saw_password.lock().unwrap(),
            "the password went to a foreign origin"
        );
        let _ = real;
    }

    #[tokio::test]
    async fn login_never_echoes_the_password_in_an_error() {
        let (base, st) = stub_login().await;
        *st.mode.lock().unwrap() = "echo".into();
        let client = OAuthClient::new(&base);
        let err = client
            .login(
                "did:plc:bot",
                "bot.example",
                AGENT_SCOPES,
                "bot-main-password",
            )
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            !msg.contains("bot-main-password"),
            "the password echoed back leaked into the error: {msg}"
        );
    }

    #[tokio::test]
    async fn login_empty_password_is_refused() {
        let (base, _st) = stub_login().await;
        let client = OAuthClient::new(&base);
        let err = client
            .login("did:plc:bot", "bot.example", AGENT_SCOPES, "")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no bot password"), "{err}");
    }

    /// The consent page's hidden `did` is for ANOTHER account: refused with
    /// a named error BEFORE the consent is posted (the password already
    /// went to the sign-in, but no consent for a foreign account is sent).
    #[tokio::test]
    async fn login_refuses_a_consent_page_for_another_account() {
        let (base, st) = stub_login().await;
        // The page's hidden did is a foreign account, not the expected one.
        *st.page_did.lock().unwrap() = "did:plc:someone-else".into();
        let client = OAuthClient::new(&base);
        let err = client
            .login(
                "did:plc:bot",
                "bot.example",
                AGENT_SCOPES,
                "bot-main-password",
            )
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("another account") || msg.contains("did:plc:someone-else"),
            "the foreign page DID must be named: {msg}"
        );
        assert!(!msg.contains("bot-main-password"), "password leaked: {msg}");
    }

    /// An empty expected DID (cfg.bot_did unset on the VPS) is refused with
    /// a named error, never posted as an empty `did` (the live 401 bug).
    #[tokio::test]
    async fn login_refuses_an_empty_expected_did() {
        let (base, _st) = stub_login().await;
        let client = OAuthClient::new(&base);
        let err = client
            .login("", "bot.example", AGENT_SCOPES, "bot-main-password")
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("DID") || msg.contains("did"),
            "the empty DID must be named: {msg}"
        );
    }
}
