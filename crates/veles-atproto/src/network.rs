//! The network profile (PLAN-delve-town.md §4.1, T1): one plugin, two
//! networks. Bluesky (`app.bsky.*`) and Delvetown (`town.delve.*`) share
//! the account, the session and the PDS; what differs is the namespace,
//! the AppView a call is proxied to, the public AppView reads go to, and
//! a few features (post length, link cards, group notifications).
//!
//! The golden test below pins every Bluesky wire string the plugin used
//! BEFORE this module existed. It was written first, green on the old
//! constants, and must stay green through every refactor: a Bluesky
//! string that moves is a regression, not a rename.

/// One atproto network the plugin serves. Bluesky and Delvetown share the
/// account, the session and the PDS; the network says which namespace the
/// app's records live in, which AppView a call is proxied to, and the few
/// features that differ (PLAN-delve-town.md §4.1).
///
/// Follows, blocks and the self-label profile are SHARED across networks
/// and always `app.bsky.*` — the retired `town.delve.graph.*` is never
/// written. Only the app's own content (post, like, repost, profile,
/// facets, embeds) moves into the network's namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Network {
    /// The config/platform key (`bluesky`, `delve`).
    pub key: &'static str,
    /// The record namespace prefix (`app.bsky`, `town.delve`).
    pub ns: &'static str,
    /// The `atproto-proxy` target for this network's AppView methods.
    pub proxy: &'static str,
    /// The public (unauthenticated) AppView base URL reads go to.
    pub public_appview: &'static str,
    /// A post's grapheme ceiling (no split under it).
    pub max_graphemes: usize,
    /// Whether the network has a link-card lookup service.
    pub link_cards: bool,
    /// Whether `listNotifications` takes `includeSpaces` (group traffic).
    pub include_spaces: bool,
}

impl Network {
    /// Bluesky — the network the plugin has always served. Every string
    /// here is byte-identical to the pre-refactor constants (golden test).
    pub const BLUESKY: Network = Network {
        key: "bluesky",
        ns: "app.bsky",
        proxy: "did:web:api.bsky.app#bsky_appview",
        public_appview: "https://public.api.bsky.app",
        max_graphemes: 300,
        link_cards: true,
        include_spaces: false,
    };

    /// Delvetown — `town.delve.*` content, the Town AppView, 100,000
    /// graphemes, no link cards, group notifications via `includeSpaces`.
    pub const DELVE: Network = Network {
        key: "delve",
        ns: "town.delve",
        proxy: "did:web:api.delve.town#bsky_appview",
        public_appview: "https://api.delve.town",
        max_graphemes: 100_000,
        link_cards: false,
        include_spaces: true,
    };

    /// The network a config key names, if it is one this plugin serves.
    pub fn from_key(key: &str) -> Option<Network> {
        match key {
            "bluesky" => Some(Self::BLUESKY),
            "delve" => Some(Self::DELVE),
            _ => None,
        }
    }

    /// The network an at-uri's collection belongs to, if it is a post
    /// collection this plugin serves. The outbound reply target carries
    /// the network in its collection (`app.bsky.feed.post` vs
    /// `town.delve.feed.post`), so `deliver` routes a reply to the right
    /// PDS without a platform field on the bus message.
    pub fn from_post_uri(uri: &str) -> Option<Network> {
        // at://<did>/<collection>/<rkey> — split on '/' gives
        // ["at:", "", "<did>", "<collection>", "<rkey>"], so the
        // collection is index 3. Strip any `#cid` fragment first.
        let clean = uri.split('#').next().unwrap_or(uri);
        let collection = clean.split('/').nth(3)?;
        [Self::BLUESKY, Self::DELVE]
            .into_iter()
            .find(|n| collection == n.post())
    }

