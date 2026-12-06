//! Standing in the Town (PLAN-delve-town.md §4.2, T2): the join, the bot
//! self-label, the Town profile, and the status that reports each.
//!
//! These are OPERATOR acts (D4): joining accepts Delvetown's terms and its
//! AI Agent Policy for the account, so a person decides it — never a model
//! tool. The functions here are the plugin-side mechanics the module's
//! `/delve` command and the `veles delve` CLI call; the owner gate lives in
//! the command (`Cap::All`), not here.
//!
//! The label and the profile are read-merge-write with `swapRecord`
//! compare-and-swap: read the current record, merge our fields in keeping
//! every other label and field, write with the CID we read. A concurrent
//! edit answers `InvalidSwap` → re-read and retry ONCE; a record that is
//! not there answers `RecordNotFound` → write fresh.

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use crate::network::Network;
use crate::pds::PdsClient;

/// The membership procedure and read (the Town's namespace).
pub const JOIN_METHOD: &str = "town.delve.membership.join";
pub const GET_MEMBERSHIP_METHOD: &str = "town.delve.membership.getMembership";
/// The principal's half of the ident.link pair lives in their repo.
pub const ENDORSEMENT_COLLECTION: &str = "link.ident.endorsement";
/// The profile rkey atproto uses for the singleton actor profile.
pub const PROFILE_RKEY: &str = "self";
/// The self-label value the AI Agent Policy requires on the account.
pub const BOT_LABEL: &str = "bot";

/// What `veles delve profile` writes, from `[platforms.atproto.delve]`.
#[derive(Debug, Clone, Default)]
pub struct ProfileFields {
    pub display_name: String,
    pub description: String,
    pub disclosure_url: String,
}

/// The join answer the Town records (and `getMembership` reports).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Membership {
    pub enabled: bool,
    pub did: String,
    pub joined: String,
    pub status: String,
    pub suspended: bool,
    pub revision: String,
    pub participation: String,
}

