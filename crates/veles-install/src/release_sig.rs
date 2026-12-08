//! Release signatures (PLAN-pq.md D8, phase P8).
//!
//! A release is signed once: `SHA256SUMS` lists every other release file
//! (the manifest, the archives, the AppImages, the Windows zip, the
//! plugins, the licences), and `SHA256SUMS.rsa4096.sig` is a detached
//! RSASSA-PSS signature over its exact bytes: SHA-512, MGF1 with SHA-512,
//! a 64-byte salt, by an RSA-4096 key the owner holds. The raw signature
//! is 512 bytes. `scripts/release/sign-release.sh` makes it on the owner's
//! machine; nothing in CI holds the key.
//!
//! The trusted public keys are compiled in. Nothing at run time (no
//! environment variable, flag or config value) adds to them or replaces
//! them; the test-only seam below exists only in `test-support` builds,
//! together with the loopback transport it serves.
use anyhow::{bail, Context, Result};
use base64::Engine as _;
use std::collections::BTreeMap;

/// The signed checksum list.
pub const SUMS: &str = "SHA256SUMS";
/// Its detached signature.
pub const SIGNATURE: &str = "SHA256SUMS.rsa4096.sig";
/// How `release-manifest.json` names this scheme (`signing.files`).
pub const SCHEME: &str = "rsa4096-pss-sha512";
/// An RSA-4096 signature is exactly the modulus long.
pub const SIGNATURE_LEN: usize = 512;
/// The refusal for a release that has no `SHA256SUMS.rsa4096.sig`.
pub const NO_SIGNATURE: &str = "this release has no SHA256SUMS.rsa4096.sig: releases before 0.3.1 were signed with Sigstore, and this veles does not check those; install 0.3.1 or later";

/// The release keys this veles trusts, newest last. Each entry is a
/// SubjectPublicKeyInfo PEM, byte for byte the file under
/// `scripts/release/` it names; `pinned_keys_are_the_repository_files`
/// holds them to those files, and to the copies in `install.sh` and
/// `install.ps1`. A later key is added here BEFORE the release that is
/// first signed with it, and the old one leaves only after that release.
pub(crate) const RELEASE_KEYS: &[(&str, &str)] = &[(
    "scripts/release/release-key-rsa4096.pub.pem",
    RELEASE_KEY_2026,
)];

/// sha256 of its DER: dd6fe65c21cb2d24727e1ec7a35bd6d87c53f4cdc0ecf6fbcbc2835aeef9e4d7
const RELEASE_KEY_2026: &str = "-----BEGIN PUBLIC KEY-----
MIICIjANBgkqhkiG9w0BAQEFAAOCAg8AMIICCgKCAgEAz0OafspWP4ZNVBgqEIxN
aPv0e4Y2i7WBczNeFLhb6RavM3rv5Urk4MY3MW1fMym7Az6oy78ctb0XZfIgzys4
uNxSJTQDp8NLik8kC4TM0RyekeMuytDtoLMoCGv8HUiW6LQ5U2yEmtwLmRT0RyTS
D/zLOPyn028WwROxkuHRUtmnCi7oz5mcVF2gZ1y6ti/eGLXr5MWvsTKst0LdWhCs
+CLvOcI/lc0yjOqN1U4qNxmdDFYHxYCIGgmIyWhkf4QNX5DFn8QIZg+OjX2cgNva
Zbjm1QpWclVpvS98pJvxuigfzsBvd2LjjsKWCOSDBC97jMMoH2hCYhjxFinu281V
t3djSBIuG8vMphL6hGgJ25wY/oNagyZP/1sh8sVEGletBYA78nzFHQwK2jljqCJV
IfSU0s6Hcaf5Lzy3QpPWpc4fdqfeVfCRl15l4Xumlw40smklcwjBjNBKqqBj6onq
LbXbu2o65yGPSujmF2jkhVHyrTTy0DyWKMzmWTJplL7MeePPrQFQ/B+3PNHKIIPz
0PCNIYnJKToB462W5g/CrRXBfilSfr7cA2+fDLsw45QTBPNtDIY+Nw4RvW7FTwQN
K9YmaNcsbA2Ajm3Fj0/vf9mKx9pdztboVwJmdJcQVa5uOF3v07MZBnofXgVp/oeN
W73rHc4JIZFQ3dop1YUWyPcCAwEAAQ==
-----END PUBLIC KEY-----
";