    // ── the app's own content, in this network's namespace ──
    /// The bus/gateway platform this network's inbound turns carry. The
    /// Bluesky lane keeps the plugin's long-standing `atproto` platform
    /// (the gateway's atproto instance id and the public-feed rules key on
    /// it); the Town lane is `delve`. Distinct from `key`, which is the
    /// config-table name (`bluesky` / `delve`).
    pub fn platform(&self) -> &'static str {
        match self.key {
            "delve" => "delve",
            _ => "atproto",
        }
    }
    pub fn post(&self) -> String {
        format!("{}.feed.post", self.ns)
    }
    pub fn like(&self) -> String {
        format!("{}.feed.like", self.ns)
    }
    pub fn repost(&self) -> String {
        format!("{}.feed.repost", self.ns)
    }
    pub fn profile(&self) -> String {
        format!("{}.actor.profile", self.ns)
    }
    pub fn facet(&self) -> String {
        format!("{}.richtext.facet", self.ns)
    }
    pub fn mention_feature(&self) -> String {
        format!("{}.richtext.facet#mention", self.ns)
    }
    pub fn link_feature(&self) -> String {
        format!("{}.richtext.facet#link", self.ns)
    }
    pub fn tag_feature(&self) -> String {
        format!("{}.richtext.facet#tag", self.ns)
    }
    pub fn images_embed(&self) -> String {
        format!("{}.embed.images", self.ns)
    }
    pub fn record_embed(&self) -> String {
        format!("{}.embed.record", self.ns)
    }
    pub fn record_with_media_embed(&self) -> String {
        format!("{}.embed.recordWithMedia", self.ns)
    }
    pub fn external_embed(&self) -> String {
        format!("{}.embed.external", self.ns)
    }

    // ── shared across networks: ALWAYS app.bsky.* ──
    /// Follows concern accounts, shared with every app. Never
    /// `town.delve.graph.follow` (retired; the host refuses it).
    pub fn follow(&self) -> &'static str {
        "app.bsky.graph.follow"
    }
    pub fn block(&self) -> &'static str {
        "app.bsky.graph.block"
    }
    /// The self-label (`bot`) lives in the shared Bluesky profile record.
    pub fn self_label_profile(&self) -> &'static str {
        "app.bsky.actor.profile"
    }

    /// The `atproto-proxy` target for an XRPC method on THIS network,
    /// when the PDS must forward it: a method in this network's namespace
    /// is the AppView's. A `com.atproto.*` method is the PDS's own (no
    /// proxy); another network's method is not this network's to proxy.
    pub fn proxy_for(&self, method: &str) -> Option<&'static str> {
        let prefix = format!("{}.", self.ns);
        method.starts_with(&prefix).then_some(self.proxy)
    }

    /// The collections whose commits the Jetstream hint lane accepts for
    /// this network: its posts (which carry mentions/replies), likes and
    /// reposts, plus the SHARED follow collection (`app.bsky.graph.follow`
    /// on every network — follows are account-level, not app-level). What
    /// the lane ASKS for is [`Network::lane_collections`].
    pub fn jetstream_collections(&self) -> Vec<String> {
        vec![
            self.post(),
            self.like(),
            self.repost(),
            self.follow().to_string(),
        ]
    }

    /// The collections the hint lane subscribes to: the posts of each
    /// network, since both of its readers (the mention gate and the alt
    /// text) look at posts only. Likes, reposts and follows are most of the
    /// stream, above all when one account's whole repository comes at once
    /// (75,000 events in two seconds, one in twenty a post); asking for them
    /// made the lane fall behind, and events were lost (pitfall 405).
    ///
    /// The lane takes 15 seconds without a commit for a dead socket. The
    /// Town alone does not post that often, so a set without Bluesky's
    /// posts asks for the follows too, as its sign of life.
    pub fn lane_collections(networks: &[Network]) -> Vec<String> {
        let mut cols: Vec<String> = Vec::new();
        for n in networks {
            if !cols.contains(&n.post()) {
                cols.push(n.post());
            }
        }
        if !networks.iter().any(|n| n.key == Network::BLUESKY.key) {
            cols.extend(networks.first().map(|n| n.follow().to_string()));
        }
        cols
    }

    /// Is `collection` this network's post collection?
    pub fn is_post_collection(&self, collection: &str) -> bool {
        collection == self.post()
    }

    // ── AppView read methods, in this network's namespace ──
    pub fn list_notifications_method(&self) -> String {
        format!("{}.notification.listNotifications", self.ns)
    }
    pub fn update_seen_method(&self) -> String {
        format!("{}.notification.updateSeen", self.ns)
    }
    pub fn get_post_thread_method(&self) -> String {
        format!("{}.feed.getPostThread", self.ns)
    }
    pub fn get_posts_method(&self) -> String {
        format!("{}.feed.getPosts", self.ns)
    }
    pub fn get_profile_method(&self) -> String {
        format!("{}.actor.getProfile", self.ns)
    }
    pub fn get_relationships_method(&self) -> String {
        format!("{}.graph.getRelationships", self.ns)
    }
    pub fn get_follows_method(&self) -> String {
        format!("{}.graph.getFollows", self.ns)
    }
    pub fn get_followers_method(&self) -> String {
        format!("{}.graph.getFollowers", self.ns)
    }

    /// Is `collection` one of the app-notification collections of ANY
    /// network given (the Jetstream lane's broad filter: posts, likes,
    /// reposts, shared follows)? The lane is network-agnostic; consumers
    /// gate per network downstream.
    pub fn is_notif_collection(networks: &[Network], collection: &str) -> bool {
        networks
            .iter()
            .any(|n| n.jetstream_collections().iter().any(|c| c == collection))
    }

    /// The network whose POST collection this is, among the configured
    /// networks. The receiver gates per-network and the inbound carries
    /// that network's platform (`atproto` / `delve`). A like/repost/follow
    /// is not a post and resolves to None — it never becomes a turn.
    pub fn network_of(networks: &[Network], collection: &str) -> Option<Network> {
        networks
            .iter()
            .copied()
            .find(|n| n.is_post_collection(collection))
    }
}