impl Membership {
    /// Parse the `{enabled, membership:{…}}` answer shape.
    pub fn from_answer(v: &Value) -> Self {
        let m = v.get("membership").unwrap_or(v);
        let s = |k: &str| {
            m.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        Self {
            enabled: v.get("enabled").and_then(Value::as_bool).unwrap_or(false),
            did: s("did"),
            joined: s("joined"),
            status: s("status"),
            suspended: m.get("suspended").and_then(Value::as_bool).unwrap_or(false),
            revision: s("revision"),
            participation: s("participation"),
        }
    }
}

/// Read one record of the bot's own repo: `Ok(None)` when it is not there
/// (`RecordNotFound`), `Ok(Some((cid, value)))` when it is. Any other error
/// propagates. The CID is what a later `swapRecord` compares against.
async fn read_own(
    client: &PdsClient,
    collection: &str,
    rkey: &str,
) -> Result<Option<(String, Value)>> {
    match client.get_record(client.did(), collection, rkey).await {
        Ok(v) => {
            let cid = v
                .get("cid")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let value = v.get("value").cloned().unwrap_or(Value::Null);
            Ok(Some((cid, value)))
        }
        Err(e) if crate::pds::is_record_not_found(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Read-merge-write one record of the bot's repo with compare-and-swap.
/// `merge` folds our fields into the current value (or a fresh object when
/// the record is absent), keeping everything else. `InvalidSwap` re-reads
/// and retries ONCE; a second mismatch is surfaced, not looped.
async fn merge_write(
    client: &PdsClient,
    collection: &str,
    rkey: &str,
    merge: impl Fn(Value) -> Value,
) -> Result<(String, String)> {
    for attempt in 0..2 {
        let current = read_own(client, collection, rkey).await?;
        let (swap, base) = match current {
            Some((cid, value)) => (Some(cid), value),
            None => (None, json!({})),
        };
        let record = merge(base);
        match client
            .put_record(collection, rkey, record, swap.as_deref())
            .await
        {
            Ok(written) => return Ok(written),
            Err(e) if crate::pds::is_invalid_swap(&e) && attempt == 0 => continue,
            Err(e) => return Err(e),
        }
    }
    Err(anyhow!(
        "{collection}/{rkey}: still changing after a re-read (InvalidSwap twice)"
    ))
}

/// Merge the `bot` self-label into a profile record, keeping every other
/// label and field. The labels live in `com.atproto.label.defs#selfLabels`
/// (`{values:[{val:…}]}`); a record with no labels gains the shape. A
/// record with no `$type` (a fresh write to an absent profile) gains the
/// shared profile's type, so the write is a valid record on any account.
pub fn merge_bot_label(mut record: Value) -> Value {
    if !record.is_object() {
        record = json!({});
    }
    if record
        .get("$type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .is_empty()
    {
        record["$type"] = json!(Network::DELVE.self_label_profile());
    }
    let labels = record
        .get("labels")
        .and_then(|l| l.get("values"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let already = labels
        .iter()
        .any(|l| l.get("val").and_then(Value::as_str) == Some(BOT_LABEL));
    if !already {
        let mut values = labels;
        values.push(json!({ "val": BOT_LABEL }));
        record["labels"] = json!({
            "$type": "com.atproto.label.defs#selfLabels",
            "values": values,
        });
    }
    record
}

/// Is the `bot` self-label present on a profile record?
pub fn has_bot_label(record: &Value) -> bool {
    record
        .get("labels")
        .and_then(|l| l.get("values"))
        .and_then(Value::as_array)
        .is_some_and(|vals| {
            vals.iter()
                .any(|l| l.get("val").and_then(Value::as_str) == Some(BOT_LABEL))
        })
}

/// Ensure the `bot` self-label on the SHARED profile record
/// (`app.bsky.actor.profile`, the same on every network), read-merge-write
/// with `swapRecord`, keeping every other label and field.
pub async fn ensure_bot_label(client: &PdsClient) -> Result<(String, String)> {
    let collection = Network::DELVE.self_label_profile();
    merge_write(client, collection, PROFILE_RKEY, merge_bot_label).await
}

/// Merge the Town profile fields into a `town.delve.actor.profile` record,
/// keeping any other field. Empty configured fields are left untouched (a
/// blank `display_name` in config does not erase a set one).
pub fn merge_profile(fields: &ProfileFields, mut record: Value) -> Value {
    if !record.is_object() {
        record = json!({});
    }
    record["$type"] = json!(Network::DELVE.profile());
    if !fields.display_name.trim().is_empty() {
        record["displayName"] = json!(fields.display_name);
    }
    if !fields.description.trim().is_empty() {
        record["description"] = json!(fields.description);
    }
    if !fields.disclosure_url.trim().is_empty() {
        record["disclosureUrl"] = json!(fields.disclosure_url);
    }
    record
}

/// Write the Town profile from config, read-merge-write with `swapRecord`.
pub async fn write_profile(client: &PdsClient, fields: &ProfileFields) -> Result<(String, String)> {
    let collection = Network::DELVE.profile();
    let fields = fields.clone();
    merge_write(client, &collection, PROFILE_RKEY, move |base| {
        merge_profile(&fields, base)
    })
    .await
}

/// Does the Town profile carry a non-empty description? The join refuses
/// without it (the AI Agent Policy: a description of what the AI does).
pub fn profile_has_description(record: &Value) -> bool {
    record
        .get("description")
        .and_then(Value::as_str)
        .is_some_and(|d| !d.trim().is_empty())
}

/// Why the join may not proceed, checked BEFORE any join call: the `bot`
/// label must be on the shared profile and the Town profile must have a
/// description. `Ok(())` when both hold.
pub async fn join_preconditions(client: &PdsClient) -> Result<()> {
    let label = read_own(client, Network::DELVE.self_label_profile(), PROFILE_RKEY).await?;
    let label_on = label.as_ref().is_some_and(|(_, v)| has_bot_label(v));
    if !label_on {
        return Err(anyhow!(
            "the `bot` self-label is not on the account profile — run `veles delve profile` first \
             (the AI Agent Policy requires the label before joining)"
        ));
    }
    let town = read_own(client, &Network::DELVE.profile(), PROFILE_RKEY).await?;
    let described = town
        .as_ref()
        .is_some_and(|(_, v)| profile_has_description(v));
    if !described {
        return Err(anyhow!(
            "the Town profile has no description — run `veles delve profile` first \
             (the AI Agent Policy requires a description of what the AI does)"
        ));
    }
    Ok(())
}

/// Join the Town: `town.delve.membership.join` through the account's PDS
/// with the Town AppView proxy, body exactly
/// `{"inviteCode":"<code>","participation":"aiSystem"}`. `participation`
/// is recorded once and never changes. The invite is read from a file by
/// the caller and is NEVER logged (only the answer is). Preconditions
/// (label + description) are checked first; a refusal sends no join.
pub async fn join(client: &PdsClient, invite_code: &str) -> Result<Membership> {
    let code = invite_code.trim();
    if code.is_empty() {
        return Err(anyhow!("no invite code (read it from --invite-file)"));
    }
    join_preconditions(client).await?;
    let body = json!({ "inviteCode": code, "participation": "aiSystem" });
    let answer = client
        .procedure(JOIN_METHOD, &body, Some(Network::DELVE.proxy))
        .await
        .map_err(|e| {
            // X3/F5 follow-up: the Town's error answer can ECHO the invite
            // code, and pds.rs builds the procedure error as
            // "{method} {status}: {text}" with the WHOLE response body. This
            // error is both logged (`{e:#}` in the adapter's join arm) and
            // returned as the RpcError, so redact every occurrence of the
            // trimmed code across the whole chain. The status + error name
            // stay - they are what the owner needs to diagnose a failed join.
            let msg = format!("{e:#}").replace(code, "<invite>");
            anyhow!("{msg}")
        })?;
    Ok(Membership::from_answer(&answer))
}

/// Read the membership the Town reports for the bot.
pub async fn get_membership(client: &PdsClient) -> Result<Membership> {
    let answer = client
        .query(GET_MEMBERSHIP_METHOD, &[], Some(Network::DELVE.proxy))
        .await?;
    Ok(Membership::from_answer(&answer))
}

/// One half of the ident.link principal pair.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PrincipalHalf {
    /// The principal DID this half names (the agent-of target).
    pub principal: String,
    /// Whether the half is present and confirms the pair.
    pub present: bool,
    /// The lookup FAILED (PLC or PDS): the half is unknown, not absent.
    /// `present` is false and `reason` names the failure. A clean
    /// RecordNotFound or a record naming another agent is absent
    /// (`present` false, `unreadable` false), not this.
    pub unreadable: bool,
    /// Why the half is unreadable (empty unless `unreadable`).
    pub reason: String,
}

/// The agent's half: its DID document lists
/// `https://ident.link/agent-of/<principal DID>` in `alsoKnownAs`. Read
/// from the PLC directory (a public document, no session).
pub async fn agent_half(client: &PdsClient, plc_directory: &str) -> Result<PrincipalHalf> {
    let url = format!("{}/{}", plc_directory.trim_end_matches('/'), client.did());
    let resp = client.http_get(&url).await?;
    let doc: Value = serde_json::from_str(&resp).unwrap_or(Value::Null);
    let prefix = "https://ident.link/agent-of/";
    let principal = doc
        .get("alsoKnownAs")
        .and_then(Value::as_array)
        .and_then(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .find_map(|s| s.strip_prefix(prefix))
        })
        .unwrap_or_default()
        .to_string();
    Ok(PrincipalHalf {
        present: !principal.is_empty(),
        principal,
        ..Default::default()
    })
}

/// The principal's half: their repo holds `link.ident.endorsement` with
/// rkey = the agent's DID and `{"agent":"<agent DID>"}`. No AppView serves
/// that collection (both public.api.bsky.app and api.delve.town answer
/// RecordNotFound), so it reads from the principal's OWN PDS: resolve the
/// principal DID's PLC document (the same path `agent_half` uses), take
/// the `#atproto_pds` serviceEndpoint, and do an unauthenticated
/// `com.atproto.repo.getRecord` there. `present` = the record's `agent`
/// is the bot DID. A lookup that FAILS (PLC unreachable, no PDS endpoint,
/// the PDS errors) is `unreadable` with the reason — never a bare
/// "absent". Absent stays for a clean RecordNotFound or a record naming
/// another agent.
pub async fn principal_half(
    client: &PdsClient,
    principal_did: &str,
    plc_directory: &str,
) -> Result<PrincipalHalf> {
    if principal_did.is_empty() {
        return Ok(PrincipalHalf::default());
    }
    let unreadable = |reason: String| PrincipalHalf {
        principal: principal_did.to_string(),
        present: false,
        unreadable: true,
        reason,
    };
    // Resolve the principal's PDS from their PLC document.
    let url = format!("{}/{}", plc_directory.trim_end_matches('/'), principal_did);
    let resp = match client.http_get(&url).await {
        Ok(r) => r,
        Err(e) => {
            return Ok(unreadable(format!(
                "the principal's PLC document could not be read: {e:#}"
            )))
        }
    };
    let doc: Value = serde_json::from_str(&resp).unwrap_or(Value::Null);
    let pds = doc
        .get("service")
        .and_then(Value::as_array)
        .and_then(|a| {
            a.iter().find_map(|s| {
                let id = s.get("id").and_then(Value::as_str)?;
                (id == "#atproto_pds" || id.ends_with("#atproto_pds"))
                    .then(|| s.get("serviceEndpoint").and_then(Value::as_str))?
            })
        })
        .unwrap_or_default();
    if pds.is_empty() {
        return Ok(unreadable(
            "the principal's PLC document names no #atproto_pds endpoint".to_string(),
        ));
    }
    // Read the endorsement from the principal's own PDS (unauthenticated).
    let v = client
        .get_record_at(pds, principal_did, ENDORSEMENT_COLLECTION, client.did())
        .await;
    match v {
        Ok(rec) => {
            let agent = rec
                .get("value")
                .and_then(|v| v.get("agent"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            Ok(PrincipalHalf {
                present: agent == client.did(),
                principal: principal_did.to_string(),
                ..Default::default()
            })
        }
        Err(e) if crate::pds::is_record_not_found(&e) => Ok(PrincipalHalf {
            present: false,
            principal: principal_did.to_string(),
            ..Default::default()
        }),
        Err(e) => Ok(unreadable(format!(
            "the principal's PDS could not be read: {e:#}"
        ))),
    }
}

/// How one half reads in the report: present, absent (a clean
/// RecordNotFound or a record naming another agent), or unknown (the
/// lookup failed — the reason named, never a bare "absent").
fn half_state(h: &PrincipalHalf) -> String {
    if h.present {
        "present".to_string()
    } else if h.unreadable {
        format!("unknown ({})", h.reason)
    } else {
        "absent".to_string()
    }
}

/// The standing report `veles delve status` / `/delve status` renders:
/// membership, the label, the Town profile, and each half of the pair.
#[derive(Debug, Clone, Default)]
pub struct Status {
    pub membership: Membership,
    pub label_present: bool,
    pub town_profile_present: bool,
    pub town_description_present: bool,
    pub agent_half: PrincipalHalf,
    pub principal_half: PrincipalHalf,
}

impl Status {
    /// A human-readable report (the command/CLI prints this).
    pub fn render(&self) -> String {
        let m = &self.membership;
        let membership = if m.did.is_empty() && m.status.is_empty() {
            "not joined".to_string()
        } else {
            format!(
                "status={} participation={} suspended={} enabled={}",
                if m.status.is_empty() { "?" } else { &m.status },
                if m.participation.is_empty() {
                    "?"
                } else {
                    &m.participation
                },
                m.suspended,
                m.enabled
            )
        };
        let pair = if self.agent_half.present && self.principal_half.present {
            format!("confirmed (agent of {})", self.agent_half.principal)
        } else {
            format!(
                "agent half: {}, principal half: {}",
                half_state(&self.agent_half),
                half_state(&self.principal_half)
            )
        };
        format!(
            "membership: {membership}\n\
             bot label: {}\n\
             Town profile: {} (description: {})\n\
             principal pair: {pair}",
            if self.label_present {
                "present"
            } else {
                "absent"
            },
            if self.town_profile_present {
                "present"
            } else {
                "absent"
            },
            if self.town_description_present {
                "present"
            } else {
                "absent"
            },
        )
    }
}

/// Gather the standing report. `principal_did` is the configured principal
/// (empty = no pair configured); `plc_directory` is the PLC directory base.
pub async fn status(
    client: &PdsClient,
    principal_did: &str,
    plc_directory: &str,
) -> Result<Status> {
    let membership = get_membership(client).await.unwrap_or_default();
    let label = read_own(client, Network::DELVE.self_label_profile(), PROFILE_RKEY).await?;
    let town = read_own(client, &Network::DELVE.profile(), PROFILE_RKEY).await?;
    let agent_half = agent_half(client, plc_directory).await.unwrap_or_default();
    // A failed principal-half lookup is UNKNOWN, never a bare "absent":
    // principal_half already returns Ok(unreadable) on a PLC/PDS failure,
    // and any unexpected Err is mapped to unreadable here too (the old
    // unwrap_or_default turned every failure into "absent").
    let principal_half = match principal_half(client, principal_did, plc_directory).await {
        Ok(h) => h,
        Err(e) => PrincipalHalf {
            principal: principal_did.to_string(),
            present: false,
            unreadable: true,
            reason: format!("the principal half could not be read: {e:#}"),
        },
    };
    Ok(Status {
        membership,
        label_present: label.as_ref().is_some_and(|(_, v)| has_bot_label(v)),
        town_profile_present: town.is_some(),
        town_description_present: town
            .as_ref()
            .is_some_and(|(_, v)| profile_has_description(v)),
        agent_half,
        principal_half,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use axum::{extract::Query, http::HeaderMap, routing::get, routing::post, Json, Router};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    /// What the stub PDS saw and how it answers. The profile/label records
    /// are held in `records` keyed `collection/rkey`; `put_swap_fail` makes
    /// the FIRST putRecord of a collection answer InvalidSwap once (then
    /// succeed), to exercise the re-read-and-retry.
    #[derive(Default)]
    struct State {
        records: HashMap<String, (String, Value)>,
        puts: Vec<(String, Option<String>, Value)>,
        joins: Vec<(Value, Option<String>)>,
        /// When set, the join procedure answers 400 with this raw body
        /// (the Town echoing the invite code in its error answer).
        join_error: Option<String>,
        put_swap_fail: HashMap<String, usize>,
        membership: Value,
        endorsement: Option<Value>,
        plc_doc: Value,
    }

    async fn stub(state: Arc<Mutex<State>>) -> String {
        let (g, p, j, m, e) = (
            state.clone(),
            state.clone(),
            state.clone(),
            state.clone(),
            state.clone(),
        );
        let app = Router::new()
            .route(
                "/xrpc/com.atproto.server.createSession",
                post(|| async {
                    Json(json!({"accessJwt":"a","refreshJwt":"r",
                        "did":"did:plc:bot","handle":"bot.example"}))
                }),
            )
            .route(
                "/xrpc/com.atproto.repo.getRecord",
                get(move |q: Query<HashMap<String, String>>| {
                    let st = g.clone();
                    async move {
                        let repo = q.get("repo").cloned().unwrap_or_default();
                        let collection = q.get("collection").cloned().unwrap_or_default();
                        let rkey = q.get("rkey").cloned().unwrap_or_default();
                        let key = format!("{collection}/{rkey}");
                        let s = st.lock().unwrap();
                        // The principal's endorsement reads from `endorsement`
                        // (a repo we do not host); the bot's own from `records`.
                        if repo != "did:plc:bot" && collection == ENDORSEMENT_COLLECTION {
                            return match &s.endorsement {
                                Some(value) => (
                                    axum::http::StatusCode::OK,
                                    Json(json!({"uri":format!("at://{repo}/{key}"),
                                        "cid":"cE","value":value})),
                                ),
                                None => (
                                    axum::http::StatusCode::BAD_REQUEST,
                                    Json(json!({"error":"RecordNotFound","message":"gone"})),
                                ),
                            };
                        }
                        match s.records.get(&key) {
                            Some((cid, value)) => (
                                axum::http::StatusCode::OK,
                                Json(json!({"uri":format!("at://did:plc:bot/{key}"),
                                    "cid":cid,"value":value})),
                            ),
                            None => (
                                axum::http::StatusCode::BAD_REQUEST,
                                Json(json!({"error":"RecordNotFound","message":"gone"})),
                            ),
                        }
                    }
                }),
            )
            .route(
                "/xrpc/com.atproto.repo.putRecord",
                post(move |Json(body): Json<Value>| {
                    let st = p.clone();
                    async move {
                        let collection =
                            body["collection"].as_str().unwrap_or_default().to_string();
                        let rkey = body["rkey"].as_str().unwrap_or_default().to_string();
                        let key = format!("{collection}/{rkey}");
                        let swap = body
                            .get("swapRecord")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        let record = body["record"].clone();
                        let mut s = st.lock().unwrap();
                        s.puts.push((key.clone(), swap.clone(), record.clone()));
                        // A configured one-shot InvalidSwap for this collection.
                        if let Some(n) = s.put_swap_fail.get_mut(&collection) {
                            if *n > 0 {
                                *n -= 1;
                                return (
                                    axum::http::StatusCode::BAD_REQUEST,
                                    Json(json!({"error":"InvalidSwap","message":"stale cid"})),
                                );
                            }
                        }
                        // Compare-and-swap: a swap that does not match the held CID fails.
                        if let Some(want) = &swap {
                            let held = s.records.get(&key).map(|(c, _)| c.clone());
                            if held.as_deref() != Some(want.as_str()) {
                                return (
                                    axum::http::StatusCode::BAD_REQUEST,
                                    Json(json!({"error":"InvalidSwap","message":"mismatch"})),
                                );
                            }
                        }
                        let cid = format!("cid{}", s.puts.len());
                        s.records.insert(key.clone(), (cid.clone(), record));
                        (
                            axum::http::StatusCode::OK,
                            Json(json!({"uri":format!("at://did:plc:bot/{key}"),"cid":cid})),
                        )
                    }
                }),
            )
            .route(
                "/xrpc/town.delve.membership.join",
                post(move |h: HeaderMap, Json(body): Json<Value>| {
                    let st = j.clone();
                    async move {
                        let proxy = h
                            .get("atproto-proxy")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string);
                        st.lock().unwrap().joins.push((body, proxy));
                        if let Some(raw) = st.lock().unwrap().join_error.clone() {
                            return (
                                axum::http::StatusCode::BAD_REQUEST,
                                [(axum::http::header::CONTENT_TYPE, "application/json")],
                                raw,
                            );
                        }
                        (
                            axum::http::StatusCode::OK,
                            [(axum::http::header::CONTENT_TYPE, "application/json")],
                            json!({"enabled":true,"membership":{
                                "did":"did:plc:bot","joined":"2026-12-04T00:00:00Z",
                                "status":"active","suspended":false,"revision":"r1",
                                "participation":"aiSystem"}})
                            .to_string(),
                        )
                    }
                }),
            )
            .route(
                "/xrpc/town.delve.membership.getMembership",
                get(move || {
                    let st = m.clone();
                    async move { Json(st.lock().unwrap().membership.clone()) }
                }),
            )
            // The PLC directory's DID document, served at /<did> (a capture
            // param: a literal `did:plc:…` segment is invalid axum routing).
            .route(
                "/:did",
                get(move || {
                    let st = e.clone();
                    async move { Json(st.lock().unwrap().plc_doc.clone()) }
                }),
            );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        url
    }

    /// Seed the label + Town profile so the join preconditions hold.
    fn seed_ready(s: &mut State) {
        s.records.insert(
            "app.bsky.actor.profile/self".into(),
            ("cL".into(), merge_bot_label(json!({"displayName":"Bot"}))),
        );
        s.records.insert(
            "town.delve.actor.profile/self".into(),
            ("cT".into(), json!({"description":"an AI that replies"})),
        );
    }

    #[tokio::test]
    async fn join_sends_the_exact_body_through_the_town_proxy() {
        let state = Arc::new(Mutex::new(State::default()));
        seed_ready(&mut state.lock().unwrap());
        let url = stub(state.clone()).await;
        let c = PdsClient::login(&url, &url, "bot.example", "pw")
            .await
            .unwrap();
        let m = join(&c, "INVITE-123").await.unwrap();
        assert_eq!(m.status, "active");
        assert_eq!(m.participation, "aiSystem");
        let s = state.lock().unwrap();
        assert_eq!(s.joins.len(), 1);
        let (body, proxy) = &s.joins[0];
        assert_eq!(body["inviteCode"], "INVITE-123");
        assert_eq!(body["participation"], "aiSystem");
        assert_eq!(
            body.as_object().unwrap().len(),
            2,
            "exactly inviteCode + participation"
        );
        assert_eq!(
            proxy.as_deref(),
            Some("did:web:api.delve.town#bsky_appview")
        );
    }

    #[tokio::test]
    async fn join_refuses_without_the_label_and_sends_nothing() {
        let state = Arc::new(Mutex::new(State::default()));
        // Town profile described, but NO bot label.
        state.lock().unwrap().records.insert(
            "town.delve.actor.profile/self".into(),
            ("cT".into(), json!({"description":"an AI"})),
        );
        let url = stub(state.clone()).await;
        let c = PdsClient::login(&url, &url, "bot.example", "pw")
            .await
            .unwrap();
        let err = join(&c, "X").await.unwrap_err();
        assert!(err.to_string().contains("bot"), "{err}");
        assert!(
            state.lock().unwrap().joins.is_empty(),
            "no join call on refusal"
        );
    }

    #[tokio::test]
    async fn join_refuses_without_a_town_description() {
        let state = Arc::new(Mutex::new(State::default()));
        state.lock().unwrap().records.insert(
            "app.bsky.actor.profile/self".into(),
            ("cL".into(), merge_bot_label(json!({}))),
        );
        // Town profile present but no description.
        state.lock().unwrap().records.insert(
            "town.delve.actor.profile/self".into(),
            ("cT".into(), json!({"displayName":"Bot"})),
        );
        let url = stub(state.clone()).await;
        let c = PdsClient::login(&url, &url, "bot.example", "pw")
            .await
            .unwrap();
        let err = join(&c, "X").await.unwrap_err();
        assert!(err.to_string().contains("description"), "{err}");
        assert!(state.lock().unwrap().joins.is_empty());
    }

    /// X3/F5: the join FAILURE error never carries the invite. The adapter's
    /// join arm logs exactly this error (`{e:#}`) on failure, so the property
    /// the log line relies on is pinned here: a precondition refusal names the
    /// missing label/description, never the code the caller passed.
    #[tokio::test]
    async fn a_join_failure_error_never_carries_the_invite() {
        let state = Arc::new(Mutex::new(State::default()));
        // No label, no description: the precondition refuses before any join.
        let url = stub(state.clone()).await;
        let c = PdsClient::login(&url, &url, "bot.example", "pw")
            .await
            .unwrap();
        let secret = "SECRET-INVITE-abc123";
        let err = join(&c, secret).await.unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            !msg.contains(secret) && !msg.contains("SECRET-INVITE"),
            "the join failure error must not carry the invite: {msg}"
        );
        assert!(
            state.lock().unwrap().joins.is_empty(),
            "no join call on refusal"
        );
    }

    /// X3/F5 follow-up: the Town's join error answer ECHOES the invite code
    /// (pds.rs builds "{method} {status}: {text}" with the WHOLE response
    /// body). The error the adapter logs (`{e:#}`) and returns as the
    /// RpcError must never carry the code - redact every occurrence of the
    /// trimmed code to `<invite>`, keeping the status + error name the owner
    /// needs to diagnose the failed join.
    #[tokio::test]
    async fn a_join_error_echoing_the_invite_is_redacted() {
        let state = Arc::new(Mutex::new(State::default()));
        seed_ready(&mut state.lock().unwrap());
        state.lock().unwrap().join_error = Some(
            r#"{"error":"InvalidInvite","message":"invite SECRET-INVITE-abc123 is not valid"}"#
                .to_string(),
        );
        let url = stub(state.clone()).await;
        let c = PdsClient::login(&url, &url, "bot.example", "pw")
            .await
            .unwrap();
        // Padded: the redaction keys on the TRIMMED code.
        let err = join(&c, "  SECRET-INVITE-abc123  ").await.unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            !msg.contains("SECRET-INVITE-abc123") && !msg.contains("SECRET-INVITE"),
            "the join error must not carry the invite: {msg}"
        );
        assert!(
            msg.contains("<invite>"),
            "the code is redacted to <invite>: {msg}"
        );
        assert!(
            msg.contains("InvalidInvite") && msg.contains("400"),
            "the status + error name stay for diagnosis: {msg}"
        );
        assert_eq!(
            state.lock().unwrap().joins.len(),
            1,
            "the join reached the network (this is the PDS-error path)"
        );
    }

    #[tokio::test]
    async fn the_label_merge_keeps_other_labels_and_fields_and_swaps() {
        let state = Arc::new(Mutex::new(State::default()));
        state.lock().unwrap().records.insert(
            "app.bsky.actor.profile/self".into(),
            (
                "cL".into(),
                json!({
                    "displayName":"Bot",
                    "description":"keep me",
                    "labels":{"$type":"com.atproto.label.defs#selfLabels",
                        "values":[{"val":"porn"}]}
                }),
            ),
        );
        let url = stub(state.clone()).await;
        let c = PdsClient::login(&url, &url, "bot.example", "pw")
            .await
            .unwrap();
        ensure_bot_label(&c).await.unwrap();
        let s = state.lock().unwrap();
        let (key, swap, record) = s.puts.last().unwrap();
        assert_eq!(key, "app.bsky.actor.profile/self");
        assert_eq!(swap.as_deref(), Some("cL"), "swapRecord is the CID read");
        assert_eq!(record["displayName"], "Bot", "other fields kept");
        assert_eq!(record["description"], "keep me");
        let vals = record["labels"]["values"].as_array().unwrap();
        let names: Vec<&str> = vals.iter().map(|v| v["val"].as_str().unwrap()).collect();
        assert!(names.contains(&"porn"), "the other label kept: {names:?}");
        assert!(names.contains(&"bot"), "the bot label added: {names:?}");
    }

    #[tokio::test]
    async fn invalid_swap_re_reads_and_retries_once() {
        let state = Arc::new(Mutex::new(State::default()));
        {
            let mut s = state.lock().unwrap();
            s.records.insert(
                "town.delve.actor.profile/self".into(),
                ("cT".into(), json!({"displayName":"Old"})),
            );
            // The first putRecord of the Town profile answers InvalidSwap once.
            s.put_swap_fail.insert("town.delve.actor.profile".into(), 1);
        }
        let url = stub(state.clone()).await;
        let c = PdsClient::login(&url, &url, "bot.example", "pw")
            .await
            .unwrap();
        let fields = ProfileFields {
            display_name: "New".into(),
            ..Default::default()
        };
        write_profile(&c, &fields).await.unwrap();
        let s = state.lock().unwrap();
        let puts: Vec<_> = s
            .puts
            .iter()
            .filter(|(k, _, _)| k == "town.delve.actor.profile/self")
            .collect();
        assert_eq!(puts.len(), 2, "one failed swap + one retry: {:?}", puts);
        // The retry re-read the (unchanged) record and swapped its CID again.
        assert_eq!(puts[1].1.as_deref(), Some("cT"));
        assert_eq!(
            s.records["town.delve.actor.profile/self"].1["displayName"],
            "New"
        );
    }

    #[tokio::test]
    async fn record_not_found_writes_fresh_without_a_swap() {
        let state = Arc::new(Mutex::new(State::default()));
        let url = stub(state.clone()).await;
        let c = PdsClient::login(&url, &url, "bot.example", "pw")
            .await
            .unwrap();
        // No profile record at all.
        ensure_bot_label(&c).await.unwrap();
        let s = state.lock().unwrap();
        let (key, swap, record) = s.puts.last().unwrap();
        assert_eq!(key, "app.bsky.actor.profile/self");
        assert_eq!(swap, &None, "a fresh write carries no swapRecord");
        assert!(has_bot_label(record));
        assert_eq!(
            record["$type"], "app.bsky.actor.profile",
            "a fresh label write carries the shared profile's $type"
        );
    }

    #[tokio::test]
    async fn status_reports_membership_label_profile_and_the_pair() {
        let state = Arc::new(Mutex::new(State::default()));
        {
            let mut s = state.lock().unwrap();
            seed_ready(&mut s);
            s.membership = json!({"enabled":true,"membership":{
                "did":"did:plc:bot","status":"active","participation":"aiSystem",
                "suspended":false,"revision":"r1","joined":"2026-12-04T00:00:00Z"}});
            s.plc_doc = json!({
                "alsoKnownAs":["https://ident.link/agent-of/did:plc:principal"],
                "service":[{"id":"#atproto_pds","type":"AtprotoPersonalDataServer","serviceEndpoint":"STUB_PDS"}]
            });
            s.endorsement = Some(json!({"agent":"did:plc:bot"}));
        }
        let url = stub(state.clone()).await;
        // The principal's #atproto_pds is the stub itself (it serves the
        // endorsement via getRecord); fill the endpoint with its URL.
        state.lock().unwrap().plc_doc["service"][0]["serviceEndpoint"] = json!(url);
        let c = PdsClient::login(&url, &url, "bot.example", "pw")
            .await
            .unwrap();
        // The PLC directory is the stub itself serving the doc at /<did>.
        let st = status(&c, "did:plc:principal", &url).await.unwrap();
        assert_eq!(st.membership.status, "active");
        assert_eq!(st.membership.participation, "aiSystem");
        assert!(st.label_present);
        assert!(st.town_profile_present);
        assert!(st.town_description_present);
        assert!(st.agent_half.present, "the agent-of half from the PLC doc");
        assert_eq!(st.agent_half.principal, "did:plc:principal");
        assert!(
            st.principal_half.present,
            "the endorsement half from the principal repo"
        );
        let rendered = st.render();
        assert!(rendered.contains("active"), "{rendered}");
        assert!(rendered.contains("bot label: present"), "{rendered}");
        assert!(rendered.contains("confirmed"), "{rendered}");
    }

    /// A missing endorsement is an absent half, not an error; a mismatched
    /// agent DID does not confirm the pair.
    #[tokio::test]
    async fn the_principal_half_absent_or_mismatched_does_not_confirm() {
        let state = Arc::new(Mutex::new(State::default()));
        let url = stub(state.clone()).await;
        // The principal's PLC doc names the stub as its PDS (it serves the
        // endorsement via getRecord); a clean RecordNotFound there is absent.
        state.lock().unwrap().plc_doc = json!({
            "service":[{"id":"#atproto_pds","type":"AtprotoPersonalDataServer","serviceEndpoint":url}]
        });
        let c = PdsClient::login(&url, &url, "bot.example", "pw")
            .await
            .unwrap();
        // No endorsement record.
        let half = principal_half(&c, "did:plc:principal", &url).await.unwrap();
        assert!(!half.present);
        assert!(
            !half.unreadable,
            "a clean RecordNotFound is absent, not unknown"
        );
        // An endorsement naming a DIFFERENT agent.
        state.lock().unwrap().endorsement = Some(json!({"agent":"did:plc:other"}));
        let half = principal_half(&c, "did:plc:principal", &url).await.unwrap();
        assert!(!half.present, "a mismatched agent does not confirm");
        // No principal configured at all.
        let none = principal_half(&c, "", &url).await.unwrap();
        assert!(!none.present);
    }

    #[test]
    fn the_bot_label_merge_is_idempotent_and_keeps_shape() {
        let once = merge_bot_label(json!({"displayName":"B"}));
        assert!(has_bot_label(&once));
        let twice = merge_bot_label(once.clone());
        let vals = twice["labels"]["values"].as_array().unwrap();
        assert_eq!(vals.len(), 1, "no duplicate bot label");
        assert_eq!(twice["displayName"], "B");
    }

    // ── T9 fix: the principal half reads from the principal's OWN PDS ──
    //
    // No AppView serves link.ident.endorsement (both public.api.bsky.app
    // and api.delve.town answer RecordNotFound), so the old AppView read
    // reported a present endorsement as absent. The fix resolves the
    // principal DID's PLC document, takes #atproto_pds, and reads the
    // record there (unauthenticated). A lookup failure is UNKNOWN, not
    // absent.

    /// A PLC directory stub serving `doc` at /<did>.
    async fn plc_stub(doc: Value) -> String {
        let app = Router::new().route(
            "/:did",
            get(move || {
                let d = doc.clone();
                async move { Json(d) }
            }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        url
    }

    /// A principal-PDS stub: getRecord for the endorsement answers per
    /// `mode` ("present", "notfound", "other", "fail"). An AppView-style
    /// getRecord (no repo match) always answers RecordNotFound, as the
    /// real AppViews do — so a read pointed at the AppView cannot confirm.
    async fn principal_pds_stub(mode: &'static str, bot_did: &'static str) -> String {
        let app = Router::new()
            .route(
                "/xrpc/com.atproto.server.createSession",
                post(|| async {
                    Json(json!({"accessJwt":"a","refreshJwt":"r",
                        "did":"did:plc:bot","handle":"bot.example"}))
                }),
            )
            .route(
            "/xrpc/com.atproto.repo.getRecord",
            get(move |q: Query<HashMap<String, String>>| async move {
                let repo = q.get("repo").cloned().unwrap_or_default();
                let collection = q.get("collection").cloned().unwrap_or_default();
                let rkey = q.get("rkey").cloned().unwrap_or_default();
                // The endorsement read: repo=principal, rkey=bot DID.
                if collection == ENDORSEMENT_COLLECTION && rkey == bot_did {
                    return match mode {
                        "present" => (
                            axum::http::StatusCode::OK,
                            Json(json!({"uri":format!("at://{repo}/{collection}/{rkey}"),
                                "cid":"cE","value":{"$type":ENDORSEMENT_COLLECTION,"agent":bot_did}})),
                        ),
                        "other" => (
                            axum::http::StatusCode::OK,
                            Json(json!({"uri":format!("at://{repo}/{collection}/{rkey}"),
                                "cid":"cE","value":{"$type":ENDORSEMENT_COLLECTION,"agent":"did:plc:someoneelse"}})),
                        ),
                        "fail" => (
                            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({"error":"Internal","message":"pds down"})),
                        ),
                        _ => (
                            axum::http::StatusCode::BAD_REQUEST,
                            Json(json!({"error":"RecordNotFound","message":"gone"})),
                        ),
                    };
                }
                // Anything else (an AppView-style read): RecordNotFound.
                (
                    axum::http::StatusCode::BAD_REQUEST,
                    Json(json!({"error":"RecordNotFound","message":"no appview serves this"})),
                )
            }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        url
    }

    /// The PLC doc whose #atproto_pds serviceEndpoint is `pds`.
    fn plc_doc_pds(pds: &str) -> Value {
        json!({"service":[{"id":"#atproto_pds","type":"AtprotoPersonalDataServer","serviceEndpoint":pds}]})
    }

    /// (1) The endorsement exists on the principal's OWN PDS; the AppView
    /// answers RecordNotFound. The principal half must read PRESENT.
    #[tokio::test]
    async fn the_principal_half_reads_from_the_principals_own_pds() {
        let pds = principal_pds_stub("present", "did:plc:bot").await;
        let plc = plc_stub(plc_doc_pds(&pds)).await;
        // The bot's client (its own PDS is irrelevant to this read).
        let bot_pds = principal_pds_stub("notfound", "did:plc:bot").await;
        let c = PdsClient::login(&bot_pds, &bot_pds, "bot.example", "pw")
            .await
            .unwrap();
        let half = principal_half(&c, "did:plc:principal", &plc).await.unwrap();
        assert!(
            half.present,
            "the endorsement on the principal's PDS confirms"
        );
        assert!(!half.unreadable, "a clean read is not unknown");
        assert_eq!(half.principal, "did:plc:principal");
    }

    /// (2) A clean RecordNotFound on the principal's PDS = absent.
    #[tokio::test]
    async fn a_clean_record_not_found_is_absent() {
        let pds = principal_pds_stub("notfound", "did:plc:bot").await;
        let plc = plc_stub(plc_doc_pds(&pds)).await;
        let bot_pds = principal_pds_stub("notfound", "did:plc:bot").await;
        let c = PdsClient::login(&bot_pds, &bot_pds, "bot.example", "pw")
            .await
            .unwrap();
        let half = principal_half(&c, "did:plc:principal", &plc).await.unwrap();
        assert!(!half.present);
        assert!(
            !half.unreadable,
            "a clean RecordNotFound is absent, not unknown"
        );
    }

    /// (2b) A record naming another agent = absent (not unknown).
    #[tokio::test]
    async fn a_record_naming_another_agent_is_absent() {
        let pds = principal_pds_stub("other", "did:plc:bot").await;
        let plc = plc_stub(plc_doc_pds(&pds)).await;
        let bot_pds = principal_pds_stub("notfound", "did:plc:bot").await;
        let c = PdsClient::login(&bot_pds, &bot_pds, "bot.example", "pw")
            .await
            .unwrap();
        let half = principal_half(&c, "did:plc:principal", &plc).await.unwrap();
        assert!(!half.present);
        assert!(
            !half.unreadable,
            "a mismatched agent is absent, not unknown"
        );
    }

    /// (3) A PDS failure (500) = unknown/unreadable, NOT absent.
    #[tokio::test]
    async fn a_pds_failure_is_unknown_not_absent() {
        let pds = principal_pds_stub("fail", "did:plc:bot").await;
        let plc = plc_stub(plc_doc_pds(&pds)).await;
        let bot_pds = principal_pds_stub("notfound", "did:plc:bot").await;
        let c = PdsClient::login(&bot_pds, &bot_pds, "bot.example", "pw")
            .await
            .unwrap();
        let half = principal_half(&c, "did:plc:principal", &plc).await.unwrap();
        assert!(!half.present);
        assert!(half.unreadable, "a PDS failure is unknown, not absent");
        assert!(!half.reason.is_empty(), "the reason is named");
    }

    /// (3b) A PLC failure (no #atproto_pds / unreachable) = unknown.
    #[tokio::test]
    async fn a_plc_failure_is_unknown_not_absent() {
        // PLC doc with no PDS service endpoint.
        let plc = plc_stub(json!({"alsoKnownAs":[]})).await;
        let bot_pds = principal_pds_stub("present", "did:plc:bot").await;
        let c = PdsClient::login(&bot_pds, &bot_pds, "bot.example", "pw")
            .await
            .unwrap();
        let half = principal_half(&c, "did:plc:principal", &plc).await.unwrap();
        assert!(!half.present);
        assert!(
            half.unreadable,
            "a PLC resolution failure is unknown, not absent"
        );
        assert!(!half.reason.is_empty());
    }

    /// (3c) An unreachable PLC directory = unknown.
    #[tokio::test]
    async fn an_unreachable_plc_is_unknown_not_absent() {
        let bot_pds = principal_pds_stub("present", "did:plc:bot").await;
        let c = PdsClient::login(&bot_pds, &bot_pds, "bot.example", "pw")
            .await
            .unwrap();
        // A port nothing listens on.
        let half = principal_half(&c, "did:plc:principal", "http://127.0.0.1:1")
            .await
            .unwrap();
        assert!(!half.present);
        assert!(half.unreadable, "an unreachable PLC is unknown, not absent");
    }

    /// The render names an unreadable half "unknown (reason)", not absent.
    #[test]
    fn an_unreadable_principal_half_renders_unknown() {
        let st = Status {
            agent_half: PrincipalHalf {
                principal: "did:plc:principal".into(),
                present: true,
                ..Default::default()
            },
            principal_half: PrincipalHalf {
                principal: "did:plc:principal".into(),
                present: false,
                unreadable: true,
                reason: "the principal's PDS answered 500".into(),
            },
            ..Default::default()
        };
        let r = st.render();
        assert!(r.contains("principal half: unknown"), "{r}");
        assert!(!r.contains("principal half: absent"), "{r}");
    }
}