/// A public key that is RSA with a 4096-bit modulus; nothing else can be
/// constructed, so nothing else can be trusted.
#[derive(Clone)]
pub(crate) struct ReleaseKey {
    /// DER SubjectPublicKeyInfo.
    spki: Vec<u8>,
}

impl ReleaseKey {
    pub(crate) fn from_pem(pem: &str) -> Result<Self> {
        let body = pem
            .trim()
            .strip_prefix("-----BEGIN PUBLIC KEY-----")
            .and_then(|rest| rest.strip_suffix("-----END PUBLIC KEY-----"))
            .context("a release key is a PEM PUBLIC KEY (SubjectPublicKeyInfo)")?;
        let body: String = body.split_whitespace().collect();
        let spki = base64::engine::general_purpose::STANDARD
            .decode(body)
            .context("a release key's PEM body is not base64")?;
        let key = aws_lc_rs::rsa::PublicKey::from_der(&spki)
            .map_err(|_| anyhow::anyhow!("a release key must be an RSA public key"))?;
        anyhow::ensure!(
            key.modulus_len() == SIGNATURE_LEN,
            "a release key of {} bits is refused: release keys are RSA-4096",
            key.modulus_len() * 8
        );
        Ok(Self { spki })
    }

    #[cfg(test)]
    pub(crate) fn spki(&self) -> &[u8] {
        &self.spki
    }
}

/// The keys a release must be signed by one of.
pub(crate) fn trusted_keys() -> Result<Vec<ReleaseKey>> {
    // Test-only: the loopback release fixture signs with a throwaway key.
    // Like the loopback transport itself, this exists only in builds with
    // the `test-support` feature (never a release build), and only takes
    // effect together with that transport.
    #[cfg(all(any(test, feature = "test-support"), unix))]
    if std::env::var_os("VELES_TEST_RELEASE_UNIX_SOCKET").is_some() {
        if let Ok(pem) = std::env::var("VELES_TEST_RELEASE_KEY") {
            return Ok(vec![ReleaseKey::from_pem(&pem)?]);
        }
    }
    RELEASE_KEYS
        .iter()
        .map(|(_, pem)| ReleaseKey::from_pem(pem))
        .collect()
}

/// Accept `sums` only when `signature` is a valid signature over its
/// exact bytes by one of `keys`.
pub(crate) fn verify(keys: &[ReleaseKey], sums: &[u8], signature: &[u8]) -> Result<()> {
    // A wrong length is refused here, by name, before any key is tried.
    anyhow::ensure!(
        signature.len() == SIGNATURE_LEN,
        "{SIGNATURE} is {} bytes; an RSA-4096 signature is {SIGNATURE_LEN}",
        signature.len()
    );
    anyhow::ensure!(!keys.is_empty(), "no release key is trusted");
    for key in keys {
        let public = aws_lc_rs::signature::UnparsedPublicKey::new(
            &aws_lc_rs::signature::RSA_PSS_2048_8192_SHA512,
            &key.spki,
        );
        if public.verify(sums, signature).is_ok() {
            return Ok(());
        }
    }
    bail!("{SIGNATURE} does not verify {SUMS} under the release key this veles trusts; nothing was installed")
}

/// `SHA256SUMS` as `sha256sum` writes it: one `<64 hex>  <name>` line per
/// file (a `*` instead of the second space marks binary mode). A name
/// appears once; anything else in the file is refused, not skipped.
pub(crate) struct Sums(BTreeMap<String, String>);

impl Sums {
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self> {
        let text = std::str::from_utf8(bytes).context("SHA256SUMS is not UTF-8")?;
        let mut map = BTreeMap::new();
        for line in text.lines() {
            if line.is_empty() {
                continue;
            }
            let (hash, rest) = line
                .split_at_checked(64)
                .with_context(|| format!("SHA256SUMS has a malformed line {line:?}"))?;
            let name = rest
                .strip_prefix("  ")
                .or_else(|| rest.strip_prefix(" *"))
                .with_context(|| format!("SHA256SUMS has a malformed line {line:?}"))?;
            anyhow::ensure!(
                crate::valid_hash(hash) && !name.is_empty() && !name.contains(['/', '\\']),
                "SHA256SUMS has a malformed line {line:?}"
            );
            anyhow::ensure!(
                map.insert(name.to_owned(), hash.to_owned()).is_none(),
                "SHA256SUMS lists {name} twice"
            );
        }
        Ok(Self(map))
    }

