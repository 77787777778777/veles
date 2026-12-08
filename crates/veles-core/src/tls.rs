//! veles's outbound TLS (PLAN-pq.md D5, P3): which rustls provider this
//! process connects with, installed as the process default before the
//! first client is built; the web-reading clients' own provider; and the
//! words a refusal is explained with.
//!
//! The policy itself (`minimal`: X25519MLKEM768 and X25519 key exchange,
//! RSA server certificates; `all`: the aws-lc-rs defaults with the hybrid
//! first) is `veles_types::tls`, because a process plugin, which cannot
//! link this crate, installs the same one. This module adds what only the
//! gateway side has: `[tls]` in the config, the install every binary and
//! library path goes through, the web scope, and the user-facing hint.
//!
//! Two scopes:
//! - **connections** (`[tls] curves`, default `minimal`): the process
//!   default. Everything that is not web reading: model providers, MCP
//!   servers, pool peers, Telegram, IRC, atproto, the installer, plugin
//!   downloads, anything that carries a credential.
//! - **web reading** (`[tls] web_curves`, default `all`): only the clients
//!   that fetch pages or files at URLs the model, a message or a search
//!   names, built with [`web_client_builder`]: `urlguard`'s guarded GET
//!   (web_extract, vision_analyze's URL, `MEDIA:` URL markers) and the
//!   search scrapers in `webtools`. A site with no RSA certificate is
//!   common there, and a veles that could not read one would push people
//!   to loosen the connections that matter.
//!
//! Who installs the process default:
//! - every binary entry point, once config is readable: `veles` (and so
//!   the gateway, the signer, `veles install`, Android's libveles.so)
//!   calls [`install_from_config`] in `main`; the atproto process plugin
//!   installs `veles_types::tls` from `VELES_TLS_CURVES`, which the
//!   gateway sets for every plugin it starts (`pluginhost`);
//! - the library paths that connect without going through `main` (the
//!   IRC client, the signer's IRC leg, a native plugin's sockets in
//!   `soservices`) call [`ensure_installed`], which installs from the
//!   config when nothing is installed yet and otherwise keeps what is.
//!
//! reqwest (rustls-tls), tokio-tungstenite, teloxide and the `irc` crate
//! all take the process default, so after the install nothing builds a
//! ring client. reqwest falls back to ring when NO default is installed,
//! which is why the install must come before the first client.
//!
//! The process default can be installed once, and the web mode is read
//! once; a changed `[tls]` takes effect at the next start (`configedit`
//! says so).

use std::error::Error as StdError;
use std::sync::{Arc, OnceLock};

use rustls::crypto::CryptoProvider;

pub use veles_types::tls::{
    installed_mode, mode_of, provider, refusal_in_text, refusal_of, Curves, Refusal, CURVES_ENV,
};

/// Which of the two `[tls]` settings a client is under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// `[tls] curves`: the process default.
    Connections,
    /// `[tls] web_curves`: the web-reading clients.
    Web,
}

/// The connections mode `env` and `cfg` ask for: the environment
/// override first (`VELES_TLS_CURVES`), then `[tls] curves`, then
/// `minimal`.
pub fn mode_from(env: Option<Curves>, cfg: Option<&crate::config::VelesConfig>) -> Curves {
    env.or_else(|| cfg.map(|c| c.tls.curves))
        .unwrap_or_default()
}

/// The connections mode this process's environment and config ask for.
/// A config that does not load (an unknown `curves` word among other
/// things) asks for nothing, so `minimal`; an unknown word in the
/// variable is logged and means `minimal` too. Failing closed.
pub fn configured_mode() -> Curves {
    match Curves::from_env() {
        Ok(Some(c)) => c,
        Ok(None) => mode_from(None, crate::config::load().ok().as_ref()),
        Err(e) => {
            tracing::warn!("tls: {e}; connecting with `minimal`");
            Curves::Minimal
        }
    }
}

/// Install `mode` as the process default. Returns the mode in force: a
/// different one installed earlier stays (rustls has no uninstall), and
/// the log says which.
pub fn install(mode: Curves) -> Curves {
    match veles_types::tls::install(mode) {
        Ok(()) => mode,
        Err(in_force) => {
            tracing::warn!(
                "tls: asked for curves `{}` but `{}` was installed first; it stays until veles restarts",
                mode.as_str(),
                in_force.as_str()
            );
            in_force
        }
    }
}

/// The binaries' install: the environment override or `[tls] curves`,
/// once, before the first client.
pub fn install_from_config() -> Curves {
    install(configured_mode())
}

/// For a library path that may run before (or without) `main`'s install:
/// whatever is installed stays; with nothing installed, the configured
/// mode is installed now.
pub fn ensure_installed() -> Curves {
    match installed_mode() {
        Some(m) => m,
        None => install_from_config(),
    }
}

/// The mode connections are made with: the installed one, or the
/// configured one before anything is installed.
pub fn active_mode() -> Curves {
    installed_mode().unwrap_or_else(configured_mode)
}

