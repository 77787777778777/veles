//! The TLS policy every veles process connects with (PLAN-pq.md D5, P3).
//!
//! The gateway and its process plugins both make outbound TLS connections
//! (a plugin cannot link veles-core, see this crate's Cargo.toml), so the
//! policy lives here, behind the `tls` feature, and `veles_core::tls` adds
//! what only the gateway has: the config file, the web-reading scope and
//! the user-facing words.
//!
//! **`minimal`, the default.** Key exchange offers `X25519MLKEM768`, then
//! `X25519`, and nothing else: no secp256r1, no secp384r1, no P-256
//! hybrid. Server authentication is RSA only: the handshake signature
//! schemes offered are RSA-PSS and PKCS#1 with SHA-256/384/512, and the
//! certificate chain is verified with the RSA algorithms only.
//!
//! **`all`.** The aws-lc-rs provider's own groups and verification
//! algorithms (the NIST curves, Ed25519), still with `X25519MLKEM768`
//! offered first.
//!
//! Both are built from `rustls::crypto::aws_lc_rs`. Cipher suites and TLS
//! 1.2 are the provider's own.
//!
//! The process default provider can be installed once per process, so a
//! change of mode takes effect at the next start.

use std::error::Error as StdError;
use std::sync::OnceLock;

use rustls::crypto::aws_lc_rs::{self, kx_group};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{AlgorithmIdentifier, SignatureVerificationAlgorithm};
use rustls::{NamedGroup, SignatureScheme};

/// The environment override of `[tls] curves`, for what runs before any
/// config exists (`veles install`, a bootstrap) and for process plugins,
/// which the gateway starts with it set to its own mode. Takes the same
/// two words, `minimal` or `all`.
pub const CURVES_ENV: &str = "VELES_TLS_CURVES";

/// Which curves a TLS client takes: `[tls] curves` and `[tls] web_curves`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Curves {
    /// X25519MLKEM768 and X25519 key exchange, RSA server certificates.
    #[default]
    Minimal,
    /// The aws-lc-rs defaults (P-256, P-384, Ed25519 too), hybrid first.
    All,
}