    /// The listed SHA-256 of `name`.
    pub(crate) fn hash_of(&self, name: &str) -> Result<&str> {
        self.0
            .get(name)
            .map(String::as_str)
            .with_context(|| format!("{name} is not listed in the signed {SUMS}; refusing it"))
    }

    /// `path` holds the bytes the signed list names for `name`; returns
    /// their hash.
    pub(crate) fn check_file(&self, name: &str, path: &std::path::Path) -> Result<String> {
        let listed = self.hash_of(name)?;
        let actual = crate::bootstrap::hash(path)?;
        anyhow::ensure!(
            actual == listed,
            "{name}: its bytes differ from the signed {SUMS} (listed {listed}, downloaded {actual}); refusing it"
        );
        Ok(actual)
    }
}

/// Throwaway keys for tests, shared per test binary (an RSA-4096 key
/// takes a second or more to make in a debug build).
#[cfg(any(test, feature = "test-support"))]
pub mod test_keys {
    use aws_lc_rs::encoding::AsDer as _;
    use aws_lc_rs::signature::KeyPair as _;
    use base64::Engine as _;

    pub struct TestKey {
        pair: aws_lc_rs::rsa::KeyPair,
        /// SubjectPublicKeyInfo PEM, as the release key file is written.
        pub public_pem: String,
        /// PKCS#8 PEM of the private key, as `openssl` reads it.
        pub private_pem: String,
    }

    impl TestKey {
        pub fn sign(&self, message: &[u8]) -> Vec<u8> {
            let mut signature = vec![0u8; self.pair.public_modulus_len()];
            self.pair
                .sign(
                    &aws_lc_rs::signature::RSA_PSS_SHA512,
                    &aws_lc_rs::rand::SystemRandom::new(),
                    message,
                    &mut signature,
                )
                .expect("test signing");
            signature
        }
    }

    fn pem(label: &str, der: &[u8]) -> String {
        let body = base64::engine::general_purpose::STANDARD.encode(der);
        let mut out = format!("-----BEGIN {label}-----\n");
        for chunk in body.as_bytes().chunks(64) {
            out.push_str(std::str::from_utf8(chunk).unwrap());
            out.push('\n');
        }
        out.push_str(&format!("-----END {label}-----\n"));
        out
    }

    fn make(size: aws_lc_rs::rsa::KeySize) -> TestKey {
        let pair = aws_lc_rs::rsa::KeyPair::generate(size).expect("a test key");
        let public = pair.public_key().as_der().expect("public DER");
        let private = aws_lc_rs::encoding::AsDer::<aws_lc_rs::encoding::Pkcs8V1Der>::as_der(&pair)
            .expect("PKCS#8 DER");
        TestKey {
            public_pem: pem("PUBLIC KEY", public.as_ref()),
            private_pem: pem("PRIVATE KEY", private.as_ref()),
            pair,
        }
    }

    /// Test key `i` (RSA-4096), made once per process.
    pub fn rsa4096(i: usize) -> &'static TestKey {
        static KEYS: [std::sync::OnceLock<TestKey>; 2] =
            [std::sync::OnceLock::new(), std::sync::OnceLock::new()];
        KEYS[i].get_or_init(|| make(aws_lc_rs::rsa::KeySize::Rsa4096))
    }

    /// An RSA-2048 key: valid RSA, too short for a release key.
    pub fn rsa2048() -> &'static TestKey {
        static KEY: std::sync::OnceLock<TestKey> = std::sync::OnceLock::new();
        KEY.get_or_init(|| make(aws_lc_rs::rsa::KeySize::Rsa2048))
    }
}

#[cfg(test)]
mod tests {
    use super::test_keys::{rsa2048, rsa4096};
    use super::*;

    const SUMS_TEXT: &[u8] = b"1111111111111111111111111111111111111111111111111111111111111111  release-manifest.json\n2222222222222222222222222222222222222222222222222222222222222222  veles-1.0.0-abcdef1-linux-x86_64.tar.zst\n";

