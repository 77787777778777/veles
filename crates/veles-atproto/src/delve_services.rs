//! The `delve.*` plugin services (T7): groups, notes and the invite inbox
//! over the bot's OAuth session (oauth.rs) + Spaces (spaces.rs) + the group
//! host (groups.rs). The adapter's `request` delegates every `delve.*`
//! method here (one match arm in adapter.rs); the in-process module
//! `veles-atproto-cmd` exposes them to the model as tools.
//!
//! Every service refuses BEFORE any request when the session lacks Spaces
//! (spaces::spaces_preflight): the host serves Spaces, an OAuth session is
//! held, the grant covers the call. A refusal is a structured error the
//! model can pass on, never a half-sent join.
//!
//! The OAuth session is loaded from the plugin's state dir on each call
//! (`/delve oauth login` writes it headlessly, or a browser consent does;
//! a refresh rotates it). `delve.oauth.*` run the consent flow itself.

use crate::config::AtprotoConfig;
use crate::groups;
use crate::oauth::{self, OAuthClient, OAuthSession};
use crate::spaces::{self, SpacesClient};
use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use std::path::Path;

/// The service names (declared in lib.rs's manifest, dispatched here).
/// ONE definition: the protocol's method table in veles-types, which the
/// published extension-API spec is generated from.
pub const OAUTH_STATUS: &str = veles_types::plugin::method::DELVE_OAUTH_STATUS;
pub const OAUTH_BEGIN: &str = veles_types::plugin::method::DELVE_OAUTH_BEGIN;
pub const OAUTH_FINISH: &str = veles_types::plugin::method::DELVE_OAUTH_FINISH;
pub const OAUTH_CLIENT_METADATA: &str = veles_types::plugin::method::DELVE_OAUTH_CLIENT_METADATA;
pub const OAUTH_LOGIN: &str = veles_types::plugin::method::DELVE_OAUTH_LOGIN;
pub const GROUPS_LIST: &str = veles_types::plugin::method::DELVE_GROUPS_LIST;
pub const GROUPS_INVITES: &str = veles_types::plugin::method::DELVE_GROUPS_INVITES;
pub const GROUPS_JOIN: &str = veles_types::plugin::method::DELVE_GROUPS_JOIN;
pub const GROUPS_FEED: &str = veles_types::plugin::method::DELVE_GROUPS_FEED;
pub const GROUPS_POST: &str = veles_types::plugin::method::DELVE_GROUPS_POST;
pub const NOTES_LIST: &str = veles_types::plugin::method::DELVE_NOTES_LIST;
pub const NOTES_GET: &str = veles_types::plugin::method::DELVE_NOTES_GET;
pub const NOTES_CREATE: &str = veles_types::plugin::method::DELVE_NOTES_CREATE;
pub const NOTES_UPDATE: &str = veles_types::plugin::method::DELVE_NOTES_UPDATE;
pub const NOTES_DELETE: &str = veles_types::plugin::method::DELVE_NOTES_DELETE;

/// Every delve.* service name (the manifest declares these).
pub const ALL: &[&str] = &[
    OAUTH_STATUS,
    OAUTH_BEGIN,
    OAUTH_FINISH,
    OAUTH_CLIENT_METADATA,
    OAUTH_LOGIN,
    GROUPS_LIST,
    GROUPS_INVITES,
    GROUPS_JOIN,
    GROUPS_FEED,
    GROUPS_POST,
    NOTES_LIST,
    NOTES_GET,
    NOTES_CREATE,
    NOTES_UPDATE,
    NOTES_DELETE,
];

/// The PDS public origin the OAuth session runs against (the issuer). The
/// loopback `pds_url` is not the issuer — DPoP htu and the PAR/token URLs
/// are built on the public URL. Falls back to pds_url when unset.
fn issuer_of(cfg: &AtprotoConfig) -> String {
    cfg.public_url
        .clone()
        .unwrap_or_else(|| cfg.pds_url.clone())
        .trim_end_matches('/')
        .to_string()
}

/// Now as an RFC 3339 UTC timestamp (the record `createdAt` shape).
fn now_rfc3339() -> String {
    crate::post::format_epoch_pub(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    )
}

/// Load the OAuth session, or a structured refusal (no session yet).
fn load_session(state_dir: &Path) -> Result<OAuthSession> {
    oauth::load_session(state_dir)?
        .ok_or_else(|| anyhow!("no OAuth session is held; the operator runs /delve oauth login (headless, the bot's own password) or /delve oauth begin (browser consent) first"))
}

/// The https redirect (callback page) for the confidential client: the
/// config override, else `<metadata origin>/oauth/callback`.
fn redirect_of(cfg: &AtprotoConfig, client_id: &str) -> String {
    if let Some(r) = &cfg.delve_oauth_redirect {
        return r.clone();
    }
    match url::Url::parse(client_id) {
        Ok(u) => format!(
            "{}://{}/oauth/callback",
            u.scheme(),
            u.host_str().unwrap_or_default()
        ),
        Err(_) => format!("{}/oauth/callback", issuer_of(cfg)),
    }
}

/// Build the OAuth client for the configured mode: confidential
/// (private_key_jwt) when a metadata URL is set and a client key exists,
/// else the public loopback fallback. The client key is loaded from the
/// state dir (generated once by delve.oauth.client_metadata / begin).
fn oauth_client(cfg: &AtprotoConfig, state_dir: &Path) -> Result<OAuthClient> {
    let issuer = issuer_of(cfg);
    match &cfg.delve_oauth_client_metadata {
        Some(client_id) if client_id.starts_with("https://") => {
            let key = oauth::load_client_key(state_dir)?.ok_or_else(|| {
                anyhow!("confidential client configured but no client key; run delve.oauth.client_metadata to generate one and publish the metadata")
            })?;
            let redirect = redirect_of(cfg, client_id);
            Ok(OAuthClient::new_confidential(
                &issuer, client_id, &redirect, key,
            ))
        }
        _ => Ok(OAuthClient::new(&issuer)),
    }
}

/// The bot's DID for the headless OAuth consent. `cfg.bot_did` when set;
/// otherwise the adapter's logged-in session DID (createSession returns
/// it, authoritative); otherwise resolve the handle via the PDS. Never
/// empty — an empty `did` is what made the real vlpds consent 401. A
/// handle that does not resolve is a named error, not an empty did.
async fn resolve_bot_did(cfg: &AtprotoConfig) -> Result<String> {
    if !cfg.bot_did.is_empty() {
        return Ok(cfg.bot_did.clone());
    }
    if let Some(did) = crate::adapter::bot_did() {
        if !did.is_empty() {
            return Ok(did);
        }
    }
    // The adapter is not online (or holds no DID): resolve the handle.
    let client = crate::pds::PdsClient::login(
        &cfg.pds_url,
        crate::adapter::APPVIEW,
        &cfg.bot_handle,
        &cfg.app_password,
    )
    .await
    .context("opening a session to resolve the bot's DID")?;
    let did = client.did().to_string();
    if did.is_empty() {
        return Err(anyhow!(
            "could not resolve the bot's DID from its handle ({}); set platforms.atproto.bot_did",
            cfg.bot_handle
        ));
    }
    Ok(did)
}