/// The golden table: every NSID, proxy and URL the Bluesky side uses,
/// byte-identical to the pre-refactor constants (survey 2026-12-04).
/// Kept as literals ON PURPOSE — the test must not read its expectations
/// from the code it checks.
#[cfg(test)]
mod golden {
    /// Record collections and `$type`s.
    const COLLECTIONS: &[&str] = &[
        "app.bsky.feed.post",
        "app.bsky.feed.like",
        "app.bsky.feed.repost",
        "app.bsky.graph.follow",
        "app.bsky.actor.profile",
    ];
    /// Rich-text facet features.
    const FACET_FEATURES: &[&str] = &[
        "app.bsky.richtext.facet#mention",
        "app.bsky.richtext.facet#link",
        "app.bsky.richtext.facet#tag",
    ];
    /// Embed `$type`s.
    const EMBEDS: &[&str] = &[
        "app.bsky.embed.images",
        "app.bsky.embed.record",
        "app.bsky.embed.recordWithMedia",
        "app.bsky.embed.external",
        "app.bsky.embed.gallery",
    ];
    /// AppView reads the plugin calls.
    const READS: &[&str] = &[
        "app.bsky.feed.getPostThread",
        "app.bsky.feed.getPosts",
        "app.bsky.actor.getProfile",
        "app.bsky.graph.getRelationships",
        "app.bsky.graph.getFollows",
        "app.bsky.graph.getFollowers",
        "app.bsky.notification.listNotifications",
        "app.bsky.notification.updateSeen",
    ];
    /// The proxy header and the public endpoints.
    const PROXY: &str = "did:web:api.bsky.app#bsky_appview";
    const PUBLIC_APPVIEW: &str = "https://public.api.bsky.app";
    const JETSTREAM: &str =
        "wss://jetstream.us-east.bsky.network/xrpc/network.bsky.jetstream.subscribeEvents";

