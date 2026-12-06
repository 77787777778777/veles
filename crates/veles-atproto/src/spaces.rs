//! com.atproto.space.* — the Spaces alpha (permissioned data) on the bot's
//! own PDS, over the OAuth session (oauth.rs). Space data is OAuth-only:
//! an app password gets no space reads, writes or delegation tokens
//! (vlpds docs/spaces/operating.md).
//!
//! Wire form (vlpds docs/spaces/interop.md, the Nov 24 alpha `1f510f8e`):
//! a space is `at:space/{authority}/{spaceType}/{skey}` and a record
//! `at:space/{authority}/{spaceType}/{skey}/{author}/{collection}/{rkey}`.
//! Hosts accept ONLY this form in params, tokens and headers — the old
//! `at://{did}/space/...` form is refused. The tests pin the exact URIs.
//!
//! Behavioural reference: at_mcp (MIT, 52e96f5) `spaces_helper/src/spaces.ts`
//! (the URI shape, createSpace policies, the record calls) and
//! `lib/at_mcp/spaces.ex` (the pre-flight refusal before any group is told
//! anything: `can_confirm`/`host_answers_spaces`). Credited in
//! THIRD_PARTY_LICENSES.md.
//!
//! Scope of this module: the bot's OWN space repos (its notes, its
//! confirmation, its inbox records, its group posts). Reading OTHER
//! members' repos in a space needs the credential chain (HPKE + RFC 9421
//! MAC, `authorizeSpaceSync`); that is not built here — `own_repo` refuses
//! any other repo, and the group-feed reader says so plainly.

use crate::oauth::{OAuthClient, OAuthSession};
use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};

/// The space types T7 uses (agent-developers.md §3/§5).
pub const SPACE_TYPE_FEED: &str = "town.delve.space.feed";
pub const SPACE_TYPE_MEMBERS: &str = "org.atgrp.members";
pub const SPACE_TYPE_INBOX: &str = "org.atgrp.inbox";
pub const SPACE_TYPE_AGENT: &str = "town.delve.space.agent";

/// The note collection in the agent space (at_mcp network.ex:139). Routed
/// through the Network value like every content NSID: Delvetown notes live
/// in the Town namespace, so this is `Network::DELVE.ns` + the suffix.
pub fn note_collection() -> String {
    format!("{}.notes.note", crate::network::Network::DELVE.ns)
}

/// A parsed `at:space/{authority}/{type}/{skey}` URI. The Nov 24 wire form
/// ONLY — the old `at://{did}/space/...` form is not a space URI here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpaceUri {
    pub authority: String,
    pub space_type: String,
    pub skey: String,
}

impl SpaceUri {
    /// Build the exact wire form. `authority` is a DID, `space_type` an
    /// NSID, `skey` a record key (the agent space uses the agent's DID).
    pub fn new(authority: &str, space_type: &str, skey: &str) -> Result<Self> {
        if !authority.starts_with("did:") {
            return Err(anyhow!("space authority must be a DID: {authority}"));
        }
        if space_type.is_empty() || !space_type.contains('.') {
            return Err(anyhow!("space type must be an NSID: {space_type}"));
        }
        if skey.is_empty() || skey.contains('/') {
            return Err(anyhow!("bad space skey: {skey}"));
        }
        Ok(Self {
            authority: authority.to_string(),
            space_type: space_type.to_string(),
            skey: skey.to_string(),
        })
    }

    pub fn parse(uri: &str) -> Result<Self> {
        let rest = uri
            .strip_prefix("at:space/")
            .ok_or_else(|| anyhow!("not an at:space/ URI (the Nov 24 wire form): {uri}"))?;
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() != 3 {
            return Err(anyhow!("a space URI has authority/type/skey: {uri}"));
        }
        Self::new(parts[0], parts[1], parts[2])
    }

    /// The exact wire form.
    pub fn uri(&self) -> String {
        format!(
            "at:space/{}/{}/{}",
            self.authority, self.space_type, self.skey
        )
    }

    /// A record's URI in this space (7 segments).
    pub fn record_uri(&self, author: &str, collection: &str, rkey: &str) -> String {
        format!("{}/{author}/{collection}/{rkey}", self.uri())
    }
}

