//! Hermetic signed-release inputs shared by CLI and desktop tests. This
//! module is test-only and uses a Unix-socket loopback, never HTTP in prod.
//! The release is signed with a throwaway RSA-4096 key made in the test
//! process; the binary under test trusts it only through the test-support
//! seam in `release_sig::trusted_keys` (VELES_TEST_RELEASE_KEY beside
//! VELES_TEST_RELEASE_UNIX_SOCKET), which release builds do not have.
#![cfg(unix)]
use crate::release_sig::test_keys::rsa4096;
use std::io::Write as _;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

/// What the fixture release gets wrong, if anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Case {
    /// Signed by the trusted test key; every hash matches.
    Good,
    /// The served archive differs from the bytes SHA256SUMS (and the
    /// manifest) name; the signature is good.
    ArchiveChanged,
    /// SHA256SUMS is signed by another RSA-4096 key.
    SignedByOtherKey,
    /// There is no SHA256SUMS.rsa4096.sig (a release before 0.3.1).
    NoSignature,
    /// SHA256SUMS does not list the archive the manifest names.
    ArchiveUnlisted,
    /// The served manifest differs from the one SHA256SUMS names.
    ManifestChanged,
    /// The manifest names another hash for the archive than SHA256SUMS
    /// (both signed: a release run that contradicts itself).
    ManifestDisagrees,
}

/// A fixture release being served.
pub struct Release {
    /// The release URL to pass as `--release`.
    pub base: String,
    /// VELES_TEST_RELEASE_UNIX_SOCKET.
    pub socket: PathBuf,
    /// VELES_TEST_RELEASE_KEY: the PEM the binary under test trusts.
    pub key: String,
}

pub fn fixture(home: &Path, case: Case) -> Release {
    fixture_with_info(home, case, "1.0.0", "1.0.0", "abcdef1")
}

pub fn fixture_with_info(
    home: &Path,
    case: Case,
    manifest_version: &str,
    bundle_version: &str,
    bundle_revision: &str,
) -> Release {
    let arch = std::env::consts::ARCH;
    let system = format!("{arch}-linux");
    let source = home.join("bundle-source");
    std::fs::create_dir_all(source.join("bin")).unwrap();
    std::fs::write(source.join("BUNDLE-INFO.json"), format!(r#"{{"version":{bundle_version:?},"revision":{bundle_revision:?},"architecture":{arch:?}}}"#)).unwrap();
    std::fs::write(source.join("bin/veles"), "signed fixture\n").unwrap();
    let archive = home.join("fixture.tar.zst");
    let encoder =
        zstd::stream::write::Encoder::new(std::fs::File::create(&archive).unwrap(), 0).unwrap();
    let mut tar = tar::Builder::new(encoder);
    tar.append_dir_all(".", &source).unwrap();
    tar.into_inner().unwrap().finish().unwrap();
    let archive_bytes = std::fs::read(&archive).unwrap();
    let digest = crate::sha256(&archive_bytes);
    let commit = "abcdef1234567890abcdef1234567890abcdef12";
    let name = format!("veles-{manifest_version}-abcdef1-linux-{arch}.tar.zst");
    let manifest = serde_json::json!({
        "schemaVersion": 1, "repository": "77787777778777/veles",
        "tag": "v1.0.0", "commit": commit, "version": manifest_version,
        "systems": ["x86_64-linux", "aarch64-linux", system],
        "source": format!("git+https://github.com/77787777778777/veles?rev={commit}"),
        "signing": {"files": "rsa4096-pss-sha512", "android": "explicit-upload-key"},
        "artifacts": [{
            "name": name,
            "sha256": if case == Case::ManifestDisagrees { crate::sha256(b"other bytes") } else { digest.clone() },
            "size": archive_bytes.len(), "kind": "archive"
        }]
    });
    let manifest = serde_json::to_vec(&manifest).unwrap();
    let mut sums = format!("{}  release-manifest.json\n", crate::sha256(&manifest));
    let manifest = if case == Case::ManifestChanged {
        let mut changed = manifest;
        changed.push(b'\n');
        changed
    } else {
        manifest
    };
    if case != Case::ArchiveUnlisted {
        sums.push_str(&format!("{digest}  {name}\n"));
    }
    sums.push_str(&format!(
        "{}  LICENSE\n",
        crate::sha256(b"fixture licence\n")
    ));
    let signer = if case == Case::SignedByOtherKey { 1 } else { 0 };
    let signature = rsa4096(signer).sign(sums.as_bytes());
    let socket = home.join("release.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let root = format!("http://localhost/77787777778777/veles/releases/download/v1.0.0/{name}");
    let base = root.strip_suffix(&name).unwrap().to_owned();
    let archive_bytes = if case == Case::ArchiveChanged {
        let mut changed = archive_bytes;
        *changed.last_mut().unwrap() ^= 1;
        changed
    } else {
        archive_bytes
    };
    let mut files = vec![
        ("SHA256SUMS".to_owned(), sums.into_bytes()),
        ("release-manifest.json".to_owned(), manifest),
        (name.to_owned(), archive_bytes),
        ("LICENSE".to_owned(), b"fixture licence\n".to_vec()),
    ];
    if case != Case::NoSignature {
        files.push(("SHA256SUMS.rsa4096.sig".to_owned(), signature));
    }
    let request_log = home.join("release-requests");
    std::thread::spawn(move || loop {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let n = std::io::Read::read(&mut stream, &mut buffer).unwrap();
            request.extend_from_slice(&buffer[..n]);
            if n == 0 || request.windows(4).any(|part| part == b"\r\n\r\n") {
                break;
            }
        }
        let request = String::from_utf8_lossy(&request);
        let path = request.split_whitespace().nth(1).unwrap_or("").to_owned();
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&request_log)
            .unwrap()
            .write_all(format!("{path}\n").as_bytes())
            .unwrap();
        let path = path.strip_prefix("http://localhost").unwrap_or(&path);
        let body = path
            .strip_prefix("/77787777778777/veles/releases/download/v1.0.0/")
            .and_then(|file| files.iter().find(|(name, _)| name == file))
            .map(|(_, body)| body);
        match body {
            Some(body) => {
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(body);
            }
            None => {
                let _ = write!(
                    stream,
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            }
        }
    });
    Release {
        base,
        socket,
        key: rsa4096(0).public_pem.clone(),
    }
}