/// The provider for a client config built by hand
/// (`ClientConfig::builder_with_provider`): the process default, after
/// [`ensure_installed`].
pub fn client_provider() -> Arc<CryptoProvider> {
    let mode = ensure_installed();
    CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| Arc::new(provider(mode)))
}

/// `[tls] web_curves`, read once (a broken config reads as the default).
pub fn web_mode() -> Curves {
    static MODE: OnceLock<Curves> = OnceLock::new();
    *MODE.get_or_init(|| {
        crate::config::load()
            .map(|c| c.tls.web_curves)
            .unwrap_or_else(|_| crate::config::TlsSection::default().web_curves)
    })
}

/// The mode a scope's clients are under.
pub fn mode_for(scope: Scope) -> Curves {
    match scope {
        Scope::Connections => active_mode(),
        Scope::Web => web_mode(),
    }
}

/// A rustls client config for web reading under `mode`, trusting `roots`.
/// Built from `mode`'s own provider, never the process default: the two
/// scopes must not leak into each other.
pub fn web_tls_config(mode: Curves, roots: rustls::RootCertStore) -> rustls::ClientConfig {
    let mut cfg = rustls::ClientConfig::builder_with_provider(Arc::new(provider(mode)))
        .with_safe_default_protocol_versions()
        .unwrap_or_else(|e| panic!("aws-lc-rs has every default TLS version: {e}"))
        .with_root_certificates(roots)
        .with_no_client_auth();
    // By hand, because reqwest sets ALPN only on a config it builds itself;
    // one handed over with `use_preconfigured_tls` is used as it is, and
    // without this the hello would carry no ALPN at all (an unusual
    // fingerprint for a client that scrapes with a browser's agent). This
    // is what reqwest 0.12 offers for the features this workspace turns on
    // (no `http2`: "http/1.1" alone; with `http2` it would be "h2" first).
    // The test `the_web_client_offers_what_reqwest_offers` holds the two
    // equal, so a feature change shows up there.
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    cfg
}

/// The trust roots a reqwest client has by itself with this workspace's
/// features (`rustls-tls-webpki-roots` and `rustls-tls-native-roots`):
/// webpki's, then the system's (`SSL_CERT_FILE` and friends), skipping a
/// system certificate rustls cannot parse, as reqwest does.
pub fn default_roots() -> rustls::RootCertStore {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    roots
}

/// A reqwest builder for a web-reading client under `mode` and `roots`;
/// the caller adds its own timeout, proxy, redirect policy and agent.
pub fn web_client_builder_with(
    mode: Curves,
    roots: rustls::RootCertStore,
) -> reqwest::ClientBuilder {
    reqwest::Client::builder().use_preconfigured_tls(web_tls_config(mode, roots))
}

/// The builder every web-reading client starts from: `[tls] web_curves`
/// and the usual web trust roots. Only for fetching what the model, a
/// message or a search names — never for a client that carries a
/// credential (those stay on the process default).
pub fn web_client_builder() -> reqwest::ClientBuilder {
    web_client_builder_with(web_mode(), default_roots())
}

/// The sentence a refusal gets, naming the setting of its scope.
/// `Shown`: the error names the cause. `Likely`: the server's alert is
/// the one a server with neither sends, so the hint says "if".
pub fn refusal_hint(r: Refusal, scope: Scope) -> String {
    match (scope, r) {
        (Scope::Connections, Refusal::Shown) => crate::i18n::lookup(
            "veles takes only X25519 key exchange and RSA server certificates by default, and this server offers neither; `[tls] curves = \"all\"` in the config (or VELES_TLS_CURVES=all) allows the NIST curves, from the next start",
            &[],
        ),
        (Scope::Connections, Refusal::Likely) => crate::i18n::lookup(
            "veles takes only X25519 key exchange and RSA server certificates by default, and a server that offers neither ends the handshake this way; if that is the cause, `[tls] curves = \"all\"` in the config (or VELES_TLS_CURVES=all) allows the NIST curves, from the next start",
            &[],
        ),
        (Scope::Web, Refusal::Shown) => crate::i18n::lookup(
            "veles reads web pages with only X25519 key exchange and RSA server certificates (`[tls] web_curves = \"minimal\"`), and this site offers neither; `[tls] web_curves = \"all\"` in the config allows the NIST curves for web pages, from the next start",
            &[],
        ),
        (Scope::Web, Refusal::Likely) => crate::i18n::lookup(
            "veles reads web pages with only X25519 key exchange and RSA server certificates (`[tls] web_curves = \"minimal\"`), and a site that offers neither ends the handshake this way; if that is the cause, `[tls] web_curves = \"all\"` in the config allows the NIST curves for web pages, from the next start",
            &[],
        ),
    }
}