/// The agent's notes space: authority = the PRINCIPAL, skey = the agent's
/// DID (agent-developers.md §3). The principal's client creates it; the
/// agent reads/writes its own repo in it (see the design note in C.STATUS).
pub fn agent_space_uri(principal: &str, agent: &str) -> Result<SpaceUri> {
    SpaceUri::new(principal, SPACE_TYPE_AGENT, agent)
}

/// The bot's invite inbox: `at:space/{did}/org.atgrp.inbox/self`.
pub fn inbox_uri(did: &str) -> Result<SpaceUri> {
    SpaceUri::new(did, SPACE_TYPE_INBOX, "self")
}

/// A group's members space: `at:space/{group}/org.atgrp.members/self`.
pub fn members_space_uri(group: &str) -> Result<SpaceUri> {
    SpaceUri::new(group, SPACE_TYPE_MEMBERS, "self")
}

/// A group's feed space: `at:space/{group}/town.delve.space.feed/{skey}`
/// (skey from getGroup's `spaces`, `general` for most groups).
pub fn feed_space_uri(group: &str, skey: &str) -> Result<SpaceUri> {
    SpaceUri::new(group, SPACE_TYPE_FEED, skey)
}

/// Whether the host serves Spaces, asked ONCE before any group is told
/// anything (at_mcp `host_answers_spaces`). A 501 MethodNotImplemented is
/// the definite "no"; any other failure is indeterminate (try again), not
/// a "no" — a join it couldn't confirm would leave a half-member.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpacesSupport {
    Yes,
    No,
    Unknown,
}

/// The pre-flight gate: refuse BEFORE any request when the session lacks
/// Spaces. Checks, in order: the host serves Spaces, an OAuth session is
/// held, the session's grant covers the call. Returns a refusal message
/// the model can pass on, or None to proceed.
pub fn spaces_preflight(
    support: SpacesSupport,
    session: Option<&OAuthSession>,
    needed_scope: Option<&str>,
) -> Option<String> {
    match support {
        SpacesSupport::No => {
            return Some(
                "this account's PDS does not serve Spaces (com.atproto.space.* answers \
                 501), so it cannot join groups or keep notes. Nothing was sent."
                    .into(),
            );
        }
        SpacesSupport::Unknown => {
            return Some(
                "whether this account's PDS serves Spaces could not be read just now; \
                 nothing was sent. Try again shortly."
                    .into(),
            );
        }
        SpacesSupport::Yes => {}
    }
    let Some(s) = session else {
        return Some(
            "no OAuth session is held for this account. Spaces are OAuth-only (an app \
             password cannot use them); the operator runs /delve oauth login (headless) \
             or /delve oauth begin (browser consent) first. Nothing was sent."
                .into(),
        );
    };
    if let Some(want) = needed_scope {
        if !s.has_scope(want) {
            return Some(format!(
                "the OAuth session's grant does not include `{want}`, so this call would \
                 be refused. Nothing was sent. The operator must re-consent with that scope."
            ));
        }
    }
    None
}

/// The Spaces client: one OAuth session + the PDS's public origin. Every
/// call is DPoP-bound through `OAuthClient::xrpc`. `repo` on a write/read
/// is always the session's own DID — vlpds refuses any other (`writer`:
/// "repo must match authenticated user"; `assert_space_read` for reads).
pub struct SpacesClient<'a> {
    pub oauth: &'a OAuthClient,
    pub session: &'a mut OAuthSession,
}

impl<'a> SpacesClient<'a> {
    pub fn new(oauth: &'a OAuthClient, session: &'a mut OAuthSession) -> Self {
        Self { oauth, session }
    }

    fn own_repo(&self, repo: &str) -> Result<()> {
        if repo != self.session.did {
            return Err(anyhow!(
                "repo must be the session's own DID ({}); reading another member's space \
                 repo needs the credential chain, which is not built here",
                self.session.did
            ));
        }
        Ok(())
    }