impl Curves {
    /// The two words, as config and [`CURVES_ENV`] spell them.
    pub fn parse(word: &str) -> Result<Curves, String> {
        match word.trim() {
            "minimal" => Ok(Curves::Minimal),
            "all" => Ok(Curves::All),
            other => Err(format!(
                "unknown TLS curves `{other}`: expected `minimal` or `all`"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Curves::Minimal => "minimal",
            Curves::All => "all",
        }
    }

    /// [`CURVES_ENV`]: `None` when unset or empty, an error naming the
    /// two words when set to anything else.
    pub fn from_env() -> Result<Option<Curves>, String> {
        match std::env::var(CURVES_ENV) {
            Ok(v) if !v.trim().is_empty() => Curves::parse(&v)
                .map(Some)
                .map_err(|e| format!("{CURVES_ENV}: {e}")),
            _ => Ok(None),
        }
    }
}

/// The handshake signature schemes minimal mode offers.
pub fn is_rsa_scheme(s: SignatureScheme) -> bool {
    matches!(
        s,
        SignatureScheme::RSA_PSS_SHA256
            | SignatureScheme::RSA_PSS_SHA384
            | SignatureScheme::RSA_PSS_SHA512
            | SignatureScheme::RSA_PKCS1_SHA256
            | SignatureScheme::RSA_PKCS1_SHA384
            | SignatureScheme::RSA_PKCS1_SHA512
    )
}

/// A NIST curve, alone or in a hybrid.
pub fn is_nist_group(g: NamedGroup) -> bool {
    matches!(
        g,
        NamedGroup::secp256r1
            | NamedGroup::secp384r1
            | NamedGroup::secp521r1
            | NamedGroup::secp256r1MLKEM768
    ) || format!("{g:?}").starts_with("secp")
}

/// The provider for `mode`. Not installed: see [`install`].
pub fn provider(mode: Curves) -> CryptoProvider {
    let base = aws_lc_rs::default_provider();
    match mode {
        Curves::Minimal => CryptoProvider {
            kx_groups: vec![kx_group::X25519MLKEM768, kx_group::X25519],
            signature_verification_algorithms: rsa_only_algorithms(),
            ..base
        },
        Curves::All => {
            let mut kx_groups = vec![kx_group::X25519MLKEM768];
            kx_groups.extend(
                base.kx_groups
                    .iter()
                    .copied()
                    .filter(|g| g.name() != NamedGroup::X25519MLKEM768),
            );
            CryptoProvider { kx_groups, ..base }
        }
    }
}

/// The aws-lc-rs verification algorithms with everything but RSA taken
/// out, built once (the two slices are leaked: one small allocation for
/// the life of the process, which `WebPkiSupportedAlgorithms` needs as
/// `'static`).
///
/// Why RSA only and not "everything except P-256" (measured 2026-12-07,
/// PLAN-pq.md "Endpoint probes", HANDOFF pitfall 393): a client that
/// offers RSA, P-384 and Ed25519 but not P-256 is sent the P-256
/// certificate by api.anthropic.com, openrouter.ai and github.com, which
/// pick their certificate by "does the client do ECDSA", and the
/// handshake fails. Offering the RSA schemes alone, every endpoint veles
/// needs serves an all-RSA chain. So the handshake schemes are the RSA
/// ones, and the chain is verified with the algorithms whose public key is
/// an RSA key (the PKCS#1 ones, their absent-parameters encodings, and
/// RSA-PSS over an rsaEncryption key).
fn rsa_only_algorithms() -> WebPkiSupportedAlgorithms {
    static ALGS: OnceLock<WebPkiSupportedAlgorithms> = OnceLock::new();
    *ALGS.get_or_init(|| {
        let base = aws_lc_rs::default_provider().signature_verification_algorithms;
        let mapping: Vec<(
            SignatureScheme,
            &'static [&'static dyn SignatureVerificationAlgorithm],
        )> = base
            .mapping
            .iter()
            .filter(|(scheme, _)| is_rsa_scheme(*scheme))
            .copied()
            .collect();
        let keys: Vec<AlgorithmIdentifier> = mapping
            .iter()
            .flat_map(|(_, algs)| algs.iter().map(|a| a.public_key_alg_id()))
            .collect();
        let all: Vec<&'static dyn SignatureVerificationAlgorithm> = base
            .all
            .iter()
            .filter(|a| keys.contains(&a.public_key_alg_id()))
            .copied()
            .collect();
        WebPkiSupportedAlgorithms {
            all: Box::leak(all.into_boxed_slice()),
            mapping: Box::leak(mapping.into_boxed_slice()),
        }
    })
}

/// Which mode a provider amounts to: `minimal` when it offers no NIST
/// group and verifies nothing but RSA handshake signatures, else `all`.
pub fn mode_of(p: &CryptoProvider) -> Curves {
    let nist_kx = p.kx_groups.iter().any(|g| is_nist_group(g.name()));
    let non_rsa = p
        .signature_verification_algorithms
        .mapping
        .iter()
        .any(|(s, _)| !is_rsa_scheme(*s));
    if nist_kx || non_rsa {
        Curves::All
    } else {
        Curves::Minimal
    }
}

/// The mode of the installed process default, if one is installed.
pub fn installed_mode() -> Option<Curves> {
    CryptoProvider::get_default().map(|p| mode_of(p))
}

/// Install `mode`'s provider as the process default. `Ok` when the
/// process now connects with `mode`, whether this call installed it or an
/// earlier one did; `Err(mode in force)` when a different policy was
/// installed first (only a restart changes it).
pub fn install(mode: Curves) -> Result<(), Curves> {
    match provider(mode).install_default() {
        Ok(()) => Ok(()),
        Err(_) => match installed_mode() {
            Some(m) if m == mode => Ok(()),
            Some(m) => Err(m),
            // install_default failed, so something is installed.
            None => Err(Curves::All),
        },
    }
}

/// How sure an error is that minimal mode's refusal is behind it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The error names it: the chain is signed with an algorithm minimal
    /// mode does not verify, or the server picked a group or signature
    /// scheme it was not offered.
    Shown,
    /// The server ended the handshake with `handshake_failure` (or
    /// `insufficient_security`): what a server with neither X25519 nor an
    /// RSA certificate sends, though not only such a server.
    Likely,
}

/// [`Refusal`] for one rustls error.
#[allow(deprecated)] // CertificateError::UnsupportedSignatureAlgorithm, still produced
pub fn refusal_of_rustls(e: &rustls::Error) -> Option<Refusal> {
    use rustls::{AlertDescription, CertificateError, Error, PeerMisbehaved};
    match e {
        Error::InvalidCertificate(
            CertificateError::UnsupportedSignatureAlgorithm
            | CertificateError::UnsupportedSignatureAlgorithmContext { .. }
            | CertificateError::UnsupportedSignatureAlgorithmForPublicKeyContext { .. },
        ) => Some(Refusal::Shown),
        Error::PeerMisbehaved(
            PeerMisbehaved::SignedHandshakeWithUnadvertisedSigScheme
            | PeerMisbehaved::SelectedUnofferedKxGroup
            | PeerMisbehaved::IllegalHelloRetryRequestWithUnofferedNamedGroup,
        ) => Some(Refusal::Shown),
        Error::AlertReceived(
            AlertDescription::HandshakeFailure | AlertDescription::InsufficientSecurity,
        ) => Some(Refusal::Likely),
        _ => None,
    }
}