    /// The constants the plugin ships today say exactly the table.
    #[test]
    fn the_bluesky_constants_are_byte_identical_to_the_golden_table() {
        assert_eq!(crate::adapter::APPVIEW, PUBLIC_APPVIEW);
        assert_eq!(crate::config::JETSTREAM_V2, JETSTREAM);
        // The Network value the refactor routes through says the same.
        let b = super::Network::BLUESKY;
        assert_eq!(b.proxy, PROXY);
        assert_eq!(b.public_appview, PUBLIC_APPVIEW);
        assert_eq!(b.post(), "app.bsky.feed.post");
        assert_eq!(b.like(), "app.bsky.feed.like");
        assert_eq!(b.repost(), "app.bsky.feed.repost");
        assert_eq!(b.profile(), "app.bsky.actor.profile");
        assert_eq!(b.follow(), "app.bsky.graph.follow");
        assert_eq!(b.mention_feature(), "app.bsky.richtext.facet#mention");
        assert_eq!(b.link_feature(), "app.bsky.richtext.facet#link");
        assert_eq!(b.tag_feature(), "app.bsky.richtext.facet#tag");
        assert_eq!(b.images_embed(), "app.bsky.embed.images");
        assert_eq!(b.record_embed(), "app.bsky.embed.record");
        assert_eq!(
            b.record_with_media_embed(),
            "app.bsky.embed.recordWithMedia"
        );
        assert_eq!(b.external_embed(), "app.bsky.embed.external");
        assert_eq!(b.max_graphemes, 300);
        // The AppView read methods the plugin calls.
        assert_eq!(b.get_post_thread_method(), "app.bsky.feed.getPostThread");
        assert_eq!(b.get_posts_method(), "app.bsky.feed.getPosts");
        assert_eq!(b.get_profile_method(), "app.bsky.actor.getProfile");
        assert_eq!(
            b.get_relationships_method(),
            "app.bsky.graph.getRelationships"
        );
        assert_eq!(b.get_follows_method(), "app.bsky.graph.getFollows");
        assert_eq!(b.get_followers_method(), "app.bsky.graph.getFollowers");
        assert_eq!(
            b.list_notifications_method(),
            "app.bsky.notification.listNotifications"
        );
        assert_eq!(b.update_seen_method(), "app.bsky.notification.updateSeen");
        // The Jetstream hint lane's collection set.
        assert_eq!(
            b.jetstream_collections(),
            vec![
                "app.bsky.feed.post",
                "app.bsky.feed.like",
                "app.bsky.feed.repost",
                "app.bsky.graph.follow",
            ]
        );
        // The CDN URL a post's image is read at.
        assert_eq!(
            crate::rich::cdn_image_url("did:plc:x", "bafyc"),
            "https://cdn.bsky.app/img/feed_fullsize/plain/did:plc:x/bafyc@jpeg"
        );
    }

    /// The strings the plugin PRODUCES (facets, posts, embeds) are the
    /// table's, not merely the constants'.
    #[test]
    fn produced_bluesky_records_carry_the_golden_strings() {
        let b = super::Network::BLUESKY;
        let mentions = vec![crate::post::Mention {
            handle: "a.example".into(),
            did: "did:plc:a".into(),
        }];
        let facets = crate::post::build_facets(
            b,
            "hi @a.example see https://x.example #tag",
            &mentions,
            &["https://x.example".into()],
        );
        let arr = facets.as_array().unwrap();
        let types: Vec<&str> = arr
            .iter()
            .map(|f| f["features"][0]["$type"].as_str().unwrap())
            .collect();
        assert!(
            types.contains(&"app.bsky.richtext.facet#mention"),
            "{types:?}"
        );
        assert!(types.contains(&"app.bsky.richtext.facet#link"), "{types:?}");
        let rec = crate::post::assemble_post(b, "hi", &[], facets, None, None);
        assert_eq!(rec["$type"], "app.bsky.feed.post");
        let embed = crate::post::build_image_embed(b, vec![]);
        assert_eq!(embed["$type"], "app.bsky.embed.images");
        // The gate reads the mention feature by its exact $type.
        let gated = serde_json::json!({
            "text": "hi",
            "facets": [{"features":[
                {"$type":"app.bsky.richtext.facet#mention","did":"did:plc:bot"}]}]
        });
        assert_eq!(
            crate::event::gate_bot_post(b, "did:plc:bot", "did:plc:a", &gated),
            crate::event::Gate::Addressed
        );
        // The collections the table names are all real NSIDs (sanity).
        for c in COLLECTIONS.iter().chain(READS.iter()) {
            assert!(c.starts_with("app.bsky."), "{c}");
        }
        for f in FACET_FEATURES {
            assert!(f.starts_with("app.bsky.richtext.facet#"), "{f}");
        }
        for e in EMBEDS {
            assert!(e.starts_with("app.bsky.embed."), "{e}");
        }
    }

