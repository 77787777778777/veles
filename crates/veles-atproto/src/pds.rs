//! The PDS XRPC client: session lifecycle, posting, blob upload,
//! notifications, identity resolution, and the operator's social graph.
//!
//! One client per adapter, holding the bot's session tokens behind a lock
//! and refreshing the access JWT before it expires. Every mutating call
//! goes to our OWN PDS (`pds_url`) — the bot's repo lives there. Read-only
//! AppView/graph calls (resolveHandle, getFollows/getFollowers) go to the
//! public AppView, because the operator's account does NOT live on our
//! PDS — its graph is an AppView question, not a PDS question.

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use std::sync::Mutex;

/// A live atproto session (the createSession/refreshSession shape).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Session {
    #[serde(rename = "accessJwt")]
    access_jwt: String,
    #[serde(rename = "refreshJwt")]
    refresh_jwt: String,
    #[serde(default)]
    did: String,
    #[serde(default)]
    handle: String,
}

/// The XRPC client. Cheap to clone (shares the session + http handle).
#[derive(Clone)]
pub struct PdsClient {
    base: String,
    appview: String,
    http: reqwest::Client,
    session: std::sync::Arc<Mutex<Session>>,
    /// The bot account's DID (the session's, authoritative).
    did: String,
    /// The app-password credential, kept so a REVOKED refresh token can be
    /// recovered by signing in again (createSession), not just refreshed
    /// (PLAN-delve-town maintainer mail m95937e0). Never logged.
    credential: Option<(String, String)>,
    /// When a sign-in may next run: ≤1/min, and a 429's Retry-After pushes
    /// it out. Shared across clones so concurrent callers rate-limit
    /// together. `None` = a sign-in may run now.
    signin_after: std::sync::Arc<Mutex<Option<std::time::Instant>>>,
}

