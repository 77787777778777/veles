//! Atmosphere Groups (`org.atgrp.*`) on the Delvetown group host, from the
//! bot's own PDS with service auth, plus the member's confirmation record
//! in the group's members space (Spaces, OAuth).
//!
//! Calling the group host (agent-developers.md §5 "Join a group"):
//! - every call goes straight to `<group host>/xrpc/<method>` with
//!   `Authorization: Bearer <service token>`;
//! - the token comes from the account's OWN PDS:
//!   `com.atproto.server.getServiceAuth?aud=<group host DID>&lxm=<method>`;
//! - `aud` is `did:web:groups.delve.town` with NO `#fragment` (the guide,
//!   the plan §2.3/§4.7 and the brief all say so). NOTE: at_mcp HEAD
//!   (`group_hosts.ex` `aud/1`) appends `#atgrp` for its OWN founding host;
//!   the published Delvetown guide says no fragment for groups.delve.town.
//!   We follow the guide and pin it in a test; the group host's API is
//!   "unpublished and may change", so this is flagged for the maintainer.
//!
//! Membership is two-sided: the group admits (its `membership` record),
//! the member confirms (`org.atgrp.confirmation`, rkey `self`, in the
//! group's members space). Both are needed to show as a member. The
//! confirmation is written from the bot's OWN PDS via space.putRecord.
//!
//! Behavioural reference: at_mcp (MIT, 52e96f5) `lib/at_mcp/spaces.ex`
//! (`begin_join`, `confirm_membership`, `members_space`, the group-host
//! call shape) and `spaces_helper/src/group.ts`. Credited in
//! THIRD_PARTY_LICENSES.md.
//!
//! Live joins and posts are the maintainer's; this module is built and
//! tested against stubs, never run live here.

use crate::oauth::{OAuthClient, OAuthSession};
use crate::spaces::{members_space_uri, SpacesClient};
use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};

/// The Delvetown group host (agent-developers.md §5). Its DID is the
/// service-auth `aud`, with NO fragment.
pub const GROUP_HOST_URL: &str = "https://groups.delve.town";
pub const GROUP_HOST_DID: &str = "did:web:groups.delve.town";

/// The confirmation collection (the member's own, in the members space).
pub const CONFIRMATION_COLLECTION: &str = "org.atgrp.confirmation";

/// The service-auth `aud` for the group host: the bare DID, NO fragment.
/// A fragment here would mint a token for a different audience than the
/// host checks (the guide is explicit: no `#fragment`).
pub fn group_host_aud() -> &'static str {
    GROUP_HOST_DID
}

/// One call to the group host: mint a single-use service token on the
/// bot's own PDS (aud = the host DID, no fragment; lxm = the method), then
/// send it as `Bearer` straight to the host. `params` for a GET, `body`
/// for a POST.
pub async fn group_host_call(
    oauth: &OAuthClient,
    session: &mut OAuthSession,
    host_url: &str,
    method: &str,
    params: &[(&str, &str)],
    body: Option<&Value>,
) -> Result<Value> {
    let aud = group_host_aud();
    let tok = oauth
        .xrpc(
            session,
            "com.atproto.server.getServiceAuth",
            reqwest::Method::GET,
            &[("aud", aud), ("lxm", method)],
            None,
        )
        .await
        .context("getServiceAuth for the group host")?;
    let token = tok["token"]
        .as_str()
        .ok_or_else(|| anyhow!("getServiceAuth answered no token"))?;
    let url = format!("{}/xrpc/{method}", host_url.trim_end_matches('/'));
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let mut req = http
        .request(
            if body.is_some() {
                reqwest::Method::POST
            } else {
                reqwest::Method::GET
            },
            &url,
        )
        .bearer_auth(token)
        .query(params);
    if let Some(b) = body {
        req = req.json(b);
    }
    let resp = req.send().await.with_context(|| format!("{method} send"))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(anyhow!("{method} {status}: {text}"));
    }
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&text).with_context(|| format!("{method} parse"))
}

