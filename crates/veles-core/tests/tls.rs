//! veles's outbound TLS policy against real handshakes (PLAN-pq.md D5,
//! P3): local rustls servers on loopback, each configured to offer one
//! thing, and the client policy `veles_core::tls` builds.
//!
//! `minimal` (the default for connections) offers X25519MLKEM768 then
//! X25519 and takes RSA server certificates only, the chain included;
//! `all` gives back P-256, P-384 and Ed25519. Web reading (`[tls]
//! web_curves`, default `all`) has its own client config, which must not
//! leak into the process default nor take it. The certificates are static fixtures
//! (`tests/fixtures/tls/README.md` has the openssl commands).
//!
//! Only `the_installed_provider_is_what_reqwest_connects_with` touches the
//! process default; every other test builds its client config from an
//! explicit provider, so the order the tests run in does not matter.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use rustls::crypto::aws_lc_rs::{self, kx_group};
use rustls::crypto::{CryptoProvider, SupportedKxGroup};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConfig, ClientConnection, NamedGroup, RootCertStore, ServerConfig};
use veles_core::tls::{self, Curves, Scope};

const RSA_CA: &[u8] = include_bytes!("fixtures/tls/rsa-ca.pem");
const P256_CA: &[u8] = include_bytes!("fixtures/tls/p256-ca.pem");
const RSA_LEAF: &[u8] = include_bytes!("fixtures/tls/rsa-leaf.pem");
const RSA_LEAF_KEY: &[u8] = include_bytes!("fixtures/tls/rsa-leaf.key");
const P256_LEAF: &[u8] = include_bytes!("fixtures/tls/p256-leaf.pem");
const P256_LEAF_KEY: &[u8] = include_bytes!("fixtures/tls/p256-leaf.key");
const RSA_LEAF_BY_P256_CA: &[u8] = include_bytes!("fixtures/tls/rsa-leaf-by-p256-ca.pem");

const IO_TIMEOUT: Duration = Duration::from_secs(20);

fn certs(pem: &[u8]) -> Vec<CertificateDer<'static>> {
    CertificateDer::pem_slice_iter(pem)
        .collect::<Result<Vec<_>, _>>()
        .expect("fixture certificate")
}

fn key(pem: &[u8]) -> PrivateKeyDer<'static> {
    PrivateKeyDer::from_pem_slice(pem).expect("fixture key")
}

/// Both test CAs: whatever a test refuses, it refuses for the policy, not
/// for an unknown issuer.
fn roots() -> RootCertStore {
    let mut roots = RootCertStore::empty();
    for pem in [RSA_CA, P256_CA] {
        for c in certs(pem) {
            roots.add(c).expect("trust anchor");
        }
    }
    roots
}

/// One loopback server: `chain` and `key` as its certificate, `groups` as
/// the only key exchange it accepts. It serves one connection: the
/// handshake, then one HTTP request answered `ok`. The thread's result is
/// the group the handshake settled on, or the server's own error.
struct Server {
    addr: SocketAddr,
    done: JoinHandle<Result<NamedGroup, String>>,
}

fn serve(chain: &[u8], key_pem: &[u8], groups: Vec<&'static dyn SupportedKxGroup>) -> Server {
    let provider = CryptoProvider {
        kx_groups: groups,
        ..aws_lc_rs::default_provider()
    };
    let cfg = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_no_client_auth()
        .with_single_cert(certs(chain), key(key_pem))
        .expect("server certificate");
    let cfg = Arc::new(cfg);
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let done = std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().map_err(|e| e.to_string())?;
        sock.set_read_timeout(Some(IO_TIMEOUT)).ok();
        sock.set_write_timeout(Some(IO_TIMEOUT)).ok();
        let mut conn = rustls::ServerConnection::new(cfg).map_err(|e| e.to_string())?;
        while conn.is_handshaking() {
            conn.complete_io(&mut sock).map_err(|e| e.to_string())?;
        }
        let group = conn
            .negotiated_key_exchange_group()
            .map(|g| g.name())
            .ok_or("no group negotiated")?;
        let mut tls = rustls::Stream::new(&mut conn, &mut sock);
        let mut req = Vec::new();
        let mut buf = [0u8; 4096];
        while !req.windows(4).any(|w| w == b"\r\n\r\n") {
            match tls.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => req.extend_from_slice(&buf[..n]),
            }
        }
        let _ =
            tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        conn.send_close_notify();
        let _ = conn.complete_io(&mut sock);
        Ok(group)
    });
    Server { addr, done }
}