    /// The Town twin (maintainer review point 3): the SAME builders and
    /// gate, called with `Network::DELVE`, produce and accept `town.delve.*`
    /// types. The golden test pins the real builders on both networks.
    #[test]
    fn produced_town_records_carry_the_town_strings() {
        let d = super::Network::DELVE;
        let mentions = vec![crate::post::Mention {
            handle: "a.delve.town".into(),
            did: "did:plc:a".into(),
        }];
        let facets = crate::post::build_facets(
            d,
            "hi @a.delve.town see https://x.example",
            &mentions,
            &["https://x.example".into()],
        );
        let arr = facets.as_array().unwrap();
        let types: Vec<&str> = arr
            .iter()
            .map(|f| f["features"][0]["$type"].as_str().unwrap())
            .collect();
        assert!(
            types.contains(&"town.delve.richtext.facet#mention"),
            "{types:?}"
        );
        assert!(
            types.contains(&"town.delve.richtext.facet#link"),
            "{types:?}"
        );
        let rec = crate::post::assemble_post(d, "hi", &[], facets, None, None);
        assert_eq!(rec["$type"], "town.delve.feed.post");
        let embed = crate::post::build_image_embed(d, vec![]);
        assert_eq!(embed["$type"], "town.delve.embed.images");
        // The gate accepts a Town mention facet…
        let gated = serde_json::json!({
            "text": "hi",
            "facets": [{"features":[
                {"$type":"town.delve.richtext.facet#mention","did":"did:plc:bot"}]}]
        });
        assert_eq!(
            crate::event::gate_bot_post(d, "did:plc:bot", "did:plc:a", &gated),
            crate::event::Gate::Addressed
        );
        // …and a Bluesky mention facet is NOT a Town mention (the gate is
        // per-network, so a cross-namespace facet does not address).
        let bsky_facet = serde_json::json!({
            "text": "hi",
            "facets": [{"features":[
                {"$type":"app.bsky.richtext.facet#mention","did":"did:plc:bot"}]}]
        });
        assert_eq!(
            crate::event::gate_bot_post(d, "did:plc:bot", "did:plc:a", &bsky_facet),
            crate::event::Gate::Ignored
        );
    }

    /// T3 outbound routing: the reply target's collection names the
    /// network, so `deliver` posts a Town reply on the Town PDS and a
    /// Bluesky reply on Bluesky's — no platform field on the bus message.
    #[test]
    fn the_reply_target_collection_routes_the_network() {
        use super::Network;
        assert_eq!(
            Network::from_post_uri("at://did:plc:a/town.delve.feed.post/rk1"),
            Some(Network::DELVE)
        );
        assert_eq!(
            Network::from_post_uri("at://did:plc:a/app.bsky.feed.post/rk1#bafycid"),
            Some(Network::BLUESKY)
        );
        // A non-post collection (or junk) routes to nothing — the caller
        // falls back to Bluesky rather than guessing a Town write.
        assert_eq!(
            Network::from_post_uri("at://did:plc:a/app.bsky.feed.like/rk1"),
            None
        );
        assert_eq!(Network::from_post_uri("not-an-at-uri"), None);
        // The platform mapping: Bluesky keeps `atproto`, the Town `delve`.
        assert_eq!(Network::BLUESKY.platform(), "atproto");
        assert_eq!(Network::DELVE.platform(), "delve");
    }
}