    /// Probe whether the host serves Spaces: a filtered listSpaces (the
    /// members type, so the grant the agent holds covers it). 501 → No.
    pub async fn probe_support(&mut self) -> SpacesSupport {
        match self
            .oauth
            .xrpc(
                self.session,
                "com.atproto.space.listSpaces",
                reqwest::Method::GET,
                &[("spaceType", SPACE_TYPE_MEMBERS), ("limit", "1")],
                None,
            )
            .await
        {
            Ok(_) => SpacesSupport::Yes,
            Err(e) => {
                let msg = format!("{e:#}");
                if msg.contains("MethodNotImplemented") || msg.contains("501") {
                    SpacesSupport::No
                } else {
                    SpacesSupport::Unknown
                }
            }
        }
    }

    /// createSpace, anchored on the CALLER (vlpds space_policy.rs): the
    /// authority is always the session's DID. `policy` is the full policy
    /// object (memberspace/personalspace). Returns the space URI.
    pub async fn create_space(
        &mut self,
        space_type: &str,
        skey: Option<&str>,
        policy: Value,
    ) -> Result<String> {
        let mut body = json!({ "spaceType": space_type, "policy": policy });
        if let Some(k) = skey {
            body["skey"] = json!(k);
        }
        let out = self
            .oauth
            .xrpc(
                self.session,
                "com.atproto.space.createSpace",
                reqwest::Method::POST,
                &[],
                Some(&body),
            )
            .await
            .context("createSpace")?;
        out["space"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| anyhow!("createSpace answered no space URI"))
    }

    /// The bot's invite inbox, made once: memberspace, publicWrite (any
    /// group may write an invite into it), skey `self`.
    pub async fn ensure_inbox(&mut self) -> Result<String> {
        let uri = inbox_uri(&self.session.did)?;
        match self
            .create_space(
                SPACE_TYPE_INBOX,
                Some("self"),
                json!({"$type": "com.atproto.memberspace.policy", "publicWrite": true}),
            )
            .await
        {
            Ok(u) => Ok(u),
            Err(e) if format!("{e:#}").contains("SpaceAlreadyExists") => Ok(uri.uri()),
            Err(e) => Err(e),
        }
    }

    /// createRecord into a space (the bot's own repo). Returns {uri, cid}.
    pub async fn create_record(
        &mut self,
        space: &SpaceUri,
        collection: &str,
        record: Value,
        rkey: Option<&str>,
    ) -> Result<Value> {
        let mut body = json!({
            "space": space.uri(),
            "repo": self.session.did,
            "collection": collection,
            "record": record,
        });
        if let Some(k) = rkey {
            body["rkey"] = json!(k);
        }
        self.oauth
            .xrpc(
                self.session,
                "com.atproto.space.createRecord",
                reqwest::Method::POST,
                &[],
                Some(&body),
            )
            .await
            .context("space.createRecord")
    }

    /// putRecord (create-or-update by what the path holds). Returns {uri, cid}.
    pub async fn put_record(
        &mut self,
        space: &SpaceUri,
        collection: &str,
        rkey: &str,
        record: Value,
    ) -> Result<Value> {
        let body = json!({
            "space": space.uri(),
            "repo": self.session.did,
            "collection": collection,
            "rkey": rkey,
            "record": record,
        });
        self.oauth
            .xrpc(
                self.session,
                "com.atproto.space.putRecord",
                reqwest::Method::POST,
                &[],
                Some(&body),
            )
            .await
            .context("space.putRecord")
    }

    /// getRecord from the bot's own repo in a space. Returns {uri, cid, value}.
    pub async fn get_record(
        &mut self,
        space: &SpaceUri,
        repo: &str,
        collection: &str,
        rkey: &str,
    ) -> Result<Value> {
        self.own_repo(repo)?;
        self.oauth
            .xrpc(
                self.session,
                "com.atproto.space.getRecord",
                reqwest::Method::GET,
                &[
                    ("space", space.uri().as_str()),
                    ("repo", repo),
                    ("collection", collection),
                    ("rkey", rkey),
                ],
                None,
            )
            .await
            .context("space.getRecord")
    }