/// Connect to `server` the way veles does in `mode`, send one request
/// and read the answer. The group the handshake settled on, or the
/// client's error.
fn connect(mode: Curves, server: &Server) -> Result<NamedGroup, std::io::Error> {
    let cfg = ClientConfig::builder_with_provider(Arc::new(tls::provider(mode)))
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_root_certificates(roots())
        .with_no_client_auth();
    let name = ServerName::try_from("localhost").expect("server name");
    let mut conn = ClientConnection::new(Arc::new(cfg), name).map_err(std::io::Error::other)?;
    let mut sock = TcpStream::connect(server.addr)?;
    sock.set_read_timeout(Some(IO_TIMEOUT))?;
    sock.set_write_timeout(Some(IO_TIMEOUT))?;
    while conn.is_handshaking() {
        conn.complete_io(&mut sock)?;
    }
    let group = conn
        .negotiated_key_exchange_group()
        .map(|g| g.name())
        .expect("a finished handshake has a group");
    let mut tls = rustls::Stream::new(&mut conn, &mut sock);
    tls.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")?;
    let mut body = Vec::new();
    let _ = tls.read_to_end(&mut body);
    assert!(
        body.ends_with(b"ok"),
        "the server answered: {:?}",
        String::from_utf8_lossy(&body)
    );
    Ok(group)
}

fn join(server: Server) -> Result<NamedGroup, String> {
    server.done.join().expect("server thread")
}

fn p256_server() -> Server {
    serve(
        P256_LEAF,
        P256_LEAF_KEY,
        aws_lc_rs::default_provider().kx_groups,
    )
}

fn rsa_server(groups: Vec<&'static dyn SupportedKxGroup>) -> Server {
    serve(RSA_LEAF, RSA_LEAF_KEY, groups)
}

/// Case 1: A server whose certificate is ECDSA P-256 (under an RSA CA, so only
/// the handshake signature is at stake): `minimal` refuses, and the refusal
/// says why and names `[tls] curves`; with `all` it connects.
#[test]
fn a_p256_certificate_is_refused_and_all_lets_it_in() {
    let server = p256_server();
    let err = connect(Curves::Minimal, &server).expect_err("minimal must refuse a P-256 server");
    let _ = join(server);
    let hint = tls::hint_for(Scope::Connections, Curves::Minimal, &err)
        .unwrap_or_else(|| panic!("no hint on the refusal: {err:?}"));
    assert!(hint.contains("[tls] curves = \"all\""), "{hint}");
    assert!(hint.contains("RSA server certificates"), "{hint}");
    assert!(hint.contains("X25519"), "{hint}");

    let server = p256_server();
    connect(Curves::All, &server).expect("`all` connects to a P-256 server");
    join(server).expect("the server finished its handshake");
}

/// Case 2: An RSA server that accepts only secp256r1 for key exchange: `minimal`
/// refuses (it offers no NIST group), `all` connects.
#[test]
fn a_secp256r1_only_server_is_refused_and_all_lets_it_in() {
    let server = rsa_server(vec![kx_group::SECP256R1]);
    let err = connect(Curves::Minimal, &server).expect_err("minimal must not offer secp256r1");
    let _ = join(server);
    assert!(
        tls::hint_for(Scope::Connections, Curves::Minimal, &err).is_some(),
        "no hint on the refusal: {err:?}"
    );

    let server = rsa_server(vec![kx_group::SECP256R1]);
    let group = connect(Curves::All, &server).expect("`all` offers secp256r1");
    assert_eq!(group, NamedGroup::secp256r1);
    join(server).expect("the server finished its handshake");
}

/// Case 3: An RSA server that accepts only the X25519MLKEM768 hybrid: `minimal`
/// connects, on the hybrid (both ends say so).
#[test]
fn a_hybrid_only_server_connects_on_the_hybrid() {
    let server = rsa_server(vec![kx_group::X25519MLKEM768]);
    let group = connect(Curves::Minimal, &server).expect("minimal offers X25519MLKEM768");
    assert_eq!(group, NamedGroup::X25519MLKEM768);
    assert_eq!(join(server), Ok(NamedGroup::X25519MLKEM768));
}

/// Case 4: An RSA server with X25519: `minimal` connects.
#[test]
fn an_rsa_x25519_server_connects() {
    let server = rsa_server(vec![kx_group::X25519]);
    let group = connect(Curves::Minimal, &server).expect("minimal offers X25519");
    assert_eq!(group, NamedGroup::X25519);
    assert_eq!(join(server), Ok(NamedGroup::X25519));
}