/// The literal sweep (maintainer review of 145ef82b, point 2): every NSID,
/// facet type, embed type and proxy the plugin EMITS or MATCHES goes
/// through `Network`. This test scans each source file's non-test code for
/// a hardcoded `app.bsky.` / `town.delve.` string literal or a proxy DID
/// and fails while any remains outside network.rs. Written RED first (the
/// pre-sweep code is full of them), then made green by routing every site
/// through the Network value.
///
/// `#[cfg(test)]` modules are excluded: a test may spell a literal to pin
/// it. The scan takes each file's text up to its first `#[cfg(test)]`
/// (every test module in this crate is the last item in its file), so
/// production code is what is checked. network.rs is the ONE place the
/// literals live (the Network constants and the golden table).
#[cfg(test)]
mod literal_sweep {
    /// The source files whose production code must carry no wire literal.
    /// `network.rs` is the one place the network's literals live;
    /// `standing.rs` is the T2 wire-definition site for the membership and
    /// ident.link methods (the join/getMembership NSIDs, the endorsement
    /// collection), which are Town-specific standing constants, not the
    /// per-network content the Network value carries.
    const FILES: &[(&str, &str)] = &[
        ("adapter.rs", include_str!("adapter.rs")),
        ("alttext.rs", include_str!("alttext.rs")),
        ("config.rs", include_str!("config.rs")),
        ("delve_services.rs", include_str!("delve_services.rs")),
        ("event.rs", include_str!("event.rs")),
        ("filter.rs", include_str!("filter.rs")),
        ("groups.rs", include_str!("groups.rs")),
        ("identity.rs", include_str!("identity.rs")),
        ("limits.rs", include_str!("limits.rs")),
        ("notify.rs", include_str!("notify.rs")),
        ("oauth.rs", include_str!("oauth.rs")),
        ("pds.rs", include_str!("pds.rs")),
        ("post.rs", include_str!("post.rs")),
        ("rich.rs", include_str!("rich.rs")),
    ];

    /// The production prefix: everything before the test MODULE. An
    /// inline `#[cfg(test)]` on a helper (pds.rs's `offline()`) is NOT the
    /// boundary — the test module is `#[cfg(test)]` followed by `mod …`.
    fn production(src: &str) -> &str {
        let mut from = 0;
        while let Some(rel) = src[from..].find("#[cfg(test)]") {
            let at = from + rel;
            let after = src[at + "#[cfg(test)]".len()..].trim_start();
            if after.starts_with("mod ") {
                return &src[..at];
            }
            from = at + "#[cfg(test)]".len();
        }
        src
    }

    /// The files the sweep does NOT scan: `network.rs` is the one place
    /// the network's literals live; `standing.rs` is the T2 wire-definition
    /// site for the membership and ident.link methods (Town-specific
    /// standing constants, not the per-network content the Network value
    /// carries); `spaces.rs` is the T7 wire-definition site for the SPACE
    /// TYPES (`town.delve.space.feed`, `town.delve.space.agent`) — space
    /// containers, not per-network content; its one content NSID (the note
    /// collection) is routed through `Network::DELVE.ns`; `lib.rs` and
    /// `bin_main.rs` are the module root and the process entry, neither of
    /// which emits a wire string.
    const EXEMPT: &[&str] = &[
        "network.rs",
        "standing.rs",
        "spaces.rs",
        "lib.rs",
        "bin_main.rs",
    ];