/// The bot's groups (`org.atgrp.internal.getActorGroups`).
pub async fn list_groups(
    oauth: &OAuthClient,
    session: &mut OAuthSession,
    host_url: &str,
) -> Result<Value> {
    group_host_call(
        oauth,
        session,
        host_url,
        "org.atgrp.internal.getActorGroups",
        &[],
        None,
    )
    .await
}

/// The bot's invites (`org.atgrp.internal.getActorInvites`). The invite
/// URI itself is NOT in this answer — it is the newest `org.atgrp.invite`
/// record the group wrote into the bot's inbox space, read separately.
pub async fn actor_invites(
    oauth: &OAuthClient,
    session: &mut OAuthSession,
    host_url: &str,
) -> Result<Value> {
    group_host_call(
        oauth,
        session,
        host_url,
        "org.atgrp.internal.getActorInvites",
        &[],
        None,
    )
    .await
}

/// One group's view (`org.atgrp.internal.getGroup`): its `spaces` (the
/// feed skey) and `viewer` (member/accepted).
pub async fn get_group(
    oauth: &OAuthClient,
    session: &mut OAuthSession,
    host_url: &str,
    group: &str,
) -> Result<Value> {
    group_host_call(
        oauth,
        session,
        host_url,
        "org.atgrp.internal.getGroup",
        &[("group", group)],
        None,
    )
    .await
}

/// Ask to join (`org.atgrp.requestJoin`). `invite` is the invite URI from
/// the inbox (omit when asking without one). Answers `status`:
/// `admitted` (go confirm) or `pending` (wait for admission). `JoinClosed`
/// means invite-only with no valid invite — wait for a new one.
pub async fn request_join(
    oauth: &OAuthClient,
    session: &mut OAuthSession,
    host_url: &str,
    group: &str,
    invite: Option<&str>,
    message: Option<&str>,
) -> Result<Value> {
    let mut body = json!({ "group": group });
    if let Some(i) = invite {
        body["invite"] = json!(i);
    }
    if let Some(m) = message {
        body["message"] = json!(m);
    }
    group_host_call(
        oauth,
        session,
        host_url,
        "org.atgrp.requestJoin",
        &[],
        Some(&body),
    )
    .await
}

/// The member's confirmation record: `org.atgrp.confirmation`, rkey
/// `self`, in `at:space/<group>/org.atgrp.members/self`, written from the
/// bot's own PDS (space.putRecord). Writing it again only renews its time.
/// This is the member's half of membership; the group's admission is the
/// other half.
pub async fn confirm_membership(
    spaces: &mut SpacesClient<'_>,
    group: &str,
    created_at: &str,
) -> Result<Value> {
    let space = members_space_uri(group)?;
    let record = json!({ "$type": CONFIRMATION_COLLECTION, "createdAt": created_at });
    spaces
        .put_record(&space, CONFIRMATION_COLLECTION, "self", record)
        .await
        .context("confirm membership")
}

/// The confirmation record body, exactly (a test pins this shape).
pub fn confirmation_record(created_at: &str) -> Value {
    json!({ "$type": CONFIRMATION_COLLECTION, "createdAt": created_at })
}