/// The hint for `err` from a client of `scope` under `mode`: only
/// `minimal` refuses anything, and only an error that shows a refusal
/// gets one.
pub fn hint_for(scope: Scope, mode: Curves, err: &(dyn StdError + 'static)) -> Option<String> {
    (mode == Curves::Minimal)
        .then(|| refusal_of(err))
        .flatten()
        .map(|r| refusal_hint(r, scope))
}

/// The hint for an error from the process default already turned into
/// text.
pub fn hint_for_text(text: &str) -> Option<String> {
    (active_mode() == Curves::Minimal)
        .then(|| refusal_in_text(text))
        .flatten()
        .map(|r| refusal_hint(r, Scope::Connections))
}

/// `text` with the hint appended when it shows a refusal.
pub fn with_hint(text: String) -> String {
    match hint_for_text(&text) {
        Some(h) if !text.contains(&h) => format!("{text} — {h}"),
        _ => text,
    }
}

/// An error and its causes on one line (`a: b: c`, as anyhow's `{:#}`).
fn chain(err: &(dyn StdError + 'static)) -> String {
    let mut text = err.to_string();
    let mut cur = err.source();
    while let Some(e) = cur {
        let t = e.to_string();
        if !t.is_empty() && !text.contains(&t) {
            text.push_str(": ");
            text.push_str(&t);
        }
        cur = e.source();
    }
    text
}

/// [`describe`] for a client of `scope`.
pub fn describe_in(scope: Scope, err: &(dyn StdError + 'static)) -> String {
    let text = chain(err);
    match hint_for(scope, mode_for(scope), err) {
        Some(h) => format!("{text} — {h}"),
        None => text,
    }
}

/// An error from the process default and its causes on one line, with
/// the hint when it shows a refusal. For the seams where a connection
/// error becomes what the user reads: reqwest's own `Display` stops at
/// "error sending request for url (…)", and the rustls cause is two
/// sources down.
pub fn describe(err: &(dyn StdError + 'static)) -> String {
    describe_in(Scope::Connections, err)
}

/// [`explain`] for a client of `scope`.
pub fn explain_in(scope: Scope, err: &(dyn StdError + 'static)) -> String {
    if hint_for(scope, mode_for(scope), err).is_some() {
        describe_in(scope, err)
    } else {
        err.to_string()
    }
}

/// `err`'s own text, as the seams wrote it before; when it shows a
/// refusal, [`describe`]'s instead (the causes and the hint).
pub fn explain(err: &(dyn StdError + 'static)) -> String {
    explain_in(Scope::Connections, err)
}

/// An error for `?` into anyhow: unchanged when it shows no refusal (so a
/// caller can still downcast it), else [`describe`]'s text.
pub fn annotate<E>(err: E) -> anyhow::Error
where
    E: StdError + Send + Sync + 'static,
{
    if hint_for(Scope::Connections, active_mode(), &err).is_some() {
        anyhow::anyhow!(describe(&err))
    } else {
        anyhow::Error::new(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_wins_over_the_config_and_minimal_is_the_default() {
        let mut cfg = crate::config::VelesConfig::default();
        assert_eq!(mode_from(None, None), Curves::Minimal);
        assert_eq!(mode_from(None, Some(&cfg)), Curves::Minimal);
        cfg.tls.curves = Curves::All;
        assert_eq!(mode_from(None, Some(&cfg)), Curves::All);
        assert_eq!(
            mode_from(Some(Curves::Minimal), Some(&cfg)),
            Curves::Minimal
        );
        assert_eq!(mode_from(Some(Curves::All), None), Curves::All);
    }

    #[test]
    fn tls_is_read_from_the_config_file_and_a_wrong_word_is_named() {
        let cfg: crate::config::VelesConfig =
            toml::from_str("[tls]\ncurves = \"all\"\nweb_curves = \"minimal\"\n").unwrap();
        assert_eq!(cfg.tls.curves, Curves::All);
        assert_eq!(cfg.tls.web_curves, Curves::Minimal);
        // Defaults: minimal for connections, all for web reading.
        let cfg: crate::config::VelesConfig = toml::from_str("").unwrap();
        assert_eq!(cfg.tls.curves, Curves::Minimal);
        assert_eq!(cfg.tls.web_curves, Curves::All);
        let cfg: crate::config::VelesConfig = toml::from_str("[tls]\n").unwrap();
        assert_eq!(cfg.tls.web_curves, Curves::All);
        let err = toml::from_str::<crate::config::VelesConfig>("[tls]\ncurves = \"strict\"\n")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("minimal") && err.contains("all"),
            "the error names the two words: {err}"
        );
    }

    #[test]
    fn the_hint_names_its_scopes_setting_and_only_minimal_gives_one() {
        let alert = rustls::Error::AlertReceived(rustls::AlertDescription::HandshakeFailure);
        let h = hint_for(Scope::Connections, Curves::Minimal, &alert).expect("a hint");
        assert!(h.contains("[tls] curves = \"all\""), "{h}");
        assert!(h.contains("RSA server certificates"), "{h}");
        let w = hint_for(Scope::Web, Curves::Minimal, &alert).expect("a hint");
        assert!(w.contains("[tls] web_curves = \"all\""), "{w}");
        assert_eq!(hint_for(Scope::Connections, Curves::All, &alert), None);
        let other = std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused");
        assert_eq!(hint_for(Scope::Connections, Curves::Minimal, &other), None);
    }
}