    fn key(i: usize) -> ReleaseKey {
        ReleaseKey::from_pem(&rsa4096(i).public_pem).unwrap()
    }

    fn repo_file(path: &str) -> String {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        std::fs::read_to_string(root.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    #[test]
    fn a_good_signature_is_accepted() {
        verify(&[key(0)], SUMS_TEXT, &rsa4096(0).sign(SUMS_TEXT)).unwrap();
        // The second trusted key of a rotation verifies too.
        verify(&[key(1), key(0)], SUMS_TEXT, &rsa4096(0).sign(SUMS_TEXT)).unwrap();
    }

    /// A signature made by `openssl dgst` with sign-release.sh's exact
    /// options (`rsa_pss_saltlen:digest`), over a one-line list, under a
    /// throwaway key made for this vector (2026-12-08). aws-lc-rs must take
    /// what the release script makes.
    #[test]
    fn a_signature_made_by_sign_release_sh_verifies() {
        let public = "-----BEGIN PUBLIC KEY-----
MIICIjANBgkqhkiG9w0BAQEFAAOCAg8AMIICCgKCAgEA6W3pxNlo+kCAb5yS9DBb
lZ3omIaudZaIm7RC40+ls8gqy3liI0R1elKbuW4fnPN5q9vNINQrnv6N12NOHYFm
ZJgF2lO2VEjcYJ6Kp/TcleXiIjnJTC6MizhmAhiA97Xeeq2nP52frQwDljDilwSO
EUEbKdiK/WMHyjyvuRIALPSxXXMbwrzj+qQ/61oG486xVWwMDYwnBEsWF9ChcJYg
tVOJ4mReKudayJJT0nQsTVM4+5Vz3YzLuTXbuxgXzxxornSk7rSiORE81BTjAcBq
8T6CKFVKB0argAMGdhqxTOW+KspVphXTa2+6IJMAc9Y4Z03zZaE09rFYHF8FS3wX
3wXlkqy5asKkvY3VFlXClSwO68qLAzcAC0iwgNopqjf1bnn4HprX2g2fHYKVwLt3
9rvDtuw8Hm6AGwr6IDh0lhWbQp76xkeop2vjIvAWMuqCkMGUQdyXT5dl/mY4Kza2
MmZEi05Zgd1lN21DEaIsNI3KPqi/U/UqrTJrMJ5Hr7OXGr9q4bfqdrN/MNJ0iutV
yxZ1JKaTgAUHEXvcYK3VHHPUJPrkXtlw8G9viUv1dg6KJGbmBjKJGFwd7y7vXQq4
cSrSprHYNGG6IfwVHL0vrAQ+NstfxVxcBwlDmuWmv/gfgnqCrqyo5iXifcUm8wBA
fNlDLENqRaXMjpXkh+T0rj0CAwEAAQ==
-----END PUBLIC KEY-----
";
        let signature = base64::engine::general_purpose::STANDARD
            .decode("fh171EaZuQF+nb9IkvXa/frEjbLBEjMeBT4zcEcuG5f1X9wdb+U809NohKXA1FhIDiZ8W6ZyscsXXQhMpVZJDqyLxRW7gLsGDGqY+JG4dxgkeKmdWXcs0wA08VL58B9VRNYynZk6y+1IJAWAOCdPCTdfWydpBIBbJyV31SGSGJkb1TiHyORXNoFFaydoIux8idge0/9e5UJoUguvJlh2lCRUHX9dYv/sY9KWp02AZGDvSLzuGbybW/T6ZqCo9/KfWRIT1igkX+bEMVS94zceE+SuF/50WS+DRGjQ0hS2y+9ry62icem+LgpqpGTry/f0GTMdIF4qzYFue1Ug2DvMK8m88JzQ/FPeE0+M8kTnHtdo8ZEFdinh46rCNbo4B++oBOYzCgaqkzVg7do+JFsNLVhGjScr50YusRIgavpXFdS62j3jplryBm6okk99+CwZkTxLcKSefxsX4vlA+tIUpuUPmK/zxourMNWpaKLA9yuM0wZeRA1Ds6Zk9jRhoafR9A3IfKBfFAV/3ahmXaBIGPprNaXP122D7e9YV58SmKQxjrLE6SLA5aBHxuD5btciBBwtnDV8CI59vXAKd8yE2u4rL39FUdGZyBED8bwdy1BvWKgMZOew9VPhHOAzJ60Vw6c+vDzXe0fuAEpc1/7j/7jgwZofGrsbMPBcGLgcjzc=")
            .unwrap();
        let sums = b"0000000000000000000000000000000000000000000000000000000000000000  release-manifest.json\n";
        let key = ReleaseKey::from_pem(public).unwrap();
        verify(std::slice::from_ref(&key), sums, &signature).unwrap();
        let mut changed = sums.to_vec();
        changed[0] = b'1';
        assert!(verify(&[key], &changed, &signature).is_err());
    }

    #[test]
    fn a_changed_byte_in_the_sums_is_refused() {
        let signature = rsa4096(0).sign(SUMS_TEXT);
        let mut changed = SUMS_TEXT.to_vec();
        changed[0] = b'3';
        let error = verify(&[key(0)], &changed, &signature).unwrap_err();
        assert!(
            format!("{error:#}").contains("does not verify"),
            "{error:#}"
        );
    }

    #[test]
    fn a_signature_by_another_4096_bit_key_is_refused() {
        let error = verify(&[key(0)], SUMS_TEXT, &rsa4096(1).sign(SUMS_TEXT)).unwrap_err();
        assert!(
            format!("{error:#}").contains("does not verify"),
            "{error:#}"
        );
    }

    #[test]
    fn a_truncated_or_empty_signature_is_refused_before_verifying() {
        let signature = rsa4096(0).sign(SUMS_TEXT);
        for (cut, len) in [(&signature[..511], 511), (&[][..], 0)] {
            let error = verify(&[key(0)], SUMS_TEXT, cut).unwrap_err();
            assert!(
                format!("{error:#}")
                    .contains(&format!("is {len} bytes; an RSA-4096 signature is 512")),
                "{error:#}"
            );
        }
        // Too long is the same refusal.
        let mut long = signature.clone();
        long.push(0);
        assert!(
            format!("{:#}", verify(&[key(0)], SUMS_TEXT, &long).unwrap_err())
                .contains("is 513 bytes")
        );
    }

    #[test]
    fn a_2048_bit_key_is_never_a_release_key() {
        let error = ReleaseKey::from_pem(&rsa2048().public_pem)
            .err()
            .expect("a 2048-bit key was accepted");
        assert!(
            format!("{error:#}").contains("2048 bits is refused"),
            "{error:#}"
        );
    }

    #[test]
    fn a_key_that_is_not_rsa_is_refused() {
        // A throwaway P-256 SubjectPublicKeyInfo.
        let p256 = "-----BEGIN PUBLIC KEY-----
MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEvvt8OveWqXVJfBlxlAfS81kURCmL
pe+PfzgrMJRxmYHuD/4XPhJpl2hS9wpitSWsQkTB9br+on7lFHAjPw+Mqw==
-----END PUBLIC KEY-----
";
        let error = ReleaseKey::from_pem(p256)
            .err()
            .expect("an EC key was accepted");
        assert!(
            format!("{error:#}").contains("must be an RSA public key"),
            "{error:#}"
        );
    }

    #[test]
    fn pinned_keys_are_the_repository_files() {
        assert!(!RELEASE_KEYS.is_empty());
        let mut sh_block = String::new();
        for (file, pem) in RELEASE_KEYS {
            assert_eq!(
                *pem,
                repo_file(file),
                "the key compiled into veles differs from {file}"
            );
            ReleaseKey::from_pem(pem).unwrap();
            sh_block.push_str(pem);
        }
        // install.sh carries the same PEM text in its key block.
        let sh = repo_file("scripts/install/install.sh");
        let block = sh
            .split_once("cat <<'VELES_RELEASE_KEYS'\n")
            .and_then(|(_, rest)| rest.split_once("VELES_RELEASE_KEYS\n"))
            .map(|(block, _)| block)
            .expect("install.sh has no VELES_RELEASE_KEYS block");
        assert_eq!(block, sh_block, "install.sh's release keys differ");
        // ...and the fingerprint it prints for a check by hand is the
        // newest key's.
        let (_, newest) = RELEASE_KEYS.last().unwrap();
        let newest = ReleaseKey::from_pem(newest).unwrap();
        assert!(
            sh.contains(&format!(
                "RELEASE_KEY_SHA256={}\n",
                crate::sha256(newest.spki())
            )),
            "install.sh's RELEASE_KEY_SHA256 is not the newest key's"
        );
        // install.ps1 carries each key's modulus and exponent (Windows
        // PowerShell 5.1 has no SubjectPublicKeyInfo import).
        let ps1 = repo_file("scripts/install/install.ps1");
        let field = |name: &str| -> Vec<String> {
            ps1.split(&format!("{name} = '"))
                .skip(1)
                .map(|rest| rest.split_once('\'').unwrap().0.to_owned())
                .collect()
        };
        let (moduli, exponents) = (field("Modulus"), field("Exponent"));
        assert_eq!(moduli.len(), RELEASE_KEYS.len(), "install.ps1 key count");
        assert_eq!(exponents.len(), RELEASE_KEYS.len(), "install.ps1 key count");
        let b64 = base64::engine::general_purpose::STANDARD;
        for (i, (_, pem)) in RELEASE_KEYS.iter().enumerate() {
            let key = ReleaseKey::from_pem(pem).unwrap();
            let public = aws_lc_rs::rsa::PublicKey::from_der(key.spki()).unwrap();
            assert_eq!(
                moduli[i],
                b64.encode(public.modulus().big_endian_without_leading_zero()),
                "install.ps1's modulus {i} differs"
            );
            assert_eq!(
                exponents[i],
                b64.encode(public.exponent().big_endian_without_leading_zero()),
                "install.ps1's exponent {i} differs"
            );
        }
    }

    #[test]
    fn the_shipped_verifiers_name_no_keyless_tooling() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files: Vec<(String, String)> = std::fs::read_dir(root.join("src"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
            .map(|path| {
                (
                    path.display().to_string(),
                    std::fs::read_to_string(&path).unwrap(),
                )
            })
            .collect();
        assert!(files.len() > 10, "the source scan found no sources");
        for file in [
            "scripts/install/install.sh",
            "scripts/install/install.ps1",
            ".github/workflows/release.yml",
        ] {
            files.push((file.into(), repo_file(file)));
        }
        // Spelled apart so this file does not trip its own scan.
        let banned = [["cos", "ign"].concat(), ["sig", "store"].concat()];
        for (name, text) in files {
            // The one sentence that names the old scheme, to refuse it.
            let lower = text.replace(NO_SIGNATURE, "").to_lowercase();
            for word in &banned {
                assert!(!lower.contains(word.as_str()), "{name} still names {word}");
            }
        }
    }

    #[test]
    fn sums_are_parsed_strictly() {
        let sums = Sums::parse(SUMS_TEXT).unwrap();
        assert_eq!(
            sums.hash_of("release-manifest.json").unwrap(),
            "1111111111111111111111111111111111111111111111111111111111111111"
        );
        let error = sums
            .hash_of("veles-1.0.0-abcdef1-linux-aarch64.tar.zst")
            .unwrap_err();
        assert!(format!("{error:#}").contains("is not listed"), "{error:#}");
        for bad in [
            &b"1111111111111111111111111111111111111111111111111111111111111111  a\n1111111111111111111111111111111111111111111111111111111111111111  a\n"[..],
            b"111  a\n",
            b"1111111111111111111111111111111111111111111111111111111111111111 a\n",
            b"AAAA111111111111111111111111111111111111111111111111111111111111  a\n",
            b"1111111111111111111111111111111111111111111111111111111111111111  ../a\n",
        ] {
            assert!(Sums::parse(bad).is_err(), "{}", String::from_utf8_lossy(bad));
        }
    }

    #[test]
    fn a_file_whose_hash_differs_or_that_is_unlisted_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("archive");
        std::fs::write(&path, b"archive bytes").unwrap();
        let good = crate::sha256(b"archive bytes");
        let sums = Sums::parse(format!("{good}  archive\n").as_bytes()).unwrap();
        assert_eq!(sums.check_file("archive", &path).unwrap(), good);
        std::fs::write(&path, b"archive bytez").unwrap();
        let error = sums.check_file("archive", &path).unwrap_err();
        assert!(
            format!("{error:#}").contains("bytes differ from the signed SHA256SUMS"),
            "{error:#}"
        );
        let error = sums.check_file("other", &path).unwrap_err();
        assert!(format!("{error:#}").contains("is not listed"), "{error:#}");
    }
}