impl PdsClient {
    /// Open a session with the app password. `base` is the PDS URL
    /// (`http://127.0.0.1:2583` co-located, or the public URL).
    pub async fn login(
        base: &str,
        appview: &str,
        identifier: &str,
        password: &str,
    ) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            // The notification poll calls the PDS every 30 s. A pooled
            // keep-alive connection the PDS closed in the meantime fails
            // the NEXT send ("error sending request") — live, every
            // second poll since at least 2026-10-09 19:38 — and the retry
            // 30 s later opens a fresh one and works. Idle connections
            // are dropped well inside the poll period instead.
            .pool_idle_timeout(std::time::Duration::from_secs(10))
            .build()?;
        let url = format!(
            "{}/xrpc/com.atproto.server.createSession",
            base.trim_end_matches('/')
        );
        let resp = http
            .post(&url)
            .json(&serde_json::json!({ "identifier": identifier, "password": password }))
            .send()
            .await
            .context("createSession send")?;
        if !resp.status().is_success() {
            let code = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!("createSession {code}: {body}"));
        }
        let session: Session = resp.json().await.context("createSession parse")?;
        let did = session.did.clone();
        tracing::info!("atproto: session as {} ({did})", session.handle);
        Ok(Self {
            base: base.trim_end_matches('/').to_string(),
            appview: appview.trim_end_matches('/').to_string(),
            http,
            session: std::sync::Arc::new(Mutex::new(session)),
            did,
            credential: Some((identifier.to_string(), password.to_string())),
            // A sign-in just ran; the next may not run for a minute.
            signin_after: std::sync::Arc::new(Mutex::new(Some(
                std::time::Instant::now() + std::time::Duration::from_secs(60),
            ))),
        })
    }

    /// A client with no session, pointed at a port nothing listens on:
    /// every call fails at once, which is what a test of the paths that
    /// must decide WITHOUT the network wants.
    #[cfg(test)]
    pub fn offline() -> Self {
        Self {
            base: "http://127.0.0.1:0".into(),
            appview: "http://127.0.0.1:0".into(),
            http: reqwest::Client::new(),
            session: std::sync::Arc::new(Mutex::new(Session {
                access_jwt: String::new(),
                refresh_jwt: String::new(),
                did: String::new(),
                handle: String::new(),
            })),
            did: "did:plc:bot".into(),
            credential: None,
            signin_after: std::sync::Arc::new(Mutex::new(None)),
        }
    }

    /// The bot account's DID.
    pub fn did(&self) -> &str {
        &self.did
    }

    /// Test-only: clear the sign-in rate limit so a recovery test need not
    /// wait out the minute a real login holds. Production never calls this.
    #[cfg(test)]
    fn reset_signin_rate(&self) {
        *self.signin_after.lock().unwrap() = None;
    }

    /// The public URL at which a blob CID is served from this PDS.
    ///
    /// `com.atproto.sync.getBlob` reads by (did, cid) with NO session —
    /// a blob is content-addressed public bytes, so the link the Bluesky
    /// surface posts for a withheld/elided `/tcl` result is just this
    /// endpoint. The PDS base here is the LOOPBACK the adapter posts
    /// through, so the public hostname must come from config; the caller
    /// (the atproto adapter) substitutes it.
    pub fn blob_url(&self, public_base: &str, cid: &str) -> String {
        format!(
            "{}/xrpc/com.atproto.sync.getBlob?did={}&cid={}",
            public_base.trim_end_matches('/'),
            self.did,
            cid
        )
    }

    fn access_token(&self) -> String {
        self.session.lock().unwrap().access_jwt.clone()
    }

    /// Refresh the access JWT from the refresh JWT. Called on a 401/400
    /// ExpiredToken; the caller retries once after this.
    ///
    /// A REVOKED refresh token (401, or 400 InvalidToken/ExpiredToken on
    /// refreshSession itself) cannot be refreshed — recover by signing in
    /// again with the app password (createSession), rate-limited (≤1/min,
    /// honouring a 429's Retry-After). The caller then retries the call
    /// once with the fresh session (maintainer mail m95937e0).
    async fn refresh(&self) -> Result<()> {
        let refresh = self.session.lock().unwrap().refresh_jwt.clone();
        let url = format!("{}/xrpc/com.atproto.server.refreshSession", self.base);
        let resp = self
            .http
            .post(&url)
            .bearer_auth(&refresh)
            .send()
            .await
            .context("refreshSession send")?;
        let status = resp.status();
        if status.is_success() {
            let fresh: Session = resp.json().await.context("refreshSession parse")?;
            *self.session.lock().unwrap() = fresh;
            return Ok(());
        }
        let body = resp.text().await.unwrap_or_default();
        if token_revoked(status, &body) {
            // The refresh token is dead: sign in again rather than fail.
            return self.recreate_session().await;
        }
        Err(anyhow!("refreshSession {status}: {body}"))
    }

    /// Sign in again with the stored app password, recovering a revoked
    /// session. Rate-limited: at most one sign-in a minute, and a 429's
    /// `Retry-After` pushes the next attempt out. The credential is never
    /// logged; only the outcome is.
    async fn recreate_session(&self) -> Result<()> {
        let Some((identifier, password)) = self.credential.clone() else {
            return Err(anyhow!(
                "the refresh token is revoked and no app password is held to sign in again"
            ));
        };
        // Rate limit: refuse if a sign-in ran within the minute, or a 429
        // told us to wait longer. The caller rides the next tick.
        {
            let guard = self.signin_after.lock().unwrap();
            if let Some(after) = *guard {
                let now = std::time::Instant::now();
                if now < after {
                    let wait = (after - now).as_secs().max(1);
                    return Err(anyhow!(
                        "sign-in rate-limited: next createSession in {wait}s (refresh token revoked)"
                    ));
                }
            }
        }
        let url = format!("{}/xrpc/com.atproto.server.createSession", self.base);
        let resp = self
            .http
            .post(&url)
            .json(&serde_json::json!({ "identifier": identifier, "password": password }))
            .send()
            .await
            .context("createSession send")?;
        let status = resp.status();
        // Whatever the answer, a sign-in was attempted: hold the next one
        // off for a minute (a 429's Retry-After overrides, longer).
        let retry_after = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        let hold = std::time::Duration::from_secs(retry_after.unwrap_or(60).max(60));
        *self.signin_after.lock().unwrap() = Some(std::time::Instant::now() + hold);
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!("createSession {status}: {body}"));
        }
        let fresh: Session = resp.json().await.context("createSession parse")?;
        tracing::info!(
            "atproto: re-signed in after a revoked refresh token ({})",
            fresh.did
        );
        *self.session.lock().unwrap() = fresh;
        Ok(())
    }

    /// POST an authed XRPC procedure, refreshing once on an expired token.
    /// The proxy is derived from the method (the Bluesky AppView for an
    /// `app.bsky.*` call); a caller that needs another network's AppView
    /// uses [`PdsClient::procedure`] with an explicit proxy.
    async fn post(&self, method: &str, body: &serde_json::Value) -> Result<serde_json::Value> {
        self.procedure(
            method,
            body,
            crate::network::Network::BLUESKY.proxy_for(method),
        )
        .await
    }

    /// GET an authed XRPC query on our own PDS, refreshing once.
    async fn get(&self, method: &str, params: &[(&str, &str)]) -> Result<serde_json::Value> {
        self.query(
            method,
            params,
            crate::network::Network::BLUESKY.proxy_for(method),
        )
        .await
    }

    /// One authed XRPC procedure with an EXPLICIT `atproto-proxy` target
    /// (PLAN-delve-town.md §4.1): the generic write path the Town's
    /// `town.delve.*` methods go through, proxied to the Town AppView.
    /// `proxy = None` sends no proxy header (a `com.atproto.*` method the
    /// PDS serves itself). Refreshes once on an expired token, like every
    /// authed call.
    pub async fn procedure(
        &self,
        nsid: &str,
        body: &serde_json::Value,
        proxy: Option<&str>,
    ) -> Result<serde_json::Value> {
        self.send_authed(nsid, proxy, |http, url| http.post(url).json(body))
            .await
    }

    /// One authed XRPC query with an EXPLICIT `atproto-proxy` target: the
    /// generic read path for a network's AppView methods (the Town's
    /// `town.delve.feed.getTimeline`, `getPostThread`, …). Params are
    /// `(key, value)` pairs in order; a key may repeat (an array param).
    pub async fn query(
        &self,
        nsid: &str,
        params: &[(&str, &str)],
        proxy: Option<&str>,
    ) -> Result<serde_json::Value> {
        self.send_authed(nsid, proxy, |http, url| http.get(url).query(params))
            .await
    }

    /// One authed XRPC call on our own PDS. An AppView method is the
    /// AppView's, which the PDS only proxies when told where to: without
    /// `atproto-proxy` (and with no default AppView configured) vlpds
    /// answered every notification poll "400 No service configured" —
    /// 1,362 times on the live node, so the backstop never ran. `proxy`
    /// is the target the caller chose (the method's network AppView, or
    /// None for a PDS-local method).
    ///
    /// An expired access token is refreshed once and the call retried.
    /// atproto says EXPIRED with `400 {"error":"ExpiredToken"}`, not 401;
    /// checking only 401 left a session dead after its token's lifetime.
    async fn send_authed(
        &self,
        method: &str,
        proxy: Option<&str>,
        build: impl Fn(&reqwest::Client, String) -> reqwest::RequestBuilder,
    ) -> Result<serde_json::Value> {
        let url = format!("{}/xrpc/{method}", self.base);
        let mut refreshed = false;
        loop {
            let mut req = build(&self.http, url.clone()).bearer_auth(self.access_token());
            if let Some(proxy) = proxy {
                req = req.header("atproto-proxy", proxy);
            }
            let resp = req.send().await.with_context(|| format!("{method} send"))?;
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            if status.is_success() {
                // A procedure may answer 200 with NO body
                // (`app.bsky.notification.updateSeen` does): that is
                // success, not a parse error — parsing it failed every
                // poll's last step once the AppView was reachable.
                if text.trim().is_empty() {
                    return Ok(serde_json::Value::Null);
                }
                return serde_json::from_str(&text).with_context(|| format!("{method} parse"));
            }
            if !refreshed && token_expired(status, &text) {
                self.refresh().await?;
                refreshed = true;
                continue;
            }
            return Err(anyhow!("{method} {status}: {text}"));
        }
    }

    // ── posting ────────────────────────────────────────────────────────

    /// Create a post in the network's collection (`app.bsky.feed.post` /
    /// `town.delve.feed.post`). `record` is the full post body the caller
    /// assembled (text, createdAt, facets, reply, embed). Returns the
    /// created `{uri, cid}`.
    pub async fn create_post(
        &self,
        net: crate::network::Network,
        record: serde_json::Value,
    ) -> Result<(String, String)> {
        let body = serde_json::json!({
            "repo": self.did,
            "collection": net.post(),
            "record": record,
        });
        let out = self.post("com.atproto.repo.createRecord", &body).await?;
        let uri = out
            .get("uri")
            .and_then(|u| u.as_str())
            .unwrap_or_default()
            .to_string();
        let cid = out
            .get("cid")
            .and_then(|c| c.as_str())
            .unwrap_or_default()
            .to_string();
        Ok((uri, cid))
    }

    /// Like a post: the network's like collection with the subject's
    /// strong ref. Used as a cheap liveness ack — a mention from an
    /// authorised user gets a like the moment it's admitted, long before
    /// the (slow, image-generating) turn replies. A like failure must
    /// never block the turn: the caller logs and continues.
    pub async fn create_like(
        &self,
        net: crate::network::Network,
        subject_uri: &str,
        subject_cid: &str,
    ) -> Result<()> {
        let now = crate::post::format_epoch_pub(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        );
        let like = net.like();
        let body = serde_json::json!({
            "repo": self.did,
            "collection": like,
            "record": {
                "$type": like,
                "subject": { "uri": subject_uri, "cid": subject_cid },
                "createdAt": now,
            },
        });
        self.post("com.atproto.repo.createRecord", &body).await?;
        Ok(())
    }

    /// Upload a blob for an image embed. Returns the blob metadata object.
    /// Caller enforces the ≤1MB size cap and strips EXIF BEFORE this.
    pub async fn upload_blob(&self, bytes: &[u8], mime: &str) -> Result<serde_json::Value> {
        let url = format!("{}/xrpc/com.atproto.repo.uploadBlob", self.base);
        let resp = self
            .http
            .post(&url)
            .bearer_auth(self.access_token())
            .header("Content-Type", mime)
            .body(bytes.to_vec())
            .send()
            .await
            .context("uploadBlob send")?;
        if !resp.status().is_success() {
            let code = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("uploadBlob {code}: {text}"));
        }
        let out: serde_json::Value = resp.json().await.context("uploadBlob parse")?;
        Ok(out.get("blob").cloned().unwrap_or(out))
    }

    /// Create an arbitrary record in the bot's own repo. `validate: false`:
    /// the caller's collection is not a known lexicon (the `/tcl` output
    /// pointer below), so schema validation would refuse it. Returns the
    /// created `{uri, cid}`; the rkey is the uri's last segment.
    pub async fn create_record_any(
        &self,
        collection: &str,
        record: serde_json::Value,
    ) -> Result<(String, String)> {
        let body = serde_json::json!({
            "repo": self.did,
            "collection": collection,
            "record": record,
            "validate": false,
        });
        let out = self.post("com.atproto.repo.createRecord", &body).await?;
        let uri = out
            .get("uri")
            .and_then(|u| u.as_str())
            .unwrap_or_default()
            .to_string();
        let cid = out
            .get("cid")
            .and_then(|c| c.as_str())
            .unwrap_or_default()
            .to_string();
        Ok((uri, cid))
    }

    /// Replace a whole record in the bot's own repo (`putRecord`), with
    /// an optional `swapRecord` CID for compare-and-swap: the write lands
    /// only if the record's current CID is the one read (PLAN-delve-town.md
    /// §4.2, the read-merge-write of the profile and the bot label).
    /// `swap = None` writes unconditionally (a fresh record). A mismatch
    /// answers `InvalidSwap`, surfaced as an error the caller re-reads on.
    /// Returns the written `{uri, cid}`.
    pub async fn put_record(
        &self,
        collection: &str,
        rkey: &str,
        record: serde_json::Value,
        swap: Option<&str>,
    ) -> Result<(String, String)> {
        let mut body = serde_json::json!({
            "repo": self.did,
            "collection": collection,
            "rkey": rkey,
            "record": record,
        });
        if let Some(cid) = swap {
            body["swapRecord"] = serde_json::json!(cid);
        }
        let out = self.post("com.atproto.repo.putRecord", &body).await?;
        let uri = out
            .get("uri")
            .and_then(|u| u.as_str())
            .unwrap_or_default()
            .to_string();
        let cid = out
            .get("cid")
            .and_then(|c| c.as_str())
            .unwrap_or_default()
            .to_string();
        Ok((uri, cid))
    }

    /// Delete a record from the bot's own repo by collection + rkey.
    pub async fn delete_record(&self, collection: &str, rkey: &str) -> Result<()> {
        let body = serde_json::json!({
            "repo": self.did,
            "collection": collection,
            "rkey": rkey,
        });
        self.post("com.atproto.repo.deleteRecord", &body).await?;
        Ok(())
    }

    /// The account's home timeline on a network (`<ns>.feed.getTimeline`),
    /// through that network's AppView proxy. `limit` and an optional
    /// `cursor` page it. The Town's timeline is `town.delve.feed.getTimeline`
    /// proxied to `did:web:api.delve.town#bsky_appview`.
    pub async fn get_timeline(
        &self,
        net: crate::network::Network,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<serde_json::Value> {
        let method = format!("{}.feed.getTimeline", net.ns);
        let lim = limit.to_string();
        let mut params: Vec<(&str, &str)> = vec![("limit", &lim)];
        if let Some(c) = cursor {
            params.push(("cursor", c));
        }
        self.query(&method, &params, Some(net.proxy)).await
    }

    /// Fetch a record (a post, to resolve a reply's root/parent refs).
    pub async fn get_record(
        &self,
        repo: &str,
        collection: &str,
        rkey: &str,
    ) -> Result<serde_json::Value> {
        self.get(
            "com.atproto.repo.getRecord",
            &[("repo", repo), ("collection", collection), ("rkey", rkey)],
        )
        .await
    }

    /// Fetch a record via the AppView — for repos we do NOT host (the
    /// common case: a stranger's or the operator's post on bsky.social).
    /// Our own PDS's `getRecord` only serves repos it hosts, so resolving
    /// a reply target that lives elsewhere MUST go through the AppView.
    pub async fn get_record_appview(
        &self,
        net: crate::network::Network,
        repo: &str,
        collection: &str,
        rkey: &str,
    ) -> Result<serde_json::Value> {
        // Bluesky reads go to the configured AppView (`self.appview`, the
        // public bsky.app by default, a local replica in tests); the Town
        // has its own public AppView. The record NSID is shared
        // (`com.atproto.repo.getRecord`) — only the host differs.
        let base = if net.key == crate::network::Network::BLUESKY.key {
            self.appview.as_str()
        } else {
            net.public_appview
        };
        self.appview_get(
            base,
            "com.atproto.repo.getRecord",
            &[("repo", repo), ("collection", collection), ("rkey", rkey)],
        )
        .await
    }

    /// One unauthenticated `com.atproto.repo.getRecord` at an ARBITRARY
    /// PDS base (not our own, not an AppView): the principal's own PDS,
    /// resolved from their PLC document. No AppView serves
    /// `link.ident.endorsement`, so the principal half of the ident.link
    /// pair reads from the principal's PDS directly (T9 fix). The error
    /// carries the XRPC name (`is_record_not_found` branches on it).
    pub async fn get_record_at(
        &self,
        base: &str,
        repo: &str,
        collection: &str,
        rkey: &str,
    ) -> Result<serde_json::Value> {
        self.appview_get(
            base,
            "com.atproto.repo.getRecord",
            &[("repo", repo), ("collection", collection), ("rkey", rkey)],
        )
        .await
    }

    /// One record by AT URI from the public AppView's record store, raw:
    /// `Ok(None)` when it is not there (deleted). No viewer is sent, so
    /// no block hides it — what a thread view reports as blocked reads
    /// here (the `repo.get_record` service).
    pub async fn get_record_public(
        &self,
        uri: &str,
    ) -> Result<Option<(Option<String>, serde_json::Value)>> {
        let (repo, collection, rkey) = veles_plugin_sdk::proto::at_uri_parts(uri)
            .ok_or_else(|| anyhow!("not one record's AT URI: {uri}"))?;
        let url = format!("{}/xrpc/com.atproto.repo.getRecord", self.appview);
        let resp = self
            .http
            .get(&url)
            .query(&[("repo", repo), ("collection", collection), ("rkey", rkey)])
            .send()
            .await
            .context("getRecord send")?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            if record_not_found(status, &body) {
                return Ok(None);
            }
            return Err(anyhow!("getRecord {status}: {body}"));
        }
        let mut out: serde_json::Value = resp.json().await?;
        let cid = out["cid"].as_str().map(str::to_string);
        Ok(Some((cid, out["value"].take())))
    }

    // ── notifications (the authoritative backstop lane) ────────────────

    /// Notifications for `reasons`, newest first. Served by our own PDS,
    /// which proxies the network's AppView. `reasons` is an array
    /// parameter: repeated, not one comma-joined value. The AppView
    /// answers only the reasons asked for, so a reason left out here is
    /// one the poll never sees.
    pub async fn list_notifications(
        &self,
        net: crate::network::Network,
        reasons: &[&str],
        limit: u32,
    ) -> Result<serde_json::Value> {
        let lim = limit.to_string();
        let mut q: Vec<(&str, &str)> = reasons.iter().map(|r| ("reasons", *r)).collect();
        q.push(("limit", &lim));
        self.query(&net.list_notifications_method(), &q, Some(net.proxy))
            .await
    }

    /// How `actor` and `other` relate, both directions, in one call
    /// (the network's `graph.getRelationships`; public AppView, no auth).
    pub async fn get_relationship(
        &self,
        net: crate::network::Network,
        actor: &str,
        other: &str,
    ) -> Result<serde_json::Value> {
        self.appview_get(
            net.public_appview,
            &net.get_relationships_method(),
            &[("actor", actor), ("others", other)],
        )
        .await
    }

    /// One actor's profile (the network's `actor.getProfile`; public
    /// AppView, no auth) — the verified handle a Jetstream event does not
    /// carry.
    pub async fn get_profile(
        &self,
        net: crate::network::Network,
        actor: &str,
    ) -> Result<serde_json::Value> {
        self.appview_get(
            net.public_appview,
            &net.get_profile_method(),
            &[("actor", actor)],
        )
        .await
    }

    /// Move the seen mark on the network's own notification table. Take
    /// `seen_at` BEFORE listing, not after, so anything indexed mid-loop
    /// stays unread for the next pass.
    pub async fn update_seen(&self, net: crate::network::Network, seen_at: &str) -> Result<()> {
        self.procedure(
            &net.update_seen_method(),
            &serde_json::json!({ "seenAt": seen_at }),
            Some(net.proxy),
        )
        .await?;
        Ok(())
    }

    // ── identity / graph (AppView, read-only) ──────────────────────────

    /// Resolve a handle to a DID. Public AppView; no auth needed.
    pub async fn resolve_handle(&self, handle: &str) -> Result<Option<String>> {
        let url = format!("{}/xrpc/com.atproto.identity.resolveHandle", self.appview);
        let resp = self
            .http
            .get(&url)
            .query(&[("handle", handle)])
            .send()
            .await
            .context("resolveHandle send")?;
        if resp.status() == reqwest::StatusCode::BAD_REQUEST {
            return Ok(None); // unknown handle renders as text, never a link
        }
        if !resp.status().is_success() {
            return Err(anyhow!(
                "resolveHandle {}: {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            ));
        }
        let out: serde_json::Value = resp.json().await?;
        Ok(out.get("did").and_then(|d| d.as_str()).map(str::to_string))
    }

    /// One page of the operator's follows (DIDs). AppView, read-only.
    /// Follows are shared (`app.bsky.graph.*`), so the Bluesky AppView
    /// answers for every network.
    pub async fn get_follows(
        &self,
        actor: &str,
        cursor: Option<&str>,
    ) -> Result<serde_json::Value> {
        let mut params = vec![("actor", actor), ("limit", "100")];
        if let Some(c) = cursor {
            params.push(("cursor", c));
        }
        let net = crate::network::Network::BLUESKY;
        self.appview_get(net.public_appview, &net.get_follows_method(), &params)
            .await
    }

    /// A post thread, via the network's AppView. Used to build the
    /// conversation context for a re-mention: the posts others made in the
    /// thread that never mentioned the bot (so never became turns) but the
    /// model should see to follow the conversation.
    pub async fn get_post_thread(
        &self,
        net: crate::network::Network,
        uri: &str,
        depth: u32,
    ) -> Result<serde_json::Value> {
        let d = depth.to_string();
        self.appview_get(
            net.public_appview,
            &net.get_post_thread_method(),
            &[("uri", uri), ("depth", &d), ("parentHeight", "80")],
        )
        .await
    }

    /// One AppView query AS THE BOT: through our own PDS with the bot's
    /// session, which proxies it (`atproto-proxy`) and signs it for the
    /// AppView. Unlike the public AppView calls here, the AppView answers
    /// a signed-in viewer: posts limited to signed-in users read, and the
    /// bot's blocks apply. The caller checks the method is a read. The
    /// proxy is the method's network AppView (Bluesky or the Town).
    pub async fn appview_query_as_bot(
        &self,
        method: &str,
        params: &[(String, String)],
    ) -> Result<serde_json::Value> {
        let borrowed: Vec<(&str, &str)> = params
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let proxy = crate::network::Network::BLUESKY
            .proxy_for(method)
            .or_else(|| crate::network::Network::DELVE.proxy_for(method));
        self.query(method, &borrowed, proxy).await
    }

    /// One page of an account's followers (DIDs). AppView, read-only.
    /// Followers are shared (`app.bsky.graph.*`), so the Bluesky AppView
    /// answers for every network.
    pub async fn get_followers(
        &self,
        actor: &str,
        cursor: Option<&str>,
    ) -> Result<serde_json::Value> {
        let mut params = vec![("actor", actor), ("limit", "100")];
        if let Some(c) = cursor {
            params.push(("cursor", c));
        }
        let net = crate::network::Network::BLUESKY;
        self.appview_get(net.public_appview, &net.get_followers_method(), &params)
            .await
    }

    async fn appview_get(
        &self,
        base: &str,
        method: &str,
        params: &[(&str, &str)],
    ) -> Result<serde_json::Value> {
        let url = format!("{}/xrpc/{method}", base.trim_end_matches('/'));
        let resp = self
            .http
            .get(&url)
            .query(params)
            .send()
            .await
            .with_context(|| format!("{method} send"))?;
        if !resp.status().is_success() {
            return Err(anyhow!(
                "{method} {}: {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            ));
        }
        Ok(resp.json().await?)
    }

    /// One unauthenticated GET of a full URL, returning the body text: the
    /// PLC directory's DID document (`https://plc.directory/<did>`), a
    /// public document with no session and no XRPC envelope.
    pub async fn http_get(&self, url: &str) -> Result<String> {
        let resp = self
            .http
            .get(url)
            .send()
            .await
            .with_context(|| format!("GET {url}"))?;
        if !resp.status().is_success() {
            return Err(anyhow!(
                "GET {url} {}: {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            ));
        }
        Ok(resp.text().await.unwrap_or_default())
    }
}

/// Does this answer mean "no such record" — the XRPC error a deleted
/// record (or a repo that is gone) gets — rather than a failure?
fn record_not_found(status: reqwest::StatusCode, body: &str) -> bool {
    (status == reqwest::StatusCode::BAD_REQUEST || status == reqwest::StatusCode::NOT_FOUND)
        && serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .and_then(|v| v["error"].as_str().map(str::to_string))
            .is_some_and(|e| e == "RecordNotFound" || e == "RepoNotFound")
}

/// Does this answer mean "your access token expired — refresh"?
fn token_expired(status: reqwest::StatusCode, body: &str) -> bool {
    status == reqwest::StatusCode::UNAUTHORIZED
        || (status == reqwest::StatusCode::BAD_REQUEST && body.contains("ExpiredToken"))
}

/// Does this refreshSession answer mean "the refresh token itself is dead
/// — sign in again"? A 401, or a 400 carrying InvalidToken/ExpiredToken
/// (atproto's revoked-token errors). A plain ExpiredToken on an ACCESS
/// call is `token_expired`; here the REFRESH call failed, so the refresh
/// token is what is gone.
fn token_revoked(status: reqwest::StatusCode, body: &str) -> bool {
    status == reqwest::StatusCode::UNAUTHORIZED
        || (status == reqwest::StatusCode::BAD_REQUEST
            && (body.contains("InvalidToken") || body.contains("ExpiredToken")))
}

/// The XRPC error name in an answer body (`{"error":"InvalidSwap",…}`),
/// if there is one. The read-merge-write of the profile and the bot label
/// branches on it: `InvalidSwap` → re-read and retry once, `RecordNotFound`
/// → write fresh (PLAN-delve-town.md §4.2).
pub fn xrpc_error(body: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v["error"].as_str().map(str::to_string))
}

/// Is this error a compare-and-swap mismatch (`putRecord`'s `swapRecord`
/// did not match the record's current CID)? The caller re-reads and
/// retries once.
pub fn is_invalid_swap(err: &anyhow::Error) -> bool {
    err_xrpc_name(err).is_some_and(|e| e == "InvalidSwap")
}

/// Is this error "the record is not there" (`RecordNotFound`/`RepoNotFound`)?
/// The caller writes a fresh record instead of merging into nothing.
pub fn is_record_not_found(err: &anyhow::Error) -> bool {
    err_xrpc_name(err).is_some_and(|e| e == "RecordNotFound" || e == "RepoNotFound")
}

/// Did the session fail to RECOVER after a refresh (T4, §4.5)? A revoked
/// refresh token is recovered by signing in again; when that sign-in is
/// itself refused — rate-limited (a 429's Retry-After), or createSession
/// answers an error — the session is dead until the hold lifts. The plugin
/// reports it as `delve.alert {kind: session_refused}` so B's autonomy can
/// pause Town writes rather than hammer a refused session. A plain expired
/// ACCESS token (recovered by a normal refresh) is NOT this.
pub fn is_session_refused(err: &anyhow::Error) -> bool {
    err.chain().any(|c| {
        let s = c.to_string();
        s.contains("sign-in rate-limited")
            || s.contains("no app password is held")
            || s.contains("createSession ")
    })
}

/// The XRPC error name carried by an error, walking its context chain:
/// `send_authed` wraps the answer as `anyhow!("{method} {status}: {body}")`
/// under a send/parse context, so the JSON body is the tail of one link,
/// not the whole display string. Take each link from its first `{`.
fn err_xrpc_name(err: &anyhow::Error) -> Option<String> {
    err.chain().find_map(|c| {
        let s = c.to_string();
        let json = &s[s.find('{')?..];
        xrpc_error(json)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        http::HeaderMap, response::IntoResponse, routing::get, routing::post, Json, Router,
    };
    use std::sync::{Arc, Mutex};

    /// One call the generic stub saw: (method, atproto-proxy, query, body).
    type StubCall = (String, Option<String>, String, String);

    /// What the stub PDS saw: the bearer of each listNotifications call
    /// and its `atproto-proxy` header.
    #[derive(Default)]
    struct Seen {
        calls: Vec<(String, Option<String>)>,
        refreshed: usize,
    }

    /// A PDS whose first access token ("old") has expired the way atproto
    /// says it: `400 {"error":"ExpiredToken"}`, not a 401.
    async fn stub() -> (String, Arc<Mutex<Seen>>) {
        let seen = Arc::new(Mutex::new(Seen::default()));
        let (s1, s2) = (seen.clone(), seen.clone());
        let app = Router::new()
            .route(
                "/xrpc/com.atproto.server.createSession",
                post(|| async {
                    Json(serde_json::json!({"accessJwt":"old","refreshJwt":"r",
                        "did":"did:plc:bot","handle":"bot.example"}))
                }),
            )
            .route(
                "/xrpc/com.atproto.server.refreshSession",
                post(move || {
                    s1.lock().unwrap().refreshed += 1;
                    async {
                        Json(serde_json::json!({"accessJwt":"new","refreshJwt":"r2",
                            "did":"did:plc:bot","handle":"bot.example"}))
                    }
                }),
            )
            .route(
                "/xrpc/app.bsky.notification.updateSeen",
                post(|| async { axum::http::StatusCode::OK }),
            )
            .route(
                "/xrpc/app.bsky.notification.listNotifications",
                get(move |h: HeaderMap| {
                    let bearer = h
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default()
                        .to_string();
                    let proxy = h
                        .get("atproto-proxy")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    s2.lock().unwrap().calls.push((bearer.clone(), proxy));
                    async move {
                        if bearer == "Bearer old" {
                            (
                                axum::http::StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({"error":"ExpiredToken",
                                    "message":"Token has expired"})),
                            )
                        } else {
                            (
                                axum::http::StatusCode::OK,
                                Json(serde_json::json!({"notifications":[]})),
                            )
                        }
                    }
                }),
            );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (url, seen)
    }

    #[tokio::test]
    async fn an_expired_token_answered_with_400_is_refreshed_and_retried() {
        let (url, seen) = stub().await;
        let c = PdsClient::login(&url, &url, "bot.example", "pw")
            .await
            .unwrap();
        let out = c
            .list_notifications(
                crate::network::Network::BLUESKY,
                crate::notify::TURN_REASONS,
                5,
            )
            .await
            .expect("refreshed and retried");
        assert!(out["notifications"].is_array());
        let s = seen.lock().unwrap();
        assert_eq!(s.refreshed, 1, "one refresh");
        assert_eq!(
            s.calls.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(),
            ["Bearer old", "Bearer new"]
        );
    }

    /// A raw record reads from the AppView with no viewer; a deleted one
    /// is `None`, not an error, and a real failure stays an error.
    #[tokio::test]
    async fn a_public_record_reads_raw_and_a_deleted_one_is_none() {
        let (pds, _seen) = stub().await;
        let auth: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
        let a2 = auth.clone();
        let appview = Router::new().route(
            "/xrpc/com.atproto.repo.getRecord",
            get(
                move |h: HeaderMap, q: axum::extract::Query<std::collections::HashMap<String, String>>| {
                    a2.lock().unwrap().push(
                        h.get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string),
                    );
                    let rkey = q.get("rkey").cloned().unwrap_or_default();
                    async move {
                        match rkey.as_str() {
                            "live" => (
                                axum::http::StatusCode::OK,
                                Json(serde_json::json!({"uri": "at://did:plc:a/app.bsky.feed.post/live",
                                    "cid": "bafyx", "value": {"text": "hidden by a block"}})),
                            ),
                            "gone" => (
                                axum::http::StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({"error": "RecordNotFound",
                                    "message": "Could not locate record"})),
                            ),
                            _ => (
                                axum::http::StatusCode::BAD_GATEWAY,
                                Json(serde_json::json!({"error": "UpstreamFailure"})),
                            ),
                        }
                    }
                },
            ),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let av = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, appview).await.unwrap() });
        let c = PdsClient::login(&pds, &av, "bot.example", "pw")
            .await
            .unwrap();
        let (cid, value) = c
            .get_record_public("at://did:plc:a/app.bsky.feed.post/live")
            .await
            .unwrap()
            .expect("found");
        assert_eq!(cid.as_deref(), Some("bafyx"));
        assert_eq!(value["text"], "hidden by a block");
        assert!(c
            .get_record_public("at://did:plc:a/app.bsky.feed.post/gone")
            .await
            .unwrap()
            .is_none());
        assert!(c
            .get_record_public("at://did:plc:a/app.bsky.feed.post/boom")
            .await
            .is_err());
        assert!(c.get_record_public("https://bsky.app/x").await.is_err());
        assert_eq!(
            *auth.lock().unwrap(),
            vec![None, None, None],
            "no viewer is sent"
        );
    }

    /// updateSeen answers 200 with an empty body; that is success.
    #[tokio::test]
    async fn an_empty_success_body_is_not_a_parse_error() {
        let (url, _seen) = stub().await;
        let c = PdsClient::login(&url, &url, "bot.example", "pw")
            .await
            .unwrap();
        c.update_seen(crate::network::Network::BLUESKY, "2026-10-06T00:00:00Z")
            .await
            .expect("an empty 200 is success");
    }

    #[tokio::test]
    async fn an_appview_method_names_the_appview_to_proxy_to() {
        let (url, seen) = stub().await;
        let c = PdsClient::login(&url, &url, "bot.example", "pw")
            .await
            .unwrap();
        let b = crate::network::Network::BLUESKY;
        let _ = c
            .list_notifications(b, crate::notify::TURN_REASONS, 5)
            .await;
        let s = seen.lock().unwrap();
        assert!(
            s.calls.iter().all(|c| c.1.as_deref() == Some(b.proxy)),
            "every app.bsky call carries atproto-proxy: {:?}",
            s.calls
        );
        assert_eq!(b.proxy_for("com.atproto.repo.createRecord"), None);
    }

    /// A stub PDS that records the proxy header and body/query of each
    /// call, so the generic procedure/query/putRecord/getTimeline paths
    /// are asserted on the WIRE, not on a stubbed function. One fallback
    /// handler answers every method: `createSession` gets a session, any
    /// other method is recorded and answered generically. (A wildcard
    /// route that ALSO matched createSession answered it without tokens,
    /// which left the client with an empty access JWT.)
    async fn generic_stub() -> (String, Arc<Mutex<Vec<StubCall>>>) {
        // (method, atproto-proxy, query string, body)
        let seen: Arc<Mutex<Vec<StubCall>>> = Arc::default();
        let s = seen.clone();
        let app = Router::new().fallback(
            move |h: HeaderMap,
                  axum::extract::RawQuery(q): axum::extract::RawQuery,
                  uri: axum::http::Uri,
                  body: String| {
                let method = uri.path().trim_start_matches("/xrpc/").to_string();
                let proxy = h
                    .get("atproto-proxy")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let is_session = method == "com.atproto.server.createSession";
                if !is_session {
                    s.lock()
                        .unwrap()
                        .push((method, proxy, q.unwrap_or_default(), body));
                }
                async move {
                    if is_session {
                        Json(serde_json::json!({"accessJwt":"a","refreshJwt":"r",
                            "did":"did:plc:bot","handle":"bot.example"}))
                    } else {
                        Json(serde_json::json!({
                            "ok": true,
                            "uri":"at://did:plc:bot/town.delve.actor.profile/self",
                            "cid":"newcid"
                        }))
                    }
                }
            },
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (url, seen)
    }

    /// The generic procedure carries the EXPLICIT proxy it is given (the
    /// Town AppView), not the Bluesky one the method-name heuristic picks.
    #[tokio::test]
    async fn a_generic_procedure_carries_the_explicit_proxy() {
        let (url, seen) = generic_stub().await;
        let c = PdsClient::login(&url, &url, "bot.example", "pw")
            .await
            .unwrap();
        let town = crate::network::Network::DELVE;
        c.procedure(
            "town.delve.membership.join",
            &serde_json::json!({"inviteCode":"X","participation":"aiSystem"}),
            Some(town.proxy),
        )
        .await
        .unwrap();
        // Read the recorded call, then RELEASE the lock before the next
        // call: the stub's handler locks the same mutex, and holding it
        // across an await on a single-threaded runtime deadlocks.
        {
            let s = seen.lock().unwrap();
            let call = s
                .iter()
                .find(|c| c.0 == "town.delve.membership.join")
                .unwrap();
            assert_eq!(
                call.1.as_deref(),
                Some("did:web:api.delve.town#bsky_appview")
            );
            assert!(
                call.3.contains("\"participation\":\"aiSystem\""),
                "{}",
                call.3
            );
        }
        // A com.atproto.* procedure with no proxy sends no proxy header.
        c.procedure(
            "com.atproto.repo.createRecord",
            &serde_json::json!({}),
            None,
        )
        .await
        .unwrap();
        let s = seen.lock().unwrap();
        let local = s
            .iter()
            .find(|c| c.0 == "com.atproto.repo.createRecord")
            .unwrap();
        assert_eq!(local.1, None, "a PDS-local method is not proxied");
    }

    /// The generic query carries the explicit proxy and its params.
    #[tokio::test]
    async fn a_generic_query_carries_the_explicit_proxy_and_params() {
        let (url, seen) = generic_stub().await;
        let c = PdsClient::login(&url, &url, "bot.example", "pw")
            .await
            .unwrap();
        let town = crate::network::Network::DELVE;
        c.query(
            "town.delve.feed.getPostThread",
            &[
                ("uri", "at://did:plc:a/town.delve.feed.post/x"),
                ("depth", "6"),
            ],
            Some(town.proxy),
        )
        .await
        .unwrap();
        let s = seen.lock().unwrap();
        let call = s
            .iter()
            .find(|c| c.0 == "town.delve.feed.getPostThread")
            .unwrap();
        assert_eq!(
            call.1.as_deref(),
            Some("did:web:api.delve.town#bsky_appview")
        );
        assert!(call.2.contains("depth=6"), "{}", call.2);
    }

    /// getTimeline goes through the network's proxy with limit + cursor.
    #[tokio::test]
    async fn get_timeline_uses_the_networks_proxy() {
        let (url, seen) = generic_stub().await;
        let c = PdsClient::login(&url, &url, "bot.example", "pw")
            .await
            .unwrap();
        c.get_timeline(crate::network::Network::DELVE, 30, Some("cur1"))
            .await
            .unwrap();
        {
            let s = seen.lock().unwrap();
            let call = s
                .iter()
                .find(|c| c.0 == "town.delve.feed.getTimeline")
                .unwrap();
            assert_eq!(
                call.1.as_deref(),
                Some("did:web:api.delve.town#bsky_appview")
            );
            assert!(
                call.2.contains("limit=30") && call.2.contains("cursor=cur1"),
                "{}",
                call.2
            );
        }
        // Bluesky's timeline keeps the Bluesky proxy.
        c.get_timeline(crate::network::Network::BLUESKY, 10, None)
            .await
            .unwrap();
        let s = seen.lock().unwrap();
        let b = s
            .iter()
            .find(|c| c.0 == "app.bsky.feed.getTimeline")
            .unwrap();
        assert_eq!(b.1.as_deref(), Some("did:web:api.bsky.app#bsky_appview"));
    }

    /// putRecord sends swapRecord when a CID is given (compare-and-swap)
    /// and omits it for a fresh write.
    #[tokio::test]
    async fn put_record_sends_swap_record_only_when_given() {
        let (url, seen) = generic_stub().await;
        let c = PdsClient::login(&url, &url, "bot.example", "pw")
            .await
            .unwrap();
        let rec = serde_json::json!({"$type":"town.delve.actor.profile","displayName":"veles"});
        let (uri, cid) = c
            .put_record(
                "town.delve.actor.profile",
                "self",
                rec.clone(),
                Some("oldcid"),
            )
            .await
            .unwrap();
        assert_eq!(cid, "newcid");
        assert!(uri.ends_with("/town.delve.actor.profile/self"));
        {
            let s = seen.lock().unwrap();
            let with = s
                .iter()
                .find(|c| c.0 == "com.atproto.repo.putRecord")
                .unwrap();
            assert!(with.3.contains("\"swapRecord\":\"oldcid\""), "{}", with.3);
            assert!(with.3.contains("\"rkey\":\"self\""));
        }
        c.put_record("town.delve.actor.profile", "self", rec, None)
            .await
            .unwrap();
        let s = seen.lock().unwrap();
        let fresh = s
            .iter()
            .rfind(|c| c.0 == "com.atproto.repo.putRecord")
            .unwrap();
        assert!(
            !fresh.3.contains("swapRecord"),
            "a fresh write has no swap: {}",
            fresh.3
        );
    }

    // ── revoked-session recovery (maintainer mail m95937e0) ──────────
    //
    // A refresh token the PDS has revoked cannot be refreshed; the client
    // signs in again with the app password (createSession), rate-limited,
    // and the original call retries once with the fresh session.

    /// A PDS whose refreshSession answers 400 InvalidToken (revoked), and
    /// whose createSession mints a fresh session. `signin_status` lets a
    /// test answer the sign-in with a 429 + Retry-After. Records how many
    /// createSession calls ran and the bearer of each listNotifications.
    async fn revoking_stub(
        signin_status: u16,
        retry_after: Option<&str>,
    ) -> (String, Arc<Mutex<RecoverySeen>>) {
        let seen = Arc::new(Mutex::new(RecoverySeen::default()));
        let (s1, s2, s3) = (seen.clone(), seen.clone(), seen.clone());
        let retry = retry_after.map(str::to_string);
        let app = Router::new()
            .route(
                "/xrpc/com.atproto.server.createSession",
                post(move || {
                    let s = s1.clone();
                    let retry = retry.clone();
                    async move {
                        let mut g = s.lock().unwrap();
                        g.signins += 1;
                        let n = g.signins;
                        drop(g);
                        // The FIRST sign-in (login) always succeeds, minting
                        // a token the PDS will call expired. A RECOVERY
                        // sign-in answers `signin_status` (200 → fresh
                        // token; 429 → Retry-After).
                        if n > 1 && signin_status == 429 {
                            let mut resp =
                                axum::http::StatusCode::TOO_MANY_REQUESTS.into_response();
                            if let Some(ra) = &retry {
                                resp.headers_mut()
                                    .insert("retry-after", ra.parse().unwrap());
                            }
                            return resp;
                        }
                        let token = if n == 1 { "old" } else { "fresh" };
                        Json(serde_json::json!({"accessJwt":token,"refreshJwt":"rf",
                            "did":"did:plc:bot","handle":"bot.example"}))
                        .into_response()
                    }
                }),
            )
            .route(
                "/xrpc/com.atproto.server.refreshSession",
                post(move || {
                    let s = s2.clone();
                    async move {
                        s.lock().unwrap().refreshes += 1;
                        (
                            axum::http::StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({"error":"InvalidToken",
                                "message":"refresh token revoked"})),
                        )
                    }
                }),
            )
            .route(
                "/xrpc/app.bsky.notification.listNotifications",
                get(move |h: HeaderMap| {
                    let s = s3.clone();
                    async move {
                        let bearer = h
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or_default()
                            .to_string();
                        s.lock().unwrap().calls.push(bearer.clone());
                        if bearer == "Bearer fresh" {
                            (
                                axum::http::StatusCode::OK,
                                Json(serde_json::json!({"notifications":[]})),
                            )
                        } else {
                            (
                                axum::http::StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({"error":"ExpiredToken",
                                    "message":"Token has expired"})),
                            )
                        }
                    }
                }),
            );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (url, seen)
    }

    #[derive(Default)]
    struct RecoverySeen {
        signins: usize,
        refreshes: usize,
        calls: Vec<String>,
    }

    /// A revoked refresh token is recovered by createSession, and the call
    /// retries once with the fresh session.
    #[tokio::test]
    async fn a_revoked_refresh_token_signs_in_again_and_retries() {
        let (url, seen) = revoking_stub(200, None).await;
        let c = PdsClient::login(&url, &url, "bot.example", "pw")
            .await
            .unwrap();
        c.reset_signin_rate();
        let out = c
            .list_notifications(
                crate::network::Network::BLUESKY,
                crate::notify::TURN_REASONS,
                5,
            )
            .await
            .expect("recovered and retried");
        assert!(out["notifications"].is_array());
        let s = seen.lock().unwrap();
        assert_eq!(s.refreshes, 1, "one refresh attempt (revoked)");
        assert_eq!(s.signins, 2, "login + one createSession recovery");
        assert_eq!(
            s.calls.iter().map(|c| c.as_str()).collect::<Vec<_>>(),
            ["Bearer old", "Bearer fresh"],
            "the call retried with the fresh session"
        );
    }

    /// A second recovery within the minute is rate-limited: no new
    /// createSession, the call fails until the window opens.
    #[tokio::test]
    async fn a_second_recovery_within_the_minute_is_rate_limited() {
        let (url, seen) = revoking_stub(200, None).await;
        let c = PdsClient::login(&url, &url, "bot.example", "pw")
            .await
            .unwrap();
        c.reset_signin_rate();
        // First call recovers (one sign-in), and re-arms the minute hold.
        c.list_notifications(
            crate::network::Network::BLUESKY,
            crate::notify::TURN_REASONS,
            5,
        )
        .await
        .expect("first recovery");
        // Force the access token stale again so the next call must refresh
        // (revoked) → recover, but the rate limit now refuses.
        c.session.lock().unwrap().access_jwt = "stale".into();
        let err = c
            .list_notifications(
                crate::network::Network::BLUESKY,
                crate::notify::TURN_REASONS,
                5,
            )
            .await
            .expect_err("rate-limited");
        assert!(err.to_string().contains("rate-limited"), "{err:#}");
        let s = seen.lock().unwrap();
        assert_eq!(
            s.signins, 2,
            "login + one recovery; no second within the minute"
        );
    }

    /// A 429 on createSession honours Retry-After: the next attempt is
    /// held off for at least that long.
    #[tokio::test]
    async fn a_429_signin_honours_retry_after() {
        let (url, seen) = revoking_stub(429, Some("120")).await;
        let c = PdsClient::login(&url, &url, "bot.example", "pw")
            .await
            .unwrap();
        c.reset_signin_rate();
        let err = c
            .list_notifications(
                crate::network::Network::BLUESKY,
                crate::notify::TURN_REASONS,
                5,
            )
            .await
            .expect_err("429 sign-in fails the call");
        assert!(err.to_string().contains("createSession 429"), "{err:#}");
        // The hold is now ≥120s out: an immediate retry is rate-limited,
        // and no second sign-in ran.
        let err = c
            .list_notifications(
                crate::network::Network::BLUESKY,
                crate::notify::TURN_REASONS,
                5,
            )
            .await
            .expect_err("still held");
        assert!(err.to_string().contains("rate-limited"), "{err:#}");
        let s = seen.lock().unwrap();
        assert_eq!(
            s.signins, 2,
            "login + one 429 recovery; Retry-After holds the next off"
        );
    }

    /// T4 §4.5: a session that cannot recover after refresh is
    /// `session_refused` — the 429 sign-in and the subsequent rate-limited
    /// hold both qualify; a normal expired-access refresh does not.
    #[tokio::test]
    async fn a_refused_recovery_is_session_refused() {
        let (url, _seen) = revoking_stub(429, Some("120")).await;
        let c = PdsClient::login(&url, &url, "bot.example", "pw")
            .await
            .unwrap();
        c.reset_signin_rate();
        let err = c
            .list_notifications(
                crate::network::Network::BLUESKY,
                crate::notify::TURN_REASONS,
                5,
            )
            .await
            .expect_err("429 sign-in fails the call");
        assert!(
            super::is_session_refused(&err),
            "a refused createSession is session_refused: {err:#}"
        );
        // The rate-limited hold on the next attempt is also a refusal.
        let err = c
            .list_notifications(
                crate::network::Network::BLUESKY,
                crate::notify::TURN_REASONS,
                5,
            )
            .await
            .expect_err("still held");
        assert!(
            super::is_session_refused(&err),
            "the rate-limited hold is session_refused: {err:#}"
        );
        // A plain expired ACCESS token (recovered by a normal refresh) is
        // NOT a session refusal — only a failed RECOVERY is.
        let plain =
            anyhow::anyhow!("app.bsky.feed.getPostThread 400: {{\"error\":\"ExpiredToken\"}}");
        assert!(!super::is_session_refused(&plain));
    }
}