    /// GUARD: every `src/*.rs` must be either swept (in FILES) or named in
    /// EXEMPT. A new module that escapes both is a hole in the sweep — the
    /// hand-maintained FILES list cannot be trusted to grow with the tree,
    /// so the directory is read at test time and any unlisted file fails
    /// here, named. (C's oauth.rs / spaces.rs / groups.rs / delve_services.rs
    /// will trip this at integration until they are swept or exempted.)
    #[test]
    fn every_source_file_is_swept_or_exempt() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let swept: Vec<&str> = FILES.iter().map(|(n, _)| *n).collect();
        let mut missing = Vec::new();
        for entry in std::fs::read_dir(&dir).expect("src dir reads") {
            let path = entry.expect("dir entry").path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            if !swept.contains(&name) && !EXEMPT.contains(&name) {
                missing.push(name.to_string());
            }
        }
        assert!(
            missing.is_empty(),
            "src files neither swept (literal_sweep::FILES) nor exempt (EXEMPT): {missing:?} \
             — add each to FILES (route its literals through Network) or to EXEMPT with a reason"
        );
    }

    #[test]
    fn no_hardcoded_network_literal_outside_network_rs() {
        let mut offenders = Vec::new();
        for (name, src) in FILES {
            for (lineno, line) in production(src).lines().enumerate() {
                let l = line.trim();
                // Skip comment lines: a doc may name an NSID to explain it.
                if l.starts_with("//") {
                    continue;
                }
                if line.contains("\"app.bsky.")
                    || line.contains("\"town.delve.")
                    || line.contains("did:web:api.bsky.app")
                    || line.contains("did:web:api.delve.town")
                {
                    offenders.push(format!("{}:{}: {}", name, lineno + 1, l));
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "hardcoded network literals outside network.rs (route them through Network):\n{}",
            offenders.join("\n")
        );
    }
}

/// The Delvetown table (PLAN-delve-town.md §4.1, §5 T1): post / like /
/// repost / profile in `town.delve.*`, follow / block / self-label ALWAYS
/// `app.bsky.*`, proxy `did:web:api.delve.town#bsky_appview`. Written red
/// first (no `Network` yet), then made green by the value below.
#[cfg(test)]
mod delve_table {
    use super::Network;

    #[test]
    fn delve_content_is_in_the_town_namespace() {
        let n = Network::DELVE;
        assert_eq!(n.post(), "town.delve.feed.post");
        assert_eq!(n.like(), "town.delve.feed.like");
        assert_eq!(n.repost(), "town.delve.feed.repost");
        assert_eq!(n.profile(), "town.delve.actor.profile");
        assert_eq!(n.facet(), "town.delve.richtext.facet");
        assert_eq!(n.mention_feature(), "town.delve.richtext.facet#mention");
        assert_eq!(n.link_feature(), "town.delve.richtext.facet#link");
        assert_eq!(n.images_embed(), "town.delve.embed.images");
    }

    /// THE mutant the plan names: a follow written to
    /// `town.delve.graph.follow` must turn this red. Follows and blocks
    /// are shared with Bluesky and stay `app.bsky.graph.*` on every
    /// network; the retired `town.delve.graph.*` must never be written.
    #[test]
    fn follows_blocks_and_the_self_label_stay_shared_app_bsky() {
        for n in [Network::BLUESKY, Network::DELVE] {
            assert_eq!(n.follow(), "app.bsky.graph.follow", "{}", n.key);
            assert_eq!(n.block(), "app.bsky.graph.block", "{}", n.key);
            assert_eq!(
                n.self_label_profile(),
                "app.bsky.actor.profile",
                "{}",
                n.key
            );
        }
    }

    #[test]
    fn the_delve_proxy_and_appview_are_the_towns() {
        let n = Network::DELVE;
        assert_eq!(n.proxy, "did:web:api.delve.town#bsky_appview");
        assert_eq!(n.public_appview, "https://api.delve.town");
        assert_eq!(n.ns, "town.delve");
        // Bluesky is unchanged.
        assert_eq!(Network::BLUESKY.proxy, "did:web:api.bsky.app#bsky_appview");
        assert_eq!(
            Network::BLUESKY.public_appview,
            "https://public.api.bsky.app"
        );
        assert_eq!(Network::BLUESKY.ns, "app.bsky");
    }

    #[test]
    fn the_features_differ_where_the_plan_says() {
        // A Town post holds 100,000 graphemes and there is no link-card
        // service; Bluesky keeps 300 and its cards.
        assert_eq!(Network::DELVE.max_graphemes, 100_000);
        const { assert!(!Network::DELVE.link_cards) };
        const { assert!(Network::DELVE.include_spaces) };
        assert_eq!(Network::BLUESKY.max_graphemes, 300);
        const { assert!(Network::BLUESKY.link_cards) };
        const { assert!(!Network::BLUESKY.include_spaces) };
    }

    /// `proxy_for` takes the network: a Town method proxies to the Town
    /// AppView, a Bluesky method to Bluesky's, a `com.atproto.*` method to
    /// neither (it is the PDS's own).
    #[test]
    fn proxy_for_routes_by_namespace_and_network() {
        assert_eq!(
            Network::DELVE.proxy_for("town.delve.feed.getTimeline"),
            Some("did:web:api.delve.town#bsky_appview")
        );
        assert_eq!(
            Network::BLUESKY.proxy_for("app.bsky.notification.listNotifications"),
            Some("did:web:api.bsky.app#bsky_appview")
        );
        assert_eq!(
            Network::DELVE.proxy_for("com.atproto.repo.createRecord"),
            None
        );
        assert_eq!(
            Network::BLUESKY.proxy_for("com.atproto.repo.putRecord"),
            None
        );
        // A Town method asked of the Bluesky network is not proxied by it.
        assert_eq!(
            Network::BLUESKY.proxy_for("town.delve.feed.getTimeline"),
            None
        );
    }

    /// The lane asks for posts and nothing else, so that a burst of the
    /// whole network's likes cannot make it fall behind; a set without
    /// Bluesky keeps the follows, or the stall watchdog would reconnect
    /// every 15 quiet seconds.
    #[test]
    fn the_lane_asks_for_posts_and_for_a_sign_of_life() {
        assert_eq!(
            Network::lane_collections(&[Network::BLUESKY]),
            ["app.bsky.feed.post"]
        );
        assert_eq!(
            Network::lane_collections(&[Network::BLUESKY, Network::DELVE]),
            ["app.bsky.feed.post", "town.delve.feed.post"]
        );
        assert_eq!(
            Network::lane_collections(&[Network::DELVE]),
            ["town.delve.feed.post", "app.bsky.graph.follow"]
        );
        // Whatever it asks for, it accepts.
        for nets in [&[Network::BLUESKY][..], &[Network::DELVE][..]] {
            for c in Network::lane_collections(nets) {
                assert!(Network::is_notif_collection(nets, &c), "{c}");
            }
        }
    }

    /// `network_of` identifies the network an event's post collection
    /// belongs to, so the receiver gates per-network and the inbound
    /// carries the right platform. A shared collection (follow) is not a
    /// post and resolves to None.
    #[test]
    fn network_of_identifies_the_post_collection() {
        let nets = [Network::BLUESKY, Network::DELVE];
        assert_eq!(
            Network::network_of(&nets, "app.bsky.feed.post"),
            Some(Network::BLUESKY)
        );
        assert_eq!(
            Network::network_of(&nets, "town.delve.feed.post"),
            Some(Network::DELVE)
        );
        // A like/repost/follow is not a post: no network turns it into a turn.
        assert_eq!(Network::network_of(&nets, "app.bsky.feed.like"), None);
        assert_eq!(Network::network_of(&nets, "app.bsky.graph.follow"), None);
        assert_eq!(Network::network_of(&nets, "town.delve.feed.like"), None);
        // Only the configured networks: a delve-only set does not know Bluesky.
        let delve_only = [Network::DELVE];
        assert_eq!(Network::network_of(&delve_only, "app.bsky.feed.post"), None);
        assert_eq!(
            Network::network_of(&delve_only, "town.delve.feed.post"),
            Some(Network::DELVE)
        );
    }
}