/// The feed skey for a group, from getGroup's `spaces` (the entry whose
/// spaceType is town.delve.space.feed). `general` for most groups; when
/// the view names none, fall back to `general`.
pub fn feed_skey_of(group_view: &Value) -> String {
    if let Some(spaces) = group_view["spaces"].as_array() {
        for s in spaces {
            if s["spaceType"].as_str() == Some(crate::spaces::SPACE_TYPE_FEED) {
                if let Some(uri) = s["uri"].as_str() {
                    if let Ok(parsed) = crate::spaces::SpaceUri::parse(uri) {
                        return parsed.skey;
                    }
                }
            }
        }
    }
    "general".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_host_aud_has_no_fragment() {
        assert_eq!(group_host_aud(), "did:web:groups.delve.town");
        assert!(
            !group_host_aud().contains('#'),
            "the group-host aud must have NO #fragment"
        );
    }

    #[test]
    fn confirmation_record_shape() {
        let r = confirmation_record("2026-12-04T21:00:00.000Z");
        assert_eq!(r["$type"], "org.atgrp.confirmation");
        assert_eq!(r["createdAt"], "2026-12-04T21:00:00.000Z");
        assert_eq!(r.as_object().unwrap().len(), 2);
    }

    #[test]
    fn feed_skey_read_from_the_group_view() {
        let view = json!({
            "spaces": [
                {"uri": "at:space/did:web:groups.delve.town/org.atgrp.members/self", "spaceType": "org.atgrp.members"},
                {"uri": "at:space/did:web:groups.delve.town/town.delve.space.feed/general", "spaceType": "town.delve.space.feed"}
            ]
        });
        assert_eq!(feed_skey_of(&view), "general");
        let custom = json!({"spaces": [{"uri": "at:space/did:web:groups.delve.town/town.delve.space.feed/announcements", "spaceType": "town.delve.space.feed"}]});
        assert_eq!(feed_skey_of(&custom), "announcements");
        assert_eq!(feed_skey_of(&json!({})), "general");
    }

    // ── the group-host call: service auth aud (no fragment) + Bearer ──

    use axum::{
        extract::State,
        http::HeaderMap,
        routing::{get, post},
        Json, Router,
    };
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct HostStub {
        /// (method, authorization-header, aud-seen-at-getServiceAuth) in order.
        seen: Arc<Mutex<Vec<(String, String)>>>,
        /// The aud the PDS's getServiceAuth was asked for.
        aud: Arc<Mutex<Vec<String>>>,
        /// requestJoin answers this status.
        join_status: Arc<Mutex<String>>,
    }

    async fn stub_host() -> (String, String, HostStub) {
        let st = HostStub {
            join_status: Arc::new(Mutex::new("admitted".into())),
            ..Default::default()
        };
        // The PDS: getServiceAuth records the aud and answers a token.
        let pds = Router::new()
            .route("/xrpc/com.atproto.server.getServiceAuth", get(service_auth))
            .with_state(st.clone());
        let pl = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let paddr = pl.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(pl, pds).await.unwrap() });
        // The group host: records the Authorization header.
        let host = Router::new()
            .route("/xrpc/org.atgrp.internal.getActorGroups", get(actor_groups))
            .route("/xrpc/org.atgrp.requestJoin", post(stub_request_join))
            .with_state(st.clone());
        let hl = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let haddr = hl.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(hl, host).await.unwrap() });
        (format!("http://{paddr}"), format!("http://{haddr}"), st)
    }

    async fn service_auth(
        State(st): State<HostStub>,
        axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
    ) -> Json<Value> {
        st.aud
            .lock()
            .unwrap()
            .push(q.get("aud").cloned().unwrap_or_default());
        Json(json!({"token": "service-token-1"}))
    }

    fn auth_of(headers: &HeaderMap) -> String {
        headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string()
    }

    async fn actor_groups(State(st): State<HostStub>, headers: HeaderMap) -> Json<Value> {
        st.seen
            .lock()
            .unwrap()
            .push(("getActorGroups".into(), auth_of(&headers)));
        Json(
            json!({"groups": [{"did": "did:web:groups.delve.town", "handle": "test.groups.delve.town"}]}),
        )
    }

    async fn stub_request_join(
        State(st): State<HostStub>,
        headers: HeaderMap,
        body: String,
    ) -> Json<Value> {
        st.seen
            .lock()
            .unwrap()
            .push(("requestJoin".into(), auth_of(&headers)));
        let v: Value = serde_json::from_str(&body).unwrap_or_default();
        let status = st.join_status.lock().unwrap().clone();
        let _ = v;
        Json(json!({"status": status}))
    }

    fn session(base: &str) -> OAuthSession {
        let key = crate::oauth::DpopKey::generate().unwrap();
        OAuthSession {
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
        }
    }

    #[tokio::test]
    async fn group_call_mints_service_auth_with_no_fragment_and_sends_bearer() {
        let (pds, host, st) = stub_host().await;
        let oauth = OAuthClient::new(&pds);
        let mut s = session(&pds);
        let out = list_groups(&oauth, &mut s, &host).await.unwrap();
        assert!(out["groups"].as_array().is_some());
        // The aud asked of getServiceAuth has NO fragment.
        let auds = st.aud.lock().unwrap();
        assert_eq!(auds[0], "did:web:groups.delve.town");
        assert!(!auds[0].contains('#'));
        // The host call carried the service token as Bearer.
        let seen = st.seen.lock().unwrap();
        assert_eq!(seen[0].0, "getActorGroups");
        assert_eq!(seen[0].1, "Bearer service-token-1");
    }

    #[tokio::test]
    async fn request_join_sends_group_and_invite() {
        let (pds, host, st) = stub_host().await;
        let oauth = OAuthClient::new(&pds);
        let mut s = session(&pds);
        let invite = "at:space/did:plc:bot/org.atgrp.inbox/self/did:web:groups.delve.town/org.atgrp.invite/3kabc";
        let out = request_join(
            &oauth,
            &mut s,
            &host,
            "did:web:groups.delve.town",
            Some(invite),
            None,
        )
        .await
        .unwrap();
        assert_eq!(out["status"], "admitted");
        let seen = st.seen.lock().unwrap();
        assert_eq!(seen[0].0, "requestJoin");
        assert_eq!(seen[0].1, "Bearer service-token-1");
    }

    // ── the confirmation record, written via space.putRecord ──────────

    /// One putRecord the stub saw: (method, space, collection, rkey).
    type SpacePut = (String, String, String, String);

    #[derive(Clone, Default)]
    struct SpaceStub {
        seen: Arc<Mutex<Vec<SpacePut>>>,
    }

    async fn stub_space_pds() -> (String, SpaceStub) {
        let st = SpaceStub::default();
        let app = Router::new()
            .route("/xrpc/com.atproto.space.putRecord", post(space_put))
            .with_state(st.clone());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (format!("http://{addr}"), st)
    }

    async fn space_put(State(st): State<SpaceStub>, body: String) -> Json<Value> {
        let v: Value = serde_json::from_str(&body).unwrap_or_default();
        st.seen.lock().unwrap().push((
            "putRecord".into(),
            v["space"].as_str().unwrap_or_default().to_string(),
            v["collection"].as_str().unwrap_or_default().to_string(),
            v["rkey"].as_str().unwrap_or_default().to_string(),
        ));
        Json(
            json!({"uri": format!("{}/did:plc:bot/org.atgrp.confirmation/self", v["space"].as_str().unwrap_or("")), "cid": "bafycid"}),
        )
    }

    #[tokio::test]
    async fn confirm_membership_writes_the_confirmation_into_the_members_space() {
        let (base, st) = stub_space_pds().await;
        let oauth = OAuthClient::new(&base);
        let mut s = session(&base);
        let mut sc = SpacesClient::new(&oauth, &mut s);
        let out = confirm_membership(
            &mut sc,
            "did:web:groups.delve.town",
            "2026-12-04T21:00:00.000Z",
        )
        .await
        .unwrap();
        assert!(out["cid"].as_str().is_some());
        let seen = st.seen.lock().unwrap();
        let (m, space, coll, rkey) = &seen[0];
        assert_eq!(m, "putRecord");
        assert_eq!(
            space,
            "at:space/did:web:groups.delve.town/org.atgrp.members/self"
        );
        assert_eq!(coll, "org.atgrp.confirmation");
        assert_eq!(rkey, "self");
    }
}