/// Case 5: An RSA leaf issued by a P-256 CA: the handshake signature is RSA,
/// but the chain is not, and `minimal` verifies chains with RSA only.
/// `all` connects to the same server, so the refusal is the chain's.
#[test]
fn an_rsa_leaf_under_a_p256_ca_is_refused() {
    let server = serve(
        RSA_LEAF_BY_P256_CA,
        RSA_LEAF_KEY,
        vec![kx_group::X25519MLKEM768, kx_group::X25519],
    );
    let err =
        connect(Curves::Minimal, &server).expect_err("minimal must refuse a P-256-signed chain");
    let _ = join(server);
    eprintln!("minimal client, P-256-signed chain: {err}");
    assert!(
        tls::hint_for(Scope::Connections, Curves::Minimal, &err).is_some(),
        "the chain's refusal names its cause: {err:?}"
    );

    let server = serve(
        RSA_LEAF_BY_P256_CA,
        RSA_LEAF_KEY,
        vec![kx_group::X25519MLKEM768, kx_group::X25519],
    );
    connect(Curves::All, &server).expect("`all` verifies the P-256 chain");
    join(server).expect("the server finished its handshake");
}

/// Case 6: After the process-default install, a `reqwest::Client` built the
/// ordinary way (plus the fixture root) is refused by the P-256 server
/// and accepted by the RSA/X25519 one. reqwest falls back to ring when no
/// default is installed, and ring would take the P-256 server, so this
/// proves reqwest connects with the installed provider.
#[test]
fn the_installed_provider_is_what_reqwest_connects_with() {
    assert_eq!(tls::install(Curves::Minimal), Curves::Minimal);
    assert_eq!(tls::installed_mode(), Some(Curves::Minimal));

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    // reqwest's connector wants a runtime in reach when the client is built.
    let _in_rt = rt.enter();
    let client = reqwest::Client::builder()
        .no_proxy()
        .add_root_certificate(reqwest::Certificate::from_pem(RSA_CA).expect("root"))
        .timeout(IO_TIMEOUT)
        .build()
        .expect("client");

    let refused = p256_server();
    let url = format!("https://127.0.0.1:{}/", refused.addr.port());
    let err = rt
        .block_on(client.get(&url).send())
        .expect_err("the installed minimal provider refuses a P-256 server");
    let _ = join(refused);
    let text = tls::describe(&err);
    assert!(text.contains("[tls] curves = \"all\""), "{text}");

    let accepted = rsa_server(vec![kx_group::X25519]);
    let url = format!("https://127.0.0.1:{}/", accepted.addr.port());
    let body = rt
        .block_on(async { client.get(&url).send().await?.text().await })
        .expect("the installed minimal provider takes an RSA/X25519 server");
    assert_eq!(body, "ok");
    assert_eq!(join(accepted), Ok(NamedGroup::X25519));
}

/// The two scopes do not leak into each other: with the process default
/// installed as `minimal`, the web-reading client (`all` by default)
/// reads the P-256 site, and an ordinary client built after it in the
/// same process is still refused by the same server.
#[test]
fn the_web_scope_and_the_process_default_stay_apart() {
    assert_eq!(tls::install(Curves::Minimal), Curves::Minimal);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    // reqwest's connector wants a runtime in reach when the client is built.
    let _in_rt = rt.enter();
    let web = web_client(veles_core::config::TlsSection::default().web_curves);

    let site = p256_server();
    let url = format!("https://127.0.0.1:{}/", site.addr.port());
    let body = rt
        .block_on(async { web.get(&url).send().await?.text().await })
        .expect("the web client reads a P-256 site by default");
    assert_eq!(body, "ok");
    join(site).expect("the server finished its handshake");

    let ordinary = reqwest::Client::builder()
        .no_proxy()
        .add_root_certificate(reqwest::Certificate::from_pem(RSA_CA).expect("root"))
        .timeout(IO_TIMEOUT)
        .build()
        .expect("client");
    let site = p256_server();
    let url = format!("https://127.0.0.1:{}/", site.addr.port());
    rt.block_on(ordinary.get(&url).send())
        .expect_err("an ordinary client still refuses the P-256 site");
    let _ = join(site);
}

/// A web-reading client the way `tls::web_client_builder` makes one, under
/// `mode`, trusting the fixture CAs.
fn web_client(mode: Curves) -> reqwest::Client {
    tls::web_client_builder_with(mode, roots())
        .no_proxy()
        .timeout(IO_TIMEOUT)
        .build()
        .expect("web client")
}