/// [`Refusal`] for an error and everything under it. A rustls error is
/// found by type (also inside an `io::Error`, whose `source()` skips the
/// error it wraps), else by the words rustls prints for one.
pub fn refusal_of(err: &(dyn StdError + 'static)) -> Option<Refusal> {
    let mut cur = Some(err);
    while let Some(e) = cur {
        if let Some(r) = e.downcast_ref::<rustls::Error>() {
            if let Some(found) = refusal_of_rustls(r) {
                return Some(found);
            }
        }
        if let Some(inner) = e
            .downcast_ref::<std::io::Error>()
            .and_then(|io| io.get_ref())
            .and_then(|i| i.downcast_ref::<rustls::Error>())
        {
            if let Some(found) = refusal_of_rustls(inner) {
                return Some(found);
            }
        }
        if let Some(found) = refusal_in_text(&e.to_string()) {
            return Some(found);
        }
        cur = e.source();
    }
    None
}

/// [`Refusal`] from an error's text, for an error that reached a string
/// before anyone looked at it: the forms rustls's `Display` writes.
pub fn refusal_in_text(text: &str) -> Option<Refusal> {
    const SHOWN: &[&str] = &[
        "UnsupportedSignatureAlgorithm",
        "SignedHandshakeWithUnadvertisedSigScheme",
        "SelectedUnofferedKxGroup",
        "IllegalHelloRetryRequestWithUnofferedNamedGroup",
    ];
    const LIKELY: &[&str] = &[
        "received fatal alert: HandshakeFailure",
        "received fatal alert: InsufficientSecurity",
    ];
    if SHOWN.iter().any(|s| text.contains(s)) {
        Some(Refusal::Shown)
    } else if LIKELY.iter().any(|s| text.contains(s)) {
        Some(Refusal::Likely)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_offers_the_hybrid_then_x25519_and_nothing_else() {
        let p = provider(Curves::Minimal);
        let names: Vec<NamedGroup> = p.kx_groups.iter().map(|g| g.name()).collect();
        assert_eq!(names, vec![NamedGroup::X25519MLKEM768, NamedGroup::X25519]);
        assert_eq!(mode_of(&p), Curves::Minimal);
    }

    #[test]
    fn minimal_verifies_rsa_only() {
        let algs = provider(Curves::Minimal).signature_verification_algorithms;
        let schemes = algs.supported_schemes();
        assert!(!schemes.is_empty());
        assert!(
            schemes.iter().all(|s| is_rsa_scheme(*s)),
            "non-RSA handshake scheme offered: {schemes:?}"
        );
        let rsa = rustls::pki_types::alg_id::RSA_ENCRYPTION;
        assert!(algs.all.iter().all(|a| a.public_key_alg_id() == rsa));
        // PKCS#1 x3, its absent-parameters encodings x3, PSS x3.
        assert_eq!(algs.all.len(), 9, "the RSA chain algorithms");
    }

    #[test]
    fn all_restores_the_defaults_with_the_hybrid_first() {
        let p = provider(Curves::All);
        let names: Vec<NamedGroup> = p.kx_groups.iter().map(|g| g.name()).collect();
        assert_eq!(names[0], NamedGroup::X25519MLKEM768);
        assert!(names.contains(&NamedGroup::secp256r1));
        assert!(names.contains(&NamedGroup::secp384r1));
        assert_eq!(
            names
                .iter()
                .filter(|n| **n == NamedGroup::X25519MLKEM768)
                .count(),
            1
        );
        assert_eq!(mode_of(&p), Curves::All);
        assert!(p
            .signature_verification_algorithms
            .supported_schemes()
            .contains(&SignatureScheme::ECDSA_NISTP256_SHA256));
    }

    #[test]
    fn the_mode_is_one_of_two_words() {
        assert_eq!(Curves::parse("minimal"), Ok(Curves::Minimal));
        assert_eq!(Curves::parse(" all "), Ok(Curves::All));
        let err = Curves::parse("true").unwrap_err();
        assert!(err.contains("`minimal`") && err.contains("`all`"), "{err}");
        assert_eq!(Curves::default(), Curves::Minimal);
        for c in [Curves::Minimal, Curves::All] {
            assert_eq!(Curves::parse(c.as_str()), Ok(c));
        }
    }

    #[test]
    fn refusals_are_read_from_errors_and_their_text() {
        let alert = rustls::Error::AlertReceived(rustls::AlertDescription::HandshakeFailure);
        assert_eq!(refusal_of_rustls(&alert), Some(Refusal::Likely));
        let io = std::io::Error::new(std::io::ErrorKind::InvalidData, alert.clone());
        assert_eq!(refusal_of(&io), Some(Refusal::Likely));
        assert_eq!(refusal_in_text(&alert.to_string()), Some(Refusal::Likely));
        #[allow(deprecated)]
        let cert = rustls::Error::InvalidCertificate(
            rustls::CertificateError::UnsupportedSignatureAlgorithm,
        );
        assert_eq!(refusal_in_text(&cert.to_string()), Some(Refusal::Shown));
        let expired = rustls::Error::InvalidCertificate(rustls::CertificateError::Expired);
        assert_eq!(refusal_of_rustls(&expired), None);
        assert_eq!(refusal_in_text("connection refused"), None);
    }
}