/// The pre-flight gate for a Spaces-backed call. Probes the host once,
/// then checks the session + the needed scope. Returns the session to use
/// (refreshed if stale) or a refusal.
async fn gated_session(
    cfg: &AtprotoConfig,
    state_dir: &Path,
    needed_scope: Option<&str>,
) -> Result<(OAuthClient, OAuthSession)> {
    let client = oauth_client(cfg, state_dir)?;
    let mut session = load_session(state_dir)?;
    // Refresh a stale access token before the probe (the probe itself is a
    // space read, so it needs a live token).
    if session.access_stale(oauth::now_secs()) {
        session = client.refresh(&session).await?;
        oauth::save_session(state_dir, &session)?;
    }
    let mut sc = SpacesClient::new(&client, &mut session);
    let support = sc.probe_support().await;
    if let Some(refusal) = spaces::spaces_preflight(support, Some(&session), needed_scope) {
        return Err(anyhow!(refusal));
    }
    Ok((client, session))
}

/// Dispatch one delve.* service. `params` is the JSON body. Returns the
/// JSON answer or an error (the adapter wraps it as an RpcError).
///
/// `limits` is the Town write-limits store (T4), the adapter's cell. The
/// Spaces WRITES (groups.post, notes.create/update/delete) pass the same
/// quota + pause gate `delve.write` does (X3/F3): a generic record write
/// to the Town PDS counts against the write quota, and a pause refuses it
/// with the reason. Reads stay ungated. `None` (the cell is not up yet,
/// before login) refuses a write as "not online yet" — never ungated.
pub async fn dispatch(
    method: &str,
    params: Value,
    cfg: &AtprotoConfig,
    state_dir: &Path,
    limits: Option<&crate::limits::Limits>,
) -> Result<Value> {
    let get = |k: &str| {
        params
            .get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    match method {
        OAUTH_STATUS => {
            let issuer = issuer_of(cfg);
            let mode = if cfg
                .delve_oauth_client_metadata
                .as_deref()
                .is_some_and(|u| u.starts_with("https://"))
            {
                "confidential"
            } else {
                "public-loopback"
            };
            match oauth::load_session(state_dir)? {
                Some(s) => {
                    let now = oauth::now_secs();
                    Ok(json!({
                        "held": true,
                        "did": s.did,
                        "scope": s.granted_scope,
                        "issuer": s.issuer,
                        "clientId": s.effective_client_id(),
                        "confidential": s.is_confidential(),
                        "mode": mode,
                        "accessExpiresAt": s.access_expires_at,
                        "sessionTotalSecs": s.session_total_secs(),
                        "refreshIdleSecs": s.refresh_idle_secs(),
                        "totalCapInSecs": s.total_cap_in(now),
                        "expiryAlert": s.expiry_alert(now),
                    }))
                }
                None => Ok(json!({"held": false, "issuer": issuer, "mode": mode})),
            }
        }
        OAUTH_CLIENT_METADATA => {
            // Generate the client key once (0600) and print the metadata
            // document for the operator to publish at the client_id URL.
            let client_id = match cfg.delve_oauth_client_metadata.clone() {
                Some(u) if u.starts_with("https://") => u,
                _ => return Err(anyhow!("set platforms.atproto.delve_oauth_client_metadata to the https metadata URL first")),
            };
            let scope = if get("scope").is_empty() {
                oauth::AGENT_SCOPES.to_string()
            } else {
                get("scope")
            };
            let (key, generated) = oauth::ensure_client_key(state_dir)?;
            let redirect = redirect_of(cfg, &client_id);
            let md = oauth::client_metadata(&client_id, &redirect, &scope, &key);
            // Record the published scope next to the key so a later begin
            // asking for more is refused here, not opaquely by vlpds (F2).
            oauth::record_published_scope(state_dir, &scope)?;
            Ok(json!({
                "client_id": client_id,
                "redirect_uri": redirect,
                "kid": key.kid,
                "generated": generated,
                "metadata": md,
                "note": "Publish `metadata` as application/json at the client_id URL (see deploy/atproto/). The private key stays in the state dir, 0600. The document's `scope` is what this client may ask for: a delve.oauth.begin asking for a wider scope is refused until you re-run this with the wider scope and republish.",
            }))
        }
        OAUTH_BEGIN => {
            let scope = if get("scope").is_empty() {
                oauth::AGENT_SCOPES.to_string()
            } else {
                get("scope")
            };
            let did = if get("did").is_empty() {
                cfg.bot_did.clone()
            } else {
                get("did")
            };
            let hint = if get("login_hint").is_empty() {
                cfg.bot_handle.clone()
            } else {
                get("login_hint")
            };
            // Confidential mode: refuse a begin that would fail opaquely at
            // vlpds — a freshly-generated key with nothing published (F1),
            // or a scope wider than the published one (F2).
            if cfg
                .delve_oauth_client_metadata
                .as_deref()
                .is_some_and(|u| u.starts_with("https://"))
            {
                oauth::begin_confidential_guard(state_dir, &scope)?;
            }
            let client = oauth_client(cfg, state_dir)?;
            let pending = client.begin(&did, &hint, &scope).await?;
            oauth::save_pending(state_dir, &pending)?;
            Ok(json!({
                "authorizeUrl": pending.authorize_url,
                "state": pending.state,
                "redirectUri": pending.redirect_uri,
                "clientId": pending.client_id,
                "note": "Open authorizeUrl in a browser, sign in as the bot, approve, then call delve.oauth.finish with the full address the browser ends on.",
            }))
        }
        OAUTH_FINISH => {
            let pending = oauth::take_pending(state_dir)?
                .ok_or_else(|| anyhow!("no pending sign-in; call delve.oauth.begin first"))?;
            let url = get("redirect_url");
            if url.is_empty() {
                return Err(anyhow!(
                    "redirect_url is required (the full address the browser ended on)"
                ));
            }
            let client = oauth_client(cfg, state_dir)?;
            let session = client.finish(&pending, &url).await?;
            oauth::save_session(state_dir, &session)?;
            Ok(
                json!({"did": session.did, "scope": session.granted_scope, "confidential": session.is_confidential(), "stored": true}),
            )
        }
        OAUTH_LOGIN => {
            // Headless consent as the bot, with its OWN stored main password.
            // The scope is the published client scope (never widened); the
            // confidential guard refuses an unpublished key or a wider scope.
            let scope = oauth::load_published_scope(state_dir)?
                .unwrap_or_else(|| oauth::AGENT_SCOPES.to_string());
            if cfg
                .delve_oauth_client_metadata
                .as_deref()
                .is_some_and(|u| u.starts_with("https://"))
            {
                oauth::begin_confidential_guard(state_dir, &scope)?;
            }
            // The password goes only to the bot's own issuer host. The
            // confidential client_id (the metadata URL) must be on the SAME
            // origin as the issuer the flow runs against; a metadata URL of
            // another origin is refused BEFORE any password is sent.
            if let Some(client_id) = cfg.delve_oauth_client_metadata.as_deref() {
                if client_id.starts_with("https://") {
                    let issuer = url::Url::parse(&issuer_of(cfg)).context("issuer URL")?;
                    let meta = url::Url::parse(client_id).context("client metadata URL")?;
                    if meta.origin() != issuer.origin() {
                        return Err(anyhow!(
                            "the client metadata URL is on another origin than the bot's issuer; \
                             the password would leave the issuer host — refused"
                        ));
                    }
                }
            }
            let client = oauth_client(cfg, state_dir)?;
            // Resolve the bot's DID when cfg.bot_did is unset (the VPS
            // config sets bot_handle only): the adapter's session DID, else
            // the handle. Never consent with an empty did.
            let did = resolve_bot_did(cfg).await?;
            let session = client
                .login(&did, &cfg.bot_handle, &scope, &cfg.app_password)
                .await?;
            oauth::save_session(state_dir, &session)?;
            Ok(json!({
                "did": session.did,
                "scope": session.granted_scope,
                "confidential": session.is_confidential(),
                "stored": true,
                "accessExpiresAt": session.access_expires_at,
            }))
        }
        GROUPS_LIST => {
            let (client, mut session) =
                gated_session(cfg, state_dir, Some("transition:generic")).await?;
            let host = group_host(cfg);
            let out = groups::list_groups(&client, &mut session, &host).await?;
            oauth::save_session(state_dir, &session)?;
            Ok(out)
        }
        GROUPS_INVITES => {
            let (client, mut session) = gated_session(
                cfg,
                state_dir,
                Some("space:org.atgrp.inbox?action=read&manage=create"),
            )
            .await?;
            let host = group_host(cfg);
            // Ensure the inbox exists, then read the invites.
            let mut sc = SpacesClient::new(&client, &mut session);
            sc.ensure_inbox().await?;
            let out = groups::actor_invites(&client, &mut session, &host).await?;
            oauth::save_session(state_dir, &session)?;
            Ok(out)
        }
        GROUPS_JOIN => {
            let group = get("group");
            if group.is_empty() {
                return Err(anyhow!("group (a DID) is required"));
            }
            // X3b: join IS a Town write - request_join carries content (a
            // `message`) and confirm_membership writes an org.atgrp.confirmation
            // record. It passes the same quota + pause gate as the notes
            // writes: ONE reservation per join call (the request and the
            // confirmation are one logical write). reserved_write releases the
            // slot if the request fails; a request that lands keeps it even
            // when the confirmation then fails (the call still returns Ok with
            // confirmed=false). Validation (group required) stays above.
            let invite = params.get("invite").and_then(Value::as_str);
            let message = params.get("message").and_then(Value::as_str);
            reserved_write(limits, None, None, async move {
                let needed =
                    "space:org.atgrp.members?authority=*&collection=org.atgrp.confirmation";
                let (client, mut session) = gated_session(cfg, state_dir, Some(needed)).await?;
                let host = group_host(cfg);
                let joined =
                    groups::request_join(&client, &mut session, &host, &group, invite, message)
                        .await?;
                let status = joined["status"].as_str().unwrap_or_default();
                let mut out = joined.clone();
                if status == "admitted" {
                    // Confirmed first, so the group as answered counts it.
                    let mut sc = SpacesClient::new(&client, &mut session);
                    let now = now_rfc3339();
                    match groups::confirm_membership(&mut sc, &group, &now).await {
                        Ok(_) => out["confirmed"] = json!(true),
                        Err(e) => {
                            out["confirmed"] = json!(false);
                            out["confirmationError"] = json!(format!("{e:#}"));
                        }
                    }
                }
                oauth::save_session(state_dir, &session)?;
                Ok(out)
            })
            .await
        }
        GROUPS_FEED => {
            let group = get("group");
            if group.is_empty() {
                return Err(anyhow!("group (a DID) is required"));
            }
            let (client, mut session) = gated_session(
                cfg,
                state_dir,
                Some("space:town.delve.space.feed?authority=*"),
            )
            .await?;
            let host = group_host(cfg);
            let view = groups::get_group(&client, &mut session, &host, &group).await?;
            let skey = groups::feed_skey_of(&view);
            let space = spaces::feed_space_uri(&group, &skey)?;
            let did = session.did.clone();
            let mut sc = SpacesClient::new(&client, &mut session);
            // The bot's OWN posts in the feed. Reading other members' repos
            // needs the credential chain (not built); say so plainly.
            let out = sc
                .list_records(
                    &space,
                    &did,
                    Some(&crate::network::Network::DELVE.post()),
                    Some(50),
                    None,
                )
                .await?;
            oauth::save_session(state_dir, &session)?;
            Ok(json!({
                "space": space.uri(),
                "records": out["records"],
                "note": "these are the bot's own posts in the group feed; reading other members' posts needs the space credential chain (not built in 0.3.0)",
            }))
        }
        GROUPS_POST => {
            let group = get("group");
            let text = get("text");
            if group.is_empty() || text.is_empty() {
                return Err(anyhow!("group (a DID) and text are required"));
            }
            // X3/F3: a group reply keys the per-thread cap on its root, the
            // way delve.write keys a reply on its target. The root uri rides
            // the params (no network read); strip any #cid fragment.
            let thread = params
                .get("reply")
                .and_then(|r| r.get("root"))
                .and_then(|root| root.get("uri"))
                .and_then(Value::as_str)
                .map(|u| u.split('#').next().unwrap_or(u).to_string());
            reserved_write(limits, thread.as_deref(), None, async {
                let (client, mut session) = gated_session(
                    cfg,
                    state_dir,
                    Some("space:town.delve.space.feed?authority=*"),
                )
                .await?;
                let host = group_host(cfg);
                let view = groups::get_group(&client, &mut session, &host, &group).await?;
                let skey = groups::feed_skey_of(&view);
                let space = spaces::feed_space_uri(&group, &skey)?;
                let now = now_rfc3339();
                let post_nsid = crate::network::Network::DELVE.post();
                let mut record = json!({"$type": post_nsid, "text": text, "createdAt": now});
                // A null reply reads as absent (never written as null).
                if let Some(reply) = params.get("reply").filter(|v| !v.is_null()) {
                    record["reply"] = reply.clone();
                }
                let mut sc = SpacesClient::new(&client, &mut session);
                let out = sc.create_record(&space, &post_nsid, record, None).await?;
                oauth::save_session(state_dir, &session)?;
                Ok(out)
            })
            .await
        }
        NOTES_LIST | NOTES_GET | NOTES_CREATE | NOTES_UPDATE | NOTES_DELETE => {
            notes_dispatch(method, &params, cfg, state_dir, limits).await
        }
        other => Err(anyhow!("unknown delve service: {other}")),
    }
}

/// The group host URL (config override, else the Delvetown default).
fn group_host(cfg: &AtprotoConfig) -> String {
    cfg.delve_group_host
        .clone()
        .unwrap_or_else(|| groups::GROUP_HOST_URL.to_string())
}

/// The agent-notes space URI: authority = the principal (the operator),
/// skey = the bot's DID. The principal's client creates it; the bot reads
/// and writes its own repo in it.
fn notes_space(cfg: &AtprotoConfig, session: &OAuthSession) -> Result<spaces::SpaceUri> {
    let principal = cfg
        .delve_principal
        .clone()
        .unwrap_or_else(|| cfg.operator_did.clone());
    if principal.is_empty() {
        return Err(anyhow!(
            "no principal configured (platforms.atproto.delve_principal or operator_did)"
        ));
    }
    spaces::agent_space_uri(&principal, &session.did)
}

async fn notes_dispatch(
    method: &str,
    params: &Value,
    cfg: &AtprotoConfig,
    state_dir: &Path,
    limits: Option<&crate::limits::Limits>,
) -> Result<Value> {
    let needed = "space:town.delve.space.agent?authority=*&collection=*";
    let get = |k: &str| {
        params
            .get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    // An optional field a caller sent as JSON null reads as ABSENT (the
    // module omits an absent optional, but a null must never be written
    // into the record — the live rc4 wake bug).
    let opt = |k: &str| params.get(k).filter(|v| !v.is_null()).cloned();
    // X3/F3: the note WRITES (create/update/delete) are generic record
    // writes to the Town PDS — they pass the same write-quota + pause gate
    // delve.write does, reserved BEFORE any network call. The reads
    // (list/get) stay ungated. A note names no thread or author.
    match method {
        NOTES_LIST | NOTES_GET => {
            let (client, mut session) = gated_session(cfg, state_dir, Some(needed)).await?;
            let space = notes_space(cfg, &session)?;
            let did = session.did.clone();
            let note_nsid = spaces::note_collection();
            let mut sc = SpacesClient::new(&client, &mut session);
            let out = match method {
                NOTES_LIST => {
                    sc.list_records(&space, &did, Some(&note_nsid), Some(50), None)
                        .await?
                }
                _ => {
                    let rkey = get("rkey");
                    if rkey.is_empty() {
                        return Err(anyhow!("rkey is required"));
                    }
                    sc.get_record(&space, &did, &note_nsid, &rkey).await?
                }
            };
            oauth::save_session(state_dir, &session)?;
            Ok(out)
        }
        NOTES_CREATE => {
            let text = get("text");
            if text.is_empty() {
                return Err(anyhow!("text is required"));
            }
            let title = params
                .get("title")
                .and_then(Value::as_str)
                .map(str::to_string);
            let tags = opt("tags");
            reserved_write(limits, None, None, async move {
                let (client, mut session) = gated_session(cfg, state_dir, Some(needed)).await?;
                let space = notes_space(cfg, &session)?;
                let note_nsid = spaces::note_collection();
                let now = now_rfc3339();
                let mut record = json!({"$type": note_nsid, "text": text, "createdAt": now});
                if let Some(t) = title {
                    record["title"] = json!(t);
                }
                if let Some(t) = tags {
                    record["tags"] = t;
                }
                let mut sc = SpacesClient::new(&client, &mut session);
                let out = sc.create_record(&space, &note_nsid, record, None).await?;
                oauth::save_session(state_dir, &session)?;
                Ok(out)
            })
            .await
        }
        NOTES_UPDATE => {
            let rkey = get("rkey");
            let text = get("text");
            if rkey.is_empty() || text.is_empty() {
                return Err(anyhow!("rkey and text are required"));
            }
            let title = params
                .get("title")
                .and_then(Value::as_str)
                .map(str::to_string);
            let tags = opt("tags");
            reserved_write(limits, None, None, async move {
                let (client, mut session) = gated_session(cfg, state_dir, Some(needed)).await?;
                let space = notes_space(cfg, &session)?;
                let note_nsid = spaces::note_collection();
                let now = now_rfc3339();
                let mut record = json!({"$type": note_nsid, "text": text, "createdAt": now});
                if let Some(t) = title {
                    record["title"] = json!(t);
                }
                if let Some(t) = tags {
                    record["tags"] = t;
                }
                let mut sc = SpacesClient::new(&client, &mut session);
                let out = sc.put_record(&space, &note_nsid, &rkey, record).await?;
                oauth::save_session(state_dir, &session)?;
                Ok(out)
            })
            .await
        }
        NOTES_DELETE => {
            let rkey = get("rkey");
            if rkey.is_empty() {
                return Err(anyhow!("rkey is required"));
            }
            reserved_write(limits, None, None, async move {
                let (client, mut session) = gated_session(cfg, state_dir, Some(needed)).await?;
                let space = notes_space(cfg, &session)?;
                let note_nsid = spaces::note_collection();
                let mut sc = SpacesClient::new(&client, &mut session);
                let out = sc.delete_record(&space, &note_nsid, &rkey).await?;
                oauth::save_session(state_dir, &session)?;
                Ok(out)
            })
            .await
        }
        _ => Err(anyhow!("unknown notes service")),
    }
}

/// X3/F3: reserve a Town write slot BEFORE any network call, the way
/// `delve.write` does. `None` (the limits cell is not up yet, before login)
/// refuses as "not online yet" — a Spaces write is never let through
/// ungated. `Some` checks the pause + the write quota (and the per-thread /
/// per-author caps when a thread/author is named) and reserves the slot
/// atomically; the refusal message is the store's own (the pause sentence
/// included), so every Town write path inherits the same text.
fn reserve_town_write(
    limits: Option<&crate::limits::Limits>,
    thread: Option<&str>,
    author: Option<&str>,
) -> Result<crate::limits::Reservation> {
    let limits = limits.ok_or_else(|| anyhow!("atproto not online yet"))?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    limits
        .check_and_reserve(crate::limits::Bucket::Write, thread, author, now)
        .map_err(|r| anyhow!("{}", r.message))
}

/// X3/F3: run a Spaces write body under a reserved Town-write slot. The
/// reservation is taken BEFORE the body runs (the body is a lazy async
/// block: gated_session's probe, get_group, the record call), so a pause or
/// a spent quota refuses before ANY network call. A body that fails releases
/// exactly its slot (R2/R3); one that lands keeps it as the count.
async fn reserved_write(
    limits: Option<&crate::limits::Limits>,
    thread: Option<&str>,
    author: Option<&str>,
    body: impl std::future::Future<Output = Result<Value>>,
) -> Result<Value> {
    // Reserve BEFORE the body runs: a pause or a spent quota refuses here,
    // before gated_session's probe or any record call touches the network.
    let reservation = reserve_town_write(limits, thread, author)?;
    match body.await {
        Ok(v) => Ok(v),
        Err(e) => {
            // The write failed: free exactly its slot (R2/R3). A write that
            // landed keeps its reservation as the count.
            if let Some(limits) = limits {
                limits.release(&reservation);
            }
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::{Bucket, Limits, LimitsConfig};
    use axum::{
        extract::State,
        http::{HeaderMap, StatusCode},
        routing::{get, post},
        Json, Router,
    };
    use std::sync::{Arc, Mutex};

    /// A combined PDS + group-host stub. The PDS answers the Spaces probe
    /// (listSpaces), service auth (getServiceAuth) and the record writes;
    /// the host answers getGroup. `fail_writes` makes createRecord/putRecord/
    /// deleteRecord answer 500 (the failed-PDS-call release test).
    #[derive(Clone, Default)]
    struct Stub {
        /// Every method seen, in order (PDS and host alike).
        seen: Arc<Mutex<Vec<String>>>,
        fail_writes: Arc<Mutex<bool>>,
        /// When set, the group host's requestJoin answers 500 (the
        /// failed-join release test).
        fail_join: Arc<Mutex<bool>>,
        /// The record bodies createRecord/putRecord received (the null-
        /// optional test asserts no `"tags": null` reaches the record).
        records: Arc<Mutex<Vec<Value>>>,
    }

    async fn stub() -> (String, String, Stub) {
        let st = Stub::default();
        let pds = Router::new()
            .route(
                "/xrpc/com.atproto.space.listSpaces",
                get(|State(s): State<Stub>| async move {
                    s.seen.lock().unwrap().push("listSpaces".into());
                    Json(json!({"spaces": []}))
                }),
            )
            .route(
                "/xrpc/com.atproto.server.getServiceAuth",
                get(|State(s): State<Stub>| async move {
                    s.seen.lock().unwrap().push("getServiceAuth".into());
                    Json(json!({"token": "service-token"}))
                }),
            )
            .route(
                "/xrpc/com.atproto.space.createRecord",
                post(|State(s): State<Stub>, body: String| async move {
                    s.seen.lock().unwrap().push("createRecord".into());
                    if *s.fail_writes.lock().unwrap() {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({"error":"Internal","message":"stub write failure"})),
                        );
                    }
                    let v: Value = serde_json::from_str(&body).unwrap_or_default();
                    s.records.lock().unwrap().push(v["record"].clone());
                    (
                        StatusCode::OK,
                        Json(json!({"uri": format!("{}/did:plc:bot/{}/3kabc", v["space"], v["collection"]), "cid": "bafycid"})),
                    )
                }),
            )
            .route(
                "/xrpc/com.atproto.space.putRecord",
                post(|State(s): State<Stub>, body: String| async move {
                    s.seen.lock().unwrap().push("putRecord".into());
                    if *s.fail_writes.lock().unwrap() {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({"error":"Internal","message":"stub write failure"})),
                        );
                    }
                    let v: Value = serde_json::from_str(&body).unwrap_or_default();
                    s.records.lock().unwrap().push(v["record"].clone());
                    (
                        StatusCode::OK,
                        Json(json!({"uri": format!("{}/did:plc:bot/{}/{}", v["space"], v["collection"], v["rkey"]), "cid": "bafycid"})),
                    )
                }),
            )
            .route(
                "/xrpc/com.atproto.space.deleteRecord",
                post(|State(s): State<Stub>| async move {
                    s.seen.lock().unwrap().push("deleteRecord".into());
                    if *s.fail_writes.lock().unwrap() {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({"error":"Internal","message":"stub write failure"})),
                        );
                    }
                    (StatusCode::OK, Json(json!({})))
                }),
            )
            .with_state(st.clone());
        let pl = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let paddr = pl.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(pl, pds).await.unwrap() });
        let host = Router::new()
            .route(
                "/xrpc/org.atgrp.internal.getGroup",
                get(|State(s): State<Stub>, headers: HeaderMap| async move {
                    s.seen.lock().unwrap().push("getGroup".into());
                    let _ = headers;
                    Json(json!({"spaces": [
                        {"uri": "at:space/did:web:groups.delve.town/town.delve.space.feed/general", "spaceType": "town.delve.space.feed"}
                    ]}))
                }),
            )
            .route(
                "/xrpc/org.atgrp.requestJoin",
                post(|State(s): State<Stub>, body: String| async move {
                    s.seen.lock().unwrap().push("requestJoin".into());
                    if *s.fail_join.lock().unwrap() {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({"error":"Internal","message":"stub join failure"})),
                        );
                    }
                    let _ = body;
                    (StatusCode::OK, Json(json!({"status": "admitted"})))
                }),
            )
            .with_state(st.clone());
        let hl = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let haddr = hl.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(hl, host).await.unwrap() });
        (format!("http://{paddr}"), format!("http://{haddr}"), st)
    }

    fn cfg(pds: &str, host: &str) -> AtprotoConfig {
        AtprotoConfig::from_section(
            &json!({
                "bot_handle": "bot.example",
                "bot_did": "did:plc:bot",
                "pds_url": pds,
                "public_url": pds,
                "operator_did": "did:plc:principal",
                "delve_group_host": host,
                "networks": ["delve"],
            }),
            Some("pw".into()),
        )
        .expect("not a config error")
        .expect("configured")
    }

    /// Write a live OAuth session (the one browser consent's result) into
    /// the state dir, so gated_session finds it and the probe passes.
    fn hold_session(state_dir: &Path, base: &str) {
        let key = crate::oauth::DpopKey::generate().unwrap();
        let s = OAuthSession {
            did: "did:plc:bot".into(),
            access_token: "access".into(),
            refresh_token: "refresh".into(),
            dpop_pkcs8_b64: crate::oauth::b64url(&key.pkcs8_for_test()),
            asked_scope: crate::oauth::AGENT_SCOPES.into(),
            granted_scope: crate::oauth::AGENT_SCOPES.into(),
            issuer: base.into(),
            client_id: String::new(),
            access_expires_at: crate::oauth::now_secs() + 900,
            created_at: crate::oauth::now_secs(),
            updated_at: crate::oauth::now_secs(),
        };
        oauth::save_session(state_dir, &s).unwrap();
    }

    fn limits(dir: &Path, cfg: LimitsConfig) -> Limits {
        Limits::load(dir.join("delve-limits.json"), cfg)
    }

    fn now() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    /// X3/F3 (a): a PAUSED Town refuses every Spaces write with the pause
    /// reason, BEFORE any network call. The stub sees nothing.
    #[tokio::test]
    async fn a_paused_town_refuses_group_and_note_writes_before_any_network() {
        let (pds, host, st) = stub().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg(&pds, &host);
        hold_session(dir.path(), &pds);
        let l = limits(dir.path(), LimitsConfig::default());
        l.set_paused(Some("budget-spent".into()));
        let cases = [
            (
                GROUPS_POST,
                json!({"group": "did:web:groups.delve.town", "text": "hi"}),
            ),
            (NOTES_CREATE, json!({"text": "a note"})),
            (NOTES_UPDATE, json!({"rkey": "3kabc", "text": "edited"})),
            (NOTES_DELETE, json!({"rkey": "3kabc"})),
        ];
        for (method, params) in cases {
            let err = dispatch(method, params, &cfg, dir.path(), Some(&l))
                .await
                .expect_err("a paused Town refuses the write");
            let msg = format!("{err:#}");
            assert!(msg.contains("paused"), "{method}: {msg}");
            assert!(msg.contains("budget-spent"), "{method}: {msg}");
        }
        assert!(
            st.seen.lock().unwrap().is_empty(),
            "nothing reached the network: {:?}",
            st.seen.lock().unwrap()
        );
    }

    /// X3/F3 (b): with the hour's writes spent, a note create is refused
    /// with the quota sentence, before any network call.
    #[tokio::test]
    async fn a_spent_write_quota_refuses_a_note_create() {
        let (pds, host, st) = stub().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg(&pds, &host);
        hold_session(dir.path(), &pds);
        let l = limits(
            dir.path(),
            LimitsConfig {
                writes_per_hour: 1,
                ..Default::default()
            },
        );
        l.record(Bucket::Write, None, None, now());
        let err = dispatch(
            NOTES_CREATE,
            json!({"text": "one too many"}),
            &cfg,
            dir.path(),
            Some(&l),
        )
        .await
        .expect_err("the hourly write quota is spent");
        let msg = format!("{err:#}");
        assert!(msg.contains("hourly write quota"), "{msg}");
        assert!(
            st.seen.lock().unwrap().is_empty(),
            "nothing reached the network: {:?}",
            st.seen.lock().unwrap()
        );
    }

    /// X3/F3: before the limits cell is up (None), a Spaces write refuses
    /// as "not online yet" — never let through ungated.
    #[tokio::test]
    async fn a_spaces_write_before_online_refuses_not_online() {
        let (pds, host, st) = stub().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg(&pds, &host);
        hold_session(dir.path(), &pds);
        for (method, params) in [
            (
                GROUPS_POST,
                json!({"group": "did:web:groups.delve.town", "text": "hi"}),
            ),
            (NOTES_CREATE, json!({"text": "a note"})),
        ] {
            let err = dispatch(method, params, &cfg, dir.path(), None)
                .await
                .expect_err("not online");
            assert!(format!("{err:#}").contains("not online yet"), "{method}");
        }
        assert!(
            st.seen.lock().unwrap().is_empty(),
            "nothing reached the network"
        );
    }

    /// X3/F3 (c): a failed PDS write releases the reservation — the slot is
    /// free again, so the next write lands. notes.create against a stub
    /// whose createRecord answers 500.
    #[tokio::test]
    async fn a_failed_pds_write_releases_the_reservation() {
        let (pds, host, st) = stub().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg(&pds, &host);
        hold_session(dir.path(), &pds);
        let l = limits(
            dir.path(),
            LimitsConfig {
                writes_per_hour: 1,
                ..Default::default()
            },
        );
        *st.fail_writes.lock().unwrap() = true;
        let err = dispatch(
            NOTES_CREATE,
            json!({"text": "will fail"}),
            &cfg,
            dir.path(),
            Some(&l),
        )
        .await
        .expect_err("the PDS write fails");
        assert!(format!("{err:#}").contains("createRecord"), "{err:#}");
        // The reservation was released: the hour's slot is free again.
        assert_eq!(
            l.quota(now()).writes_left_hour,
            1,
            "the failed write freed its slot"
        );
        // The next write lands (and is counted).
        *st.fail_writes.lock().unwrap() = false;
        dispatch(
            NOTES_CREATE,
            json!({"text": "will land"}),
            &cfg,
            dir.path(),
            Some(&l),
        )
        .await
        .expect("the slot is free after the release");
        assert_eq!(
            l.quota(now()).writes_left_hour,
            0,
            "the landed write is counted"
        );
    }

    /// X3/F3 (c, group arm): a failed group post releases its reservation too.
    #[tokio::test]
    async fn a_failed_group_post_releases_the_reservation() {
        let (pds, host, st) = stub().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg(&pds, &host);
        hold_session(dir.path(), &pds);
        let l = limits(
            dir.path(),
            LimitsConfig {
                writes_per_hour: 1,
                ..Default::default()
            },
        );
        *st.fail_writes.lock().unwrap() = true;
        let err = dispatch(
            GROUPS_POST,
            json!({"group": "did:web:groups.delve.town", "text": "will fail"}),
            &cfg,
            dir.path(),
            Some(&l),
        )
        .await
        .expect_err("the PDS write fails");
        assert!(format!("{err:#}").contains("createRecord"), "{err:#}");
        assert_eq!(
            l.quota(now()).writes_left_hour,
            1,
            "the failed group post freed its slot"
        );
        // The slot is genuinely free: a second group post lands and is counted.
        *st.fail_writes.lock().unwrap() = false;
        dispatch(
            GROUPS_POST,
            json!({"group": "did:web:groups.delve.town", "text": "will land"}),
            &cfg,
            dir.path(),
            Some(&l),
        )
        .await
        .expect("the slot is free after the release");
        assert_eq!(
            l.quota(now()).writes_left_hour,
            0,
            "the landed group post is counted"
        );
    }

    /// X3/F3: a group reply keys the per-thread cap on its ROOT — a second
    /// reply to the same root is refused, a different root is free.
    #[tokio::test]
    async fn a_group_reply_keys_the_per_thread_cap_on_the_root() {
        let (pds, host, _st) = stub().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg(&pds, &host);
        hold_session(dir.path(), &pds);
        let l = limits(
            dir.path(),
            LimitsConfig {
                writes_per_hour: 100,
                writes_per_day: 100,
                per_thread_per_day: 1,
                ..Default::default()
            },
        );
        let root = "at:space/did:web:groups.delve.town/town.delve.space.feed/general/did:plc:x/town.delve.feed.post/root";
        let reply = json!({"root": {"uri": root, "cid": "bafyroot"}, "parent": {"uri": root, "cid": "bafyroot"}});
        dispatch(
            GROUPS_POST,
            json!({"group": "did:web:groups.delve.town", "text": "first", "reply": reply}),
            &cfg,
            dir.path(),
            Some(&l),
        )
        .await
        .expect("the first reply lands");
        let err = dispatch(
            GROUPS_POST,
            json!({"group": "did:web:groups.delve.town", "text": "second", "reply": reply}),
            &cfg,
            dir.path(),
            Some(&l),
        )
        .await
        .expect_err("the per-thread cap refuses the second reply to the same root");
        assert!(format!("{err:#}").contains("per-thread"), "{err:#}");
        // A different root is free.
        let other = "at:space/did:web:groups.delve.town/town.delve.space.feed/general/did:plc:x/town.delve.feed.post/other";
        let reply2 = json!({"root": {"uri": other, "cid": "bafyother"}, "parent": {"uri": other, "cid": "bafyother"}});
        dispatch(
            GROUPS_POST,
            json!({"group": "did:web:groups.delve.town", "text": "elsewhere", "reply": reply2}),
            &cfg,
            dir.path(),
            Some(&l),
        )
        .await
        .expect("a different root is free");
    }

    /// Live bug 1 (rc4): a caller may send an optional note/group field as
    /// JSON null (the module used to forward `get(k)` = Null for an absent
    /// key). A null tags/title/reply must read as ABSENT — never written
    /// into the record as `"tags": null` (the PDS lexicon would reject it,
    /// and the note would carry a null the reader did not ask for).
    #[tokio::test]
    async fn a_null_optional_note_or_group_field_is_absent_not_written() {
        let (pds, host, st) = stub().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg(&pds, &host);
        hold_session(dir.path(), &pds);
        let l = limits(dir.path(), LimitsConfig::default());
        // A note create with null title/tags: the record carries neither.
        dispatch(
            NOTES_CREATE,
            json!({"text": "a note", "title": null, "tags": null}),
            &cfg,
            dir.path(),
            Some(&l),
        )
        .await
        .expect("the note lands");
        // A note update with null title/tags: same.
        dispatch(
            NOTES_UPDATE,
            json!({"rkey": "3kabc", "text": "edited", "title": null, "tags": null}),
            &cfg,
            dir.path(),
            Some(&l),
        )
        .await
        .expect("the update lands");
        // A group post with a null reply: the record carries no reply.
        dispatch(
            GROUPS_POST,
            json!({"group": "did:web:groups.delve.town", "text": "hi", "reply": null}),
            &cfg,
            dir.path(),
            Some(&l),
        )
        .await
        .expect("the group post lands");
        let records = st.records.lock().unwrap();
        assert_eq!(records.len(), 3, "all three writes reached the PDS");
        for rec in records.iter() {
            assert!(
                rec.get("tags").is_none(),
                "a null tags must be absent, not written: {rec}"
            );
            assert!(
                rec.get("title").is_none(),
                "a null title must be absent, not written: {rec}"
            );
            assert!(
                rec.get("reply").is_none(),
                "a null reply must be absent, not written: {rec}"
            );
        }
    }

    /// X3/F3: a note create that LANDS is counted against the write quota.
    #[tokio::test]
    async fn a_landed_note_create_is_counted() {
        let (pds, host, _st) = stub().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg(&pds, &host);
        hold_session(dir.path(), &pds);
        let l = limits(dir.path(), LimitsConfig::default());
        assert_eq!(l.quota(now()).writes_left_hour, 16);
        dispatch(
            NOTES_CREATE,
            json!({"text": "a note"}),
            &cfg,
            dir.path(),
            Some(&l),
        )
        .await
        .expect("the note lands");
        assert_eq!(
            l.quota(now()).writes_left_hour,
            15,
            "the landed note is counted"
        );
    }

    /// X3/F3: reads stay ungated — a paused Town still lists/gets notes.
    #[tokio::test]
    async fn reads_stay_ungated_while_paused() {
        let (pds, host, st) = stub().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg(&pds, &host);
        hold_session(dir.path(), &pds);
        let l = limits(dir.path(), LimitsConfig::default());
        l.set_paused(Some("budget-spent".into()));
        // list/get reach the network (the stub answers listRecords/getRecord
        // are not routed here, so they 404 — but the point is the gate did
        // NOT refuse them: the error is a network/404 one, not the pause).
        let err = dispatch(NOTES_LIST, json!({}), &cfg, dir.path(), Some(&l))
            .await
            .expect_err("the stub has no listRecords route");
        let msg = format!("{err:#}");
        assert!(!msg.contains("paused"), "a read is not pause-gated: {msg}");
        assert!(
            st.seen.lock().unwrap().iter().any(|m| m == "listSpaces"),
            "the read reached the network (the probe ran)"
        );
    }

    /// X3b (a): a PAUSED Town refuses groups.join with the pause reason,
    /// BEFORE any network call. join is a Town write (request_join carries
    /// content, confirm_membership writes a record), so it passes the same
    /// gate. The stub sees nothing - no probe, no requestJoin, no host call.
    #[tokio::test]
    async fn a_paused_town_refuses_group_join_before_any_network() {
        let (pds, host, st) = stub().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg(&pds, &host);
        hold_session(dir.path(), &pds);
        let l = limits(dir.path(), LimitsConfig::default());
        l.set_paused(Some("budget-spent".into()));
        let err = dispatch(
            GROUPS_JOIN,
            json!({"group": "did:web:groups.delve.town", "message": "let me in"}),
            &cfg,
            dir.path(),
            Some(&l),
        )
        .await
        .expect_err("a paused Town refuses the join");
        let msg = format!("{err:#}");
        assert!(msg.contains("paused"), "{msg}");
        assert!(msg.contains("budget-spent"), "{msg}");
        assert!(
            st.seen.lock().unwrap().is_empty(),
            "nothing reached the network: {:?}",
            st.seen.lock().unwrap()
        );
    }

    /// X3b (b): a failed request_join (the host answers 500) releases the
    /// reservation — the slot is free again, so the next join lands.
    #[tokio::test]
    async fn a_failed_group_join_releases_the_reservation() {
        let (pds, host, st) = stub().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg(&pds, &host);
        hold_session(dir.path(), &pds);
        let l = limits(
            dir.path(),
            LimitsConfig {
                writes_per_hour: 1,
                ..Default::default()
            },
        );
        *st.fail_join.lock().unwrap() = true;
        let err = dispatch(
            GROUPS_JOIN,
            json!({"group": "did:web:groups.delve.town"}),
            &cfg,
            dir.path(),
            Some(&l),
        )
        .await
        .expect_err("the join request fails");
        assert!(format!("{err:#}").contains("requestJoin"), "{err:#}");
        // The reservation was released: the hour's slot is free again.
        assert_eq!(
            l.quota(now()).writes_left_hour,
            1,
            "the failed join freed its slot"
        );
        // The next join lands (and is counted).
        *st.fail_join.lock().unwrap() = false;
        dispatch(
            GROUPS_JOIN,
            json!({"group": "did:web:groups.delve.town"}),
            &cfg,
            dir.path(),
            Some(&l),
        )
        .await
        .expect("the slot is free after the release");
        assert_eq!(
            l.quota(now()).writes_left_hour,
            0,
            "the landed join is counted"
        );
    }

    /// X3b: a join whose request lands but whose confirmation fails still
    /// returns Ok (confirmed=false) and KEEPS the slot — the request is the
    /// write that landed; one reservation per join call, not two.
    #[tokio::test]
    async fn a_join_with_failed_confirmation_keeps_the_slot() {
        let (pds, host, st) = stub().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg(&pds, &host);
        hold_session(dir.path(), &pds);
        let l = limits(
            dir.path(),
            LimitsConfig {
                writes_per_hour: 1,
                ..Default::default()
            },
        );
        // requestJoin succeeds (admitted); the confirmation putRecord fails.
        *st.fail_writes.lock().unwrap() = true;
        let out = dispatch(
            GROUPS_JOIN,
            json!({"group": "did:web:groups.delve.town"}),
            &cfg,
            dir.path(),
            Some(&l),
        )
        .await
        .expect("the request landed, so the call returns Ok");
        assert_eq!(out["status"], "admitted");
        assert_eq!(out["confirmed"], false, "the confirmation failed");
        // The slot is KEPT (the request landed): the hour is spent.
        assert_eq!(
            l.quota(now()).writes_left_hour,
            0,
            "the landed request keeps its slot even though the confirmation failed"
        );
    }

    /// T9 login: a client metadata URL on ANOTHER origin than the issuer is
    /// refused BEFORE any password is sent. The stub issuer records that it
    /// never received the password.
    #[tokio::test]
    async fn a_login_refuses_a_foreign_metadata_origin_before_any_password() {
        // A stub issuer that records whether a sign-in password arrived.
        let saw_password = Arc::new(Mutex::new(false));
        let sp = saw_password.clone();
        let app = Router::new().route(
            "/oauth/authorize/sign-in",
            post(move |body: String| {
                let sp = sp.clone();
                async move {
                    if body.contains("password=") && !body.contains("password=&") {
                        *sp.lock().unwrap() = true;
                    }
                    axum::http::StatusCode::OK
                }
            }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let issuer = format!("http://{addr}");

        let dir = tempfile::tempdir().unwrap();
        // The issuer is the stub; the metadata URL is on a FOREIGN origin.
        let mut c = cfg(&issuer, &issuer);
        c.delve_oauth_client_metadata =
            Some("https://evil.example/.well-known/oauth-client-metadata.json".into());
        // A published scope + client key so the confidential guard passes
        // and the same-origin guard is the one that fires.
        crate::oauth::ensure_client_key(dir.path()).unwrap();
        crate::oauth::record_published_scope(dir.path(), crate::oauth::AGENT_SCOPES).unwrap();
        let err = dispatch(OAUTH_LOGIN, json!({}), &c, dir.path(), None)
            .await
            .expect_err("a foreign metadata origin must be refused");
        assert!(
            err.to_string().contains("another origin"),
            "the same-origin guard must fire: {err}"
        );
        assert!(
            !*saw_password.lock().unwrap(),
            "the password was sent before the same-origin refusal"
        );
        // No session was stored.
        assert!(crate::oauth::load_session(dir.path()).unwrap().is_none());
    }

    /// The VPS config sets bot_handle but NOT bot_did. The login must
    /// resolve the DID (here via createSession, the adapter being offline
    /// in-process) and the finish account check then passes — never an
    /// empty did (the live 401 bug). RED on 918e0b39 (did="" -> 401).
    #[tokio::test]
    async fn a_login_resolves_the_bot_did_when_cfg_bot_did_is_empty() {
        let (base, st) = crate::oauth::tests::stub_login().await;
        *st.password.lock().unwrap() = "pw".into();
        *st.sub.lock().unwrap() = "did:plc:bot".into();
        // createSession on the same stub answers the DID (the handle path).
        let app = Router::new().route(
            "/xrpc/com.atproto.server.createSession",
            post(|| async {
                Json(serde_json::json!({
                    "did": "did:plc:bot", "handle": "bot.example",
                    "accessJwt": "a", "refreshJwt": "r"
                }))
            }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let pds_addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let pds = format!("http://{pds_addr}");

        let dir = tempfile::tempdir().unwrap();
        // bot_did UNSET (empty); the issuer is the login stub, the PDS the
        // createSession stub.
        let mut c = cfg(&pds, &pds);
        c.bot_did = String::new();
        c.public_url = Some(base.clone());
        crate::oauth::ensure_client_key(dir.path()).unwrap();
        crate::oauth::record_published_scope(dir.path(), crate::oauth::AGENT_SCOPES).unwrap();
        let out = dispatch(OAUTH_LOGIN, json!({}), &c, dir.path(), None)
            .await
            .expect("the login resolves the DID and consents");
        assert_eq!(out["did"], "did:plc:bot", "the resolved DID is the account");
        assert_eq!(out["stored"], true);
        // The session is stored, and its DID is the resolved one (the
        // finish account check passed).
        let loaded = crate::oauth::load_session(dir.path()).unwrap().unwrap();
        assert_eq!(loaded.did, "did:plc:bot");
    }
}