    /// listRecords of the bot's own repo in a space. Returns {records, cursor?}.
    pub async fn list_records(
        &mut self,
        space: &SpaceUri,
        repo: &str,
        collection: Option<&str>,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<Value> {
        self.own_repo(repo)?;
        let space_uri = space.uri();
        let limit_s = limit.map(|l| l.to_string());
        let mut params: Vec<(&str, &str)> = vec![("space", space_uri.as_str()), ("repo", repo)];
        if let Some(c) = collection {
            params.push(("collection", c));
        }
        if let Some(l) = &limit_s {
            params.push(("limit", l.as_str()));
        }
        if let Some(c) = cursor {
            params.push(("cursor", c));
        }
        self.oauth
            .xrpc(
                self.session,
                "com.atproto.space.listRecords",
                reqwest::Method::GET,
                &params,
                None,
            )
            .await
            .context("space.listRecords")
    }

    /// deleteRecord from the bot's own repo in a space.
    pub async fn delete_record(
        &mut self,
        space: &SpaceUri,
        collection: &str,
        rkey: &str,
    ) -> Result<Value> {
        let body = json!({
            "space": space.uri(),
            "repo": self.session.did,
            "collection": collection,
            "rkey": rkey,
        });
        self.oauth
            .xrpc(
                self.session,
                "com.atproto.space.deleteRecord",
                reqwest::Method::POST,
                &[],
                Some(&body),
            )
            .await
            .context("space.deleteRecord")
    }

    /// listSpaces (the spaces the account holds a repo in or governs).
    pub async fn list_spaces(
        &mut self,
        space_type: Option<&str>,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<Value> {
        let limit_s = limit.map(|l| l.to_string());
        let mut params: Vec<(&str, &str)> = vec![];
        if let Some(t) = space_type {
            params.push(("spaceType", t));
        }
        if let Some(l) = &limit_s {
            params.push(("limit", l.as_str()));
        }
        if let Some(c) = cursor {
            params.push(("cursor", c));
        }
        self.oauth
            .xrpc(
                self.session,
                "com.atproto.space.listSpaces",
                reqwest::Method::GET,
                &params,
                None,
            )
            .await
            .context("space.listSpaces")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── the exact space URIs (the Nov 24 wire form) ───────────────────

    #[test]
    fn space_uri_is_the_exact_wire_form() {
        let s = SpaceUri::new("did:plc:authority", "town.delve.space.feed", "general").unwrap();
        assert_eq!(
            s.uri(),
            "at:space/did:plc:authority/town.delve.space.feed/general"
        );
        assert_eq!(
            s.record_uri("did:plc:author", "town.delve.feed.post", "3kabc"),
            "at:space/did:plc:authority/town.delve.space.feed/general/did:plc:author/town.delve.feed.post/3kabc"
        );
    }

    #[test]
    fn agent_space_uri_has_principal_authority_and_agent_skey() {
        let s = agent_space_uri("did:plc:principal", "did:plc:agent").unwrap();
        assert_eq!(
            s.uri(),
            "at:space/did:plc:principal/town.delve.space.agent/did:plc:agent"
        );
        assert_eq!(s.authority, "did:plc:principal");
        assert_eq!(s.skey, "did:plc:agent");
    }

    #[test]
    fn inbox_members_feed_uris() {
        assert_eq!(
            inbox_uri("did:plc:bot").unwrap().uri(),
            "at:space/did:plc:bot/org.atgrp.inbox/self"
        );
        assert_eq!(
            members_space_uri("did:web:groups.delve.town")
                .unwrap()
                .uri(),
            "at:space/did:web:groups.delve.town/org.atgrp.members/self"
        );
        assert_eq!(
            feed_space_uri("did:web:groups.delve.town", "general")
                .unwrap()
                .uri(),
            "at:space/did:web:groups.delve.town/town.delve.space.feed/general"
        );
    }

    #[test]
    fn parse_round_trips_and_refuses_the_old_form() {
        let s = SpaceUri::parse("at:space/did:plc:a/town.delve.space.feed/general").unwrap();
        assert_eq!(s.authority, "did:plc:a");
        assert_eq!(s.space_type, "town.delve.space.feed");
        assert_eq!(s.skey, "general");
        // The pre-Nov-24 form is NOT a space URI on the wire.
        assert!(SpaceUri::parse("at://did:plc:a/space/town.delve.space.feed/general").is_err());
        assert!(SpaceUri::parse("at:space/did:plc:a/town.delve.space.feed").is_err());
        assert!(SpaceUri::parse("https://example/x").is_err());
    }

    #[test]
    fn space_uri_rejects_bad_parts() {
        assert!(SpaceUri::new("not-a-did", "town.delve.space.feed", "general").is_err());
        assert!(SpaceUri::new("did:plc:a", "nodots", "general").is_err());
        assert!(SpaceUri::new("did:plc:a", "town.delve.space.feed", "").is_err());
        assert!(SpaceUri::new("did:plc:a", "town.delve.space.feed", "a/b").is_err());
    }

    // ── the pre-flight refusal (before any request) ───────────────────

    fn session_with(scopes: &str) -> OAuthSession {
        OAuthSession {
            did: "did:plc:bot".into(),
            access_token: "a".into(),
            refresh_token: "r".into(),
            dpop_pkcs8_b64: String::new(),
            asked_scope: scopes.into(),
            granted_scope: scopes.into(),
            issuer: "https://pds.example".into(),
            client_id: String::new(),
            access_expires_at: 0,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn preflight_refuses_a_host_without_spaces() {
        let s = session_with(crate::oauth::AGENT_SCOPES);
        let r = spaces_preflight(SpacesSupport::No, Some(&s), None);
        assert!(r.is_some());
        assert!(r.unwrap().contains("does not serve Spaces"));
    }

    #[test]
    fn preflight_refuses_when_no_session() {
        let r = spaces_preflight(SpacesSupport::Yes, None, None);
        assert!(r.is_some());
        assert!(r.unwrap().contains("no OAuth session"));
    }

    #[test]
    fn preflight_refuses_a_missing_scope() {
        let s = session_with("atproto transition:generic");
        let r = spaces_preflight(
            SpacesSupport::Yes,
            Some(&s),
            Some("space:org.atgrp.members?authority=*&collection=org.atgrp.confirmation"),
        );
        assert!(r.is_some());
        assert!(r.unwrap().contains("does not include"));
    }

    #[test]
    fn preflight_unknown_is_not_a_no() {
        let s = session_with(crate::oauth::AGENT_SCOPES);
        let r = spaces_preflight(SpacesSupport::Unknown, Some(&s), None);
        assert!(r.is_some());
        assert!(r.unwrap().contains("could not be read"));
    }

    #[test]
    fn preflight_passes_with_support_session_and_scope() {
        let s = session_with(crate::oauth::AGENT_SCOPES);
        assert!(spaces_preflight(
            SpacesSupport::Yes,
            Some(&s),
            Some("space:town.delve.space.agent?authority=*&collection=*"),
        )
        .is_none());
        assert!(spaces_preflight(SpacesSupport::Yes, Some(&s), None).is_none());
    }

    // ── the calls, against a stub PDS (port 0) ────────────────────────

    use axum::{
        extract::State,
        http::HeaderMap,
        routing::{get, post},
        Json, Router,
    };
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct PdsStub {
        /// (method, space-param-or-body-space, repo) seen, in order.
        seen: Arc<Mutex<Vec<(String, String, String)>>>,
        /// Whether listSpaces answers 501 (the host has no Spaces).
        no_spaces: Arc<Mutex<bool>>,
    }

    fn space_of_body(body: &str) -> (String, String) {
        let v: Value = serde_json::from_str(body).unwrap_or_default();
        (
            v["space"].as_str().unwrap_or_default().to_string(),
            v["repo"].as_str().unwrap_or_default().to_string(),
        )
    }

    async fn stub_pds() -> (String, PdsStub) {
        let st = PdsStub::default();
        let app = Router::new()
            .route("/xrpc/com.atproto.space.listSpaces", get(list_spaces))
            .route("/xrpc/com.atproto.space.createSpace", post(create_space))
            .route("/xrpc/com.atproto.space.createRecord", post(create_record))
            .route("/xrpc/com.atproto.space.putRecord", post(put_record))
            .route("/xrpc/com.atproto.space.getRecord", get(get_record))
            .route("/xrpc/com.atproto.space.listRecords", get(list_records))
            .route("/xrpc/com.atproto.space.deleteRecord", post(delete_record))
            .with_state(st.clone());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (format!("http://{addr}"), st)
    }

    async fn list_spaces(
        State(st): State<PdsStub>,
        headers: HeaderMap,
        axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
    ) -> axum::response::Response {
        use axum::response::IntoResponse;
        st.seen.lock().unwrap().push((
            "listSpaces".into(),
            q.get("spaceType").cloned().unwrap_or_default(),
            String::new(),
        ));
        if *st.no_spaces.lock().unwrap() {
            return (
                axum::http::StatusCode::NOT_IMPLEMENTED,
                Json(json!({"error": "MethodNotImplemented", "message": "Method Not Implemented"})),
            )
                .into_response();
        }
        let _ = headers;
        Json(json!({"spaces": []})).into_response()
    }

    async fn create_space(State(st): State<PdsStub>, body: String) -> Json<Value> {
        let v: Value = serde_json::from_str(&body).unwrap_or_default();
        st.seen.lock().unwrap().push((
            "createSpace".into(),
            v["spaceType"].as_str().unwrap_or_default().to_string(),
            String::new(),
        ));
        Json(
            json!({"space": format!("at:space/did:plc:bot/{}/{}", v["spaceType"].as_str().unwrap_or(""), v["skey"].as_str().unwrap_or("tid"))}),
        )
    }

    async fn create_record(State(st): State<PdsStub>, body: String) -> Json<Value> {
        let (space, repo) = space_of_body(&body);
        st.seen
            .lock()
            .unwrap()
            .push(("createRecord".into(), space.clone(), repo));
        Json(
            json!({"uri": format!("{space}/did:plc:bot/town.delve.feed.post/3kabc"), "cid": "bafycid"}),
        )
    }

    async fn put_record(State(st): State<PdsStub>, body: String) -> Json<Value> {
        let (space, repo) = space_of_body(&body);
        st.seen
            .lock()
            .unwrap()
            .push(("putRecord".into(), space.clone(), repo));
        Json(
            json!({"uri": format!("{space}/did:plc:bot/org.atgrp.confirmation/self"), "cid": "bafycid"}),
        )
    }

    async fn get_record(
        State(st): State<PdsStub>,
        axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
    ) -> Json<Value> {
        st.seen.lock().unwrap().push((
            "getRecord".into(),
            q.get("space").cloned().unwrap_or_default(),
            q.get("repo").cloned().unwrap_or_default(),
        ));
        Json(
            json!({"uri": "at:space/x/y/z/did:plc:bot/coll/rkey", "cid": "bafycid", "value": {"text": "hi"}}),
        )
    }

    async fn list_records(
        State(st): State<PdsStub>,
        axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
    ) -> Json<Value> {
        st.seen.lock().unwrap().push((
            "listRecords".into(),
            q.get("space").cloned().unwrap_or_default(),
            q.get("repo").cloned().unwrap_or_default(),
        ));
        Json(
            json!({"records": [{"uri": "at:space/x/y/z/did:plc:bot/coll/rkey", "cid": "bafycid", "value": {"text": "hi"}}]}),
        )
    }

    async fn delete_record(State(st): State<PdsStub>, body: String) -> Json<Value> {
        let (space, repo) = space_of_body(&body);
        st.seen
            .lock()
            .unwrap()
            .push(("deleteRecord".into(), space, repo));
        Json(json!({}))
    }

    fn test_session_with_key(
        base: &str,
        key: &crate::oauth::DpopKey,
        pkcs8: &[u8],
    ) -> OAuthSession {
        let _ = key;
        OAuthSession {
            did: "did:plc:bot".into(),
            access_token: "access".into(),
            refresh_token: "refresh".into(),
            dpop_pkcs8_b64: crate::oauth::b64url(pkcs8),
            asked_scope: crate::oauth::AGENT_SCOPES.into(),
            granted_scope: crate::oauth::AGENT_SCOPES.into(),
            issuer: base.into(),
            client_id: String::new(),
            access_expires_at: crate::oauth::now_secs() + 900,
            created_at: crate::oauth::now_secs(),
            updated_at: crate::oauth::now_secs(),
        }
    }

    #[tokio::test]
    async fn create_record_sends_the_exact_space_uri_and_own_repo() {
        let (base, st) = stub_pds().await;
        let oauth = OAuthClient::new(&base);
        let key = crate::oauth::DpopKey::generate().unwrap();
        let pkcs8 = key.pkcs8_for_test();
        let mut session = test_session_with_key(&base, &key, &pkcs8);
        let mut sc = SpacesClient::new(&oauth, &mut session);
        let space = feed_space_uri("did:web:groups.delve.town", "general").unwrap();
        let out = sc
            .create_record(
                &space,
                "town.delve.feed.post",
                json!({"text": "hello", "createdAt": "2026-12-04T00:00:00.000Z"}),
                None,
            )
            .await
            .unwrap();
        assert!(out["uri"]
            .as_str()
            .unwrap()
            .starts_with("at:space/did:web:groups.delve.town/town.delve.space.feed/general/"));
        let seen = st.seen.lock().unwrap();
        let (m, sp, repo) = &seen[0];
        assert_eq!(m, "createRecord");
        assert_eq!(
            sp,
            "at:space/did:web:groups.delve.town/town.delve.space.feed/general"
        );
        assert_eq!(repo, "did:plc:bot");
    }

    #[tokio::test]
    async fn probe_support_reads_501_as_no() {
        let (base, st) = stub_pds().await;
        *st.no_spaces.lock().unwrap() = true;
        let oauth = OAuthClient::new(&base);
        let key = crate::oauth::DpopKey::generate().unwrap();
        let pkcs8 = key.pkcs8_for_test();
        let mut session = test_session_with_key(&base, &key, &pkcs8);
        let mut sc = SpacesClient::new(&oauth, &mut session);
        assert_eq!(sc.probe_support().await, SpacesSupport::No);
    }

    #[tokio::test]
    async fn probe_support_reads_200_as_yes() {
        let (base, _st) = stub_pds().await;
        let oauth = OAuthClient::new(&base);
        let key = crate::oauth::DpopKey::generate().unwrap();
        let pkcs8 = key.pkcs8_for_test();
        let mut session = test_session_with_key(&base, &key, &pkcs8);
        let mut sc = SpacesClient::new(&oauth, &mut session);
        assert_eq!(sc.probe_support().await, SpacesSupport::Yes);
    }

    #[tokio::test]
    async fn get_record_refuses_another_repo_before_any_request() {
        let (base, st) = stub_pds().await;
        let oauth = OAuthClient::new(&base);
        let key = crate::oauth::DpopKey::generate().unwrap();
        let pkcs8 = key.pkcs8_for_test();
        let mut session = test_session_with_key(&base, &key, &pkcs8);
        let mut sc = SpacesClient::new(&oauth, &mut session);
        let space = feed_space_uri("did:web:groups.delve.town", "general").unwrap();
        let err = sc
            .get_record(
                &space,
                "did:plc:someoneelse",
                "town.delve.feed.post",
                "3kabc",
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("own DID"));
        assert!(
            st.seen.lock().unwrap().is_empty(),
            "nothing sent for another repo"
        );
    }

    #[tokio::test]
    async fn ensure_inbox_creates_the_memberspace_publicwrite_inbox() {
        let (base, st) = stub_pds().await;
        let oauth = OAuthClient::new(&base);
        let key = crate::oauth::DpopKey::generate().unwrap();
        let pkcs8 = key.pkcs8_for_test();
        let mut session = test_session_with_key(&base, &key, &pkcs8);
        let mut sc = SpacesClient::new(&oauth, &mut session);
        let uri = sc.ensure_inbox().await.unwrap();
        assert_eq!(uri, "at:space/did:plc:bot/org.atgrp.inbox/self");
        let seen = st.seen.lock().unwrap();
        assert_eq!(seen[0].0, "createSpace");
        assert_eq!(seen[0].1, "org.atgrp.inbox");
    }
}