/// Case 8: The web-reading client reads a site whose only certificate is
/// P-256 by default (`[tls] web_curves` defaults to `all`), whatever the
/// process default is.
#[test]
fn the_web_client_reads_a_p256_site_by_default() {
    assert_eq!(
        veles_core::config::TlsSection::default().web_curves,
        Curves::All
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    // reqwest's connector wants a runtime in reach when the client is built.
    let _in_rt = rt.enter();
    let web = web_client(veles_core::config::TlsSection::default().web_curves);
    let site = p256_server();
    let url = format!("https://127.0.0.1:{}/", site.addr.port());
    let body = rt
        .block_on(async { web.get(&url).send().await?.text().await })
        .expect("the web client reads a P-256 site by default");
    assert_eq!(body, "ok");
    join(site).expect("the server finished its handshake");
}

/// Case 9: With `[tls] web_curves = "minimal"` the web client refuses that
/// site, and the hint names `web_curves`, not `curves`.
#[test]
fn web_curves_minimal_refuses_and_names_web_curves() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    // reqwest's connector wants a runtime in reach when the client is built.
    let _in_rt = rt.enter();
    let web = web_client(Curves::Minimal);
    let site = p256_server();
    let url = format!("https://127.0.0.1:{}/", site.addr.port());
    let err = rt
        .block_on(web.get(&url).send())
        .expect_err("web_curves = minimal refuses a P-256 site");
    let _ = join(site);
    let hint = tls::hint_for(Scope::Web, Curves::Minimal, &err)
        .unwrap_or_else(|| panic!("no hint on the refusal: {err:?}"));
    assert!(hint.contains("[tls] web_curves = \"all\""), "{hint}");
}

/// Case 7: No source under `crates/` installs or builds ring's provider any
/// more: every TLS client is on `veles_core::tls`'s.
#[test]
fn no_source_names_rings_provider() {
    fn walk(dir: &std::path::Path, out: &mut Vec<(std::path::PathBuf, String)>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                if p.file_name().is_some_and(|n| n == "target") {
                    continue;
                }
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                if let Ok(s) = std::fs::read_to_string(&p) {
                    out.push((p, s));
                }
            }
        }
    }
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut sources = Vec::new();
    walk(&crates, &mut sources);
    assert!(
        sources
            .iter()
            .any(|(p, _)| p.ends_with("veles-core/src/tls.rs")),
        "the walk found no sources at all — the path is wrong, and the check would pass vacuously"
    );
    // Spelled in two pieces so this file does not match itself.
    let needle = concat!("ring::", "default_provider()");
    let hits: Vec<_> = sources
        .iter()
        .filter(|(_, s)| s.contains(needle))
        .map(|(p, _)| p.display().to_string())
        .collect();
    assert!(
        hits.is_empty(),
        "these name ring's provider; use veles_core::tls instead: {hits:?}"
    );
}

/// Live probe, not part of any gate: the real rustls client against real
/// endpoints, handshake only (no request, no headers), under `minimal` and
/// under `all`, with the webpki roots web reading uses. The openssl probes
/// of 2026-12-07 restricted the handshake signature schemes but not the
/// algorithms the chain is verified with; this checks the whole chain.
///
/// `VELES_TLS_PROBE="api.anthropic.com github.com irc.libera.chat:6697" \
///   cargo test -p veles-core --test tls -- --ignored --nocapture live_probe`
#[test]
#[ignore = "network: set VELES_TLS_PROBE to host[:port] names"]
fn live_probe() {
    let hosts = std::env::var("VELES_TLS_PROBE").unwrap_or_default();
    let hosts: Vec<&str> = hosts
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|h| !h.is_empty())
        .collect();
    assert!(
        !hosts.is_empty(),
        "set VELES_TLS_PROBE to host[:port] names"
    );
    for target in hosts {
        let (host, port) = match target.rsplit_once(':') {
            Some((h, p)) => (h, p.parse::<u16>().expect("port")),
            None => (target, 443),
        };
        for mode in [Curves::Minimal, Curves::All] {
            let outcome = handshake(mode, host, port);
            let line = match outcome {
                Ok(group) => format!("connected, {group:?}"),
                Err(e) => {
                    let why = match tls::refusal_of(&e) {
                        Some(r) => format!("refusal_of: {r:?}"),
                        None => "refusal_of: none".to_string(),
                    };
                    format!("FAILED: {e} ({why})")
                }
            };
            println!("{target:<34} {:<8} {line}", mode.as_str());
        }
    }
}

fn handshake(mode: Curves, host: &str, port: u16) -> Result<NamedGroup, std::io::Error> {
    use std::net::ToSocketAddrs;
    let cfg = ClientConfig::builder_with_provider(Arc::new(tls::provider(mode)))
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_root_certificates(tls::default_roots())
        .with_no_client_auth();
    let name = ServerName::try_from(host.to_string()).map_err(std::io::Error::other)?;
    let mut conn = ClientConnection::new(Arc::new(cfg), name).map_err(std::io::Error::other)?;
    let addr = (host, port)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| std::io::Error::other("no address"))?;
    let mut sock = TcpStream::connect_timeout(&addr, IO_TIMEOUT)?;
    sock.set_read_timeout(Some(IO_TIMEOUT))?;
    sock.set_write_timeout(Some(IO_TIMEOUT))?;
    while conn.is_handshaking() {
        conn.complete_io(&mut sock)?;
    }
    let group = conn
        .negotiated_key_exchange_group()
        .map(|g| g.name())
        .expect("a finished handshake has a group");
    conn.send_close_notify();
    let _ = conn.complete_io(&mut sock);
    Ok(group)
}

/// An RSA/X25519 server that accepts `h2` and `http/1.1` by ALPN and
/// reports what the handshake settled on (`None`: the client offered no
/// ALPN). It answers one HTTP/1.1 request when that is what was agreed.
type AlpnSeen = JoinHandle<Result<Option<Vec<u8>>, String>>;

fn alpn_server() -> (SocketAddr, AlpnSeen) {
    let provider = CryptoProvider {
        kx_groups: vec![kx_group::X25519],
        ..aws_lc_rs::default_provider()
    };
    let mut cfg = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_no_client_auth()
        .with_single_cert(certs(RSA_LEAF), key(RSA_LEAF_KEY))
        .expect("server certificate");
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let cfg = Arc::new(cfg);
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let done = std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().map_err(|e| e.to_string())?;
        sock.set_read_timeout(Some(IO_TIMEOUT)).ok();
        sock.set_write_timeout(Some(IO_TIMEOUT)).ok();
        let mut conn = rustls::ServerConnection::new(cfg).map_err(|e| e.to_string())?;
        while conn.is_handshaking() {
            conn.complete_io(&mut sock).map_err(|e| e.to_string())?;
        }
        let alpn = conn.alpn_protocol().map(|p| p.to_vec());
        if alpn.as_deref() != Some(b"h2".as_slice()) {
            let mut tls = rustls::Stream::new(&mut conn, &mut sock);
            let mut req = Vec::new();
            let mut buf = [0u8; 4096];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                match tls.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => req.extend_from_slice(&buf[..n]),
                }
            }
            let _ = tls
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        }
        conn.send_close_notify();
        let _ = conn.complete_io(&mut sock);
        Ok(alpn)
    });
    (addr, done)
}

/// The web-reading client offers by ALPN exactly what a client reqwest
/// configures itself offers. reqwest sets ALPN only on its own config, so
/// one handed over with `use_preconfigured_tls` must carry it already;
/// without it the hello has no ALPN at all.
#[test]
fn the_web_client_offers_what_reqwest_offers() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    // reqwest's connector wants a runtime in reach when the client is built.
    let _in_rt = rt.enter();
    let ordinary = reqwest::Client::builder()
        .no_proxy()
        .add_root_certificate(reqwest::Certificate::from_pem(RSA_CA).expect("root"))
        .timeout(IO_TIMEOUT)
        .build()
        .expect("client");
    let web = web_client(Curves::Minimal);

    let mut seen = Vec::new();
    for client in [&ordinary, &web] {
        let (addr, done) = alpn_server();
        let url = format!("https://127.0.0.1:{}/", addr.port());
        let answer = rt.block_on(async { client.get(&url).send().await?.text().await });
        let alpn = done.join().expect("server thread").expect("handshake");
        if alpn.as_deref() == Some(b"http/1.1".as_slice()) {
            assert_eq!(answer.expect("an HTTP/1.1 answer"), "ok");
        }
        seen.push(alpn);
    }
    assert!(seen[0].is_some(), "reqwest's own client offers ALPN");
    assert_eq!(
        seen[1].as_deref().map(String::from_utf8_lossy),
        seen[0].as_deref().map(String::from_utf8_lossy),
        "the web client's ALPN, against reqwest's own"
    );
}
