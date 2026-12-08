//! RSA-4096 for the vault (PLAN-pq.md D1, D4): the keys, their public
//! forms, PSS signatures and age's `ssh-rsa` recipient stanza, all over
//! AWS-LC (`aws-lc-rs`).
//!
//! The vault needs four things from RSA, and every one of them is here:
//!
//! - **Key files.** A private key is PKCS#8 in a PEM file, the form
//!   `openssl genpkey` writes and stock `age -d -i` reads.
//! - **Public forms.** An encryption key travels as the OpenSSH public
//!   key line (`ssh-rsa AAAA…`, what `age -r`/`-R` take); a signing key
//!   as `rsa4096:<base64url of the RFC 8017 DER>`, the same form as a
//!   ticket signer's key in config (`ticket.rs`). Every parse refuses a
//!   key whose modulus is not 4096 bits or whose exponent is not 65537,
//!   and says which.
//! - **Signatures.** RSASSA-PSS with SHA-512. A signature is exactly the
//!   modulus long; any other length is refused before verifying.
//! - **age's `ssh-rsa` stanza**, written and read here rather than by
//!   age's own `ssh` feature, which brings the RustCrypto `rsa` crate
//!   and its open timing advisory (RUSTSEC-2023-0071). The stanza is
//!   `-> ssh-rsa <tag>` where the tag is the first four bytes of SHA-256
//!   over the key's SSH wire encoding (unpadded base64), and its body
//!   the file key under RSA-OAEP (SHA-256, MGF1-SHA-256, label
//!   `age-encryption.org/v1/ssh-rsa`). That is what age's reference
//!   implementations write, so a value opens by hand with
//!   `age -d -i identity.pem`.
//!
//! Generating a key takes seconds on a laptop and longer on a phone;
//! whoever calls [`generate_pkcs8`] says so in the log first.

use anyhow::{bail, Context, Result};
use aws_lc_rs::encoding::AsDer as _;
use aws_lc_rs::signature::KeyPair as _;
use base64::Engine as _;
use std::collections::HashSet;

/// Its name, as messages print it.
pub const NAME: &str = "RSA-4096";
/// The modulus, in bits and in bytes; a signature and an OAEP block are
/// exactly the modulus long.
pub const MODULUS_BITS: usize = 4096;
pub const MODULUS_BYTES: usize = MODULUS_BITS / 8;
/// The one public exponent taken.
pub const EXPONENT: u32 = 65537;
/// A signing key's public form starts with this tag (D1: every public
/// key names its algorithm).
pub const TAGGED_PREFIX: &str = "rsa4096:";
/// An encryption key's public form: the OpenSSH key type.
pub const SSH_KEY_TYPE: &str = "ssh-rsa";
/// age's recipient stanza for an RSA key, and the OAEP label it uses.
pub const AGE_STANZA_TAG: &str = "ssh-rsa";
const AGE_OAEP_LABEL: &[u8] = b"age-encryption.org/v1/ssh-rsa";
/// age's file key length.
const FILE_KEY_BYTES: usize = 16;
/// The PEM label of a PKCS#8 private key. Spelled apart from the PEM
/// markers so no source line looks like a key (the public export's
/// credential scan matches the whole marker).
const PEM_LABEL: &str = "PRIVATE KEY";

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

fn b64url() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
}

/// Standard base64 that takes the padding or leaves it: an OpenSSH line
/// has it, a hand-trimmed copy may not.
fn b64_lenient() -> base64::engine::GeneralPurpose {
    base64::engine::GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        base64::engine::GeneralPurposeConfig::new()
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
    )
}

// ─────────────────────────────────────────────────────────────────
// Size checks
// ─────────────────────────────────────────────────────────────────

/// Bits in a big-endian unsigned integer.
fn bit_len(be: &[u8]) -> usize {
    let be = strip_zeros(be);
    match be.first() {
        None => 0,
        Some(&top) => (be.len() - 1) * 8 + (8 - top.leading_zeros() as usize),
    }
}

fn strip_zeros(be: &[u8]) -> &[u8] {
    let start = be.iter().position(|&b| b != 0).unwrap_or(be.len());
    &be[start..]
}

/// Refuse a key that is not RSA-4096 with exponent 65537, saying which.
fn check_components(n: &[u8], e: &[u8]) -> Result<()> {
    let bits = bit_len(n);
    if bits != MODULUS_BITS {
        bail!("an RSA key of {bits} bits, and the vault takes {NAME} only");
    }
    let e = strip_zeros(e);
    if e != &EXPONENT.to_be_bytes()[1..] {
        let shown = if e.len() <= 8 {
            let mut v = [0u8; 8];
            v[8 - e.len()..].copy_from_slice(e);
            u64::from_be_bytes(v).to_string()
        } else {
            format!("of {} bits", bit_len(e))
        };
        bail!("an RSA key with public exponent {shown}, and the vault takes {EXPONENT} only");
    }
    Ok(())
}

// ─────────────────────────────────────────────────────────────────
// Public keys
// ─────────────────────────────────────────────────────────────────

/// An RSA-4096 public key with exponent 65537 — checked on every way in.
#[derive(Clone, PartialEq, Eq)]
pub struct PublicKey {
    /// RFC 8017 `RSAPublicKey`, DER.
    der: Vec<u8>,
    /// Modulus and exponent, big-endian, no leading zeros.
    n: Vec<u8>,
    e: Vec<u8>,
}

impl std::fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PublicKey({})", self.ssh_tag_b64())
    }
}

impl PublicKey {
    /// From DER: RFC 8017 `RSAPublicKey` or RFC 5280
    /// `SubjectPublicKeyInfo`.
    pub fn from_der(der: &[u8]) -> Result<Self> {
        let key = aws_lc_rs::rsa::PublicKey::from_der(der)
            .map_err(|_| anyhow::anyhow!("not an RSA public key"))?;
        let n = key.modulus().big_endian_without_leading_zero().to_vec();
        let e = key.exponent().big_endian_without_leading_zero().to_vec();
        check_components(&n, &e)?;
        Ok(Self {
            der: key.as_ref().to_vec(),
            n,
            e,
        })
    }

    /// From modulus and exponent (big-endian).
    fn from_components(n: &[u8], e: &[u8]) -> Result<Self> {
        check_components(n, e)?;
        let spki = aws_lc_rs::rsa::PublicKeyComponents {
            n: strip_zeros(n),
            e: strip_zeros(e),
        }
        .as_der()
        .map_err(|_| anyhow::anyhow!("not an RSA public key"))?;
        Self::from_der(spki.as_ref())
    }

    /// From the OpenSSH public key line: `ssh-rsa <base64>[ comment]`.
    pub fn from_ssh(line: &str) -> Result<Self> {
        let mut parts = line.split_whitespace();
        let kind = parts.next().unwrap_or("");
        if kind != SSH_KEY_TYPE {
            bail!("not an {SSH_KEY_TYPE} public key line");
        }
        let blob = b64_lenient()
            .decode(parts.next().unwrap_or("").as_bytes())
            .context("the ssh-rsa key is not base64")?;
        let (n, e) = parse_ssh_wire(&blob)?;
        let key = Self::from_components(&n, &e)?;
        // The canonical encoding only: one key, one string, so a row's
        // bytes and a fingerprint cannot vary with how a key was written.
        if key.ssh_wire() != blob {
            bail!("the ssh-rsa key is not in its canonical encoding");
        }
        Ok(key)
    }

    /// From `rsa4096:<base64url of the RFC 8017 DER>`.
    pub fn from_tagged(s: &str) -> Result<Self> {
        let b = s
            .trim()
            .strip_prefix(TAGGED_PREFIX)
            .with_context(|| format!("the key must start with {TAGGED_PREFIX}"))?;
        let der = b64url()
            .decode(b.as_bytes())
            .context("the key is not base64url")?;
        let key = Self::from_der(&der)?;
        if key.der != der {
            bail!("the {TAGGED_PREFIX} key is not in its canonical encoding");
        }
        Ok(key)
    }

    /// RFC 8017 DER.
    pub fn der(&self) -> &[u8] {
        &self.der
    }

    /// The SSH wire encoding (RFC 4253 §6.6): string "ssh-rsa", mpint e,
    /// mpint n. What the OpenSSH line carries and age's stanza tag hashes.
    pub fn ssh_wire(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(16 + self.n.len() + self.e.len());
        put_string(&mut out, SSH_KEY_TYPE.as_bytes());
        put_mpint(&mut out, &self.e);
        put_mpint(&mut out, &self.n);
        out
    }

    /// The OpenSSH public key line, no comment: what a member row's
    /// `recipient` holds and what `age -r` takes.
    pub fn to_ssh(&self) -> String {
        format!("{SSH_KEY_TYPE} {}", b64().encode(self.ssh_wire()))
    }

    /// `rsa4096:<base64url of the RFC 8017 DER>`: what a member row's
    /// `sign_pk` holds.
    pub fn to_tagged(&self) -> String {
        format!("{TAGGED_PREFIX}{}", b64url().encode(&self.der))
    }

    /// age's stanza argument: the first four bytes of SHA-256 over the
    /// SSH wire encoding.
    fn ssh_tag(&self) -> [u8; 4] {
        use sha2::Digest as _;
        let d = sha2::Sha256::digest(self.ssh_wire());
        [d[0], d[1], d[2], d[3]]
    }

    fn ssh_tag_b64(&self) -> String {
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(self.ssh_tag())
    }

    /// Does `sig` sign `msg` under this key (PSS, SHA-512)? A signature
    /// of any length but the modulus's is refused before verifying.
    pub fn verify(&self, msg: &[u8], sig: &[u8]) -> bool {
        if sig.len() != MODULUS_BYTES {
            return false;
        }
        aws_lc_rs::signature::UnparsedPublicKey::new(
            &aws_lc_rs::signature::RSA_PSS_2048_8192_SHA512,
            &self.der,
        )
        .verify(msg, sig)
        .is_ok()
    }

    /// RSA-OAEP (SHA-256, MGF1-SHA-256) of `plaintext` under `label`.
    fn oaep_encrypt(&self, plaintext: &[u8], label: &[u8]) -> Result<Vec<u8>> {
        let spki = self.as_spki().context("the RSA key does not encode")?;
        let public = aws_lc_rs::rsa::PublicEncryptingKey::from_der(&spki)
            .map_err(|_| anyhow::anyhow!("not an RSA public key"))?;
        let oaep = aws_lc_rs::rsa::OaepPublicEncryptingKey::new(public)
            .map_err(|_| anyhow::anyhow!("not an RSA public key"))?;
        let mut out = vec![0u8; oaep.ciphertext_size()];
        let n = oaep
            .encrypt(
                &aws_lc_rs::rsa::OAEP_SHA256_MGF1SHA256,
                plaintext,
                &mut out,
                Some(label),
            )
            .map_err(|_| anyhow::anyhow!("RSA-OAEP encryption failed"))?
            .len();
        out.truncate(n);
        Ok(out)
    }

    fn as_spki(&self) -> Result<Vec<u8>> {
        let key = aws_lc_rs::rsa::PublicKey::from_der(&self.der)
            .map_err(|_| anyhow::anyhow!("not an RSA public key"))?;
        Ok(key
            .as_der()
            .map_err(|_| anyhow::anyhow!("not an RSA public key"))?
            .as_ref()
            .to_vec())
    }
}

fn put_string(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&(b.len() as u32).to_be_bytes());
    out.extend_from_slice(b);
}

/// An SSH mpint of an unsigned big-endian integer: a leading zero byte
/// when the top bit is set, so it does not read as negative.
fn put_mpint(out: &mut Vec<u8>, be: &[u8]) {
    let be = strip_zeros(be);
    if be.first().is_some_and(|b| b & 0x80 != 0) {
        out.extend_from_slice(&((be.len() + 1) as u32).to_be_bytes());
        out.push(0);
    } else {
        out.extend_from_slice(&(be.len() as u32).to_be_bytes());
    }
    out.extend_from_slice(be);
}

/// `(n, e)` from an `ssh-rsa` wire blob.
fn parse_ssh_wire(blob: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    fn take<'a>(b: &mut &'a [u8]) -> Result<&'a [u8]> {
        if b.len() < 4 {
            bail!("the ssh-rsa key is cut short");
        }
        let len = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize;
        let rest = &b[4..];
        if rest.len() < len {
            bail!("the ssh-rsa key is cut short");
        }
        let (v, tail) = rest.split_at(len);
        *b = tail;
        Ok(v)
    }
    fn mpint(v: &[u8]) -> Result<Vec<u8>> {
        if v.first().is_some_and(|b| b & 0x80 != 0) {
            bail!("the ssh-rsa key holds a negative number");
        }
        Ok(strip_zeros(v).to_vec())
    }
    let mut b = blob;
    if take(&mut b)? != SSH_KEY_TYPE.as_bytes() {
        bail!("not an {SSH_KEY_TYPE} key");
    }
    let e = mpint(take(&mut b)?)?;
    let n = mpint(take(&mut b)?)?;
    if !b.is_empty() {
        bail!("the ssh-rsa key has bytes after its modulus");
    }
    Ok((n, e))
}

// ─────────────────────────────────────────────────────────────────
// Private keys
// ─────────────────────────────────────────────────────────────────

/// AWS-LC's RSA key pair, freed inside this crate (pitfall 396).
///
/// The gateway binary, the signer and the modules get veles-core through
/// the runtime dylib, and that library does not export AWS-LC's C
/// symbols: aws-lc-sys names its static library from its build script,
/// so rustc does not know that code inlined into another crate may call
/// into it. A value's drop glue is made in whichever crate drops the
/// value, and an optimised build inlines the key's own `Drop` there:
/// `veles` then failed to link on `EVP_PKEY_free` (the first release
/// build of 0.3.1; a debug build links). So the pair sits in a
/// `ManuallyDrop`, which has no glue, and the one `drop` that frees it
/// is compiled here and never inlined. Whatever owns an AWS-LC object
/// for longer than one function owns it through this.
pub(crate) struct HeldPair(std::mem::ManuallyDrop<aws_lc_rs::rsa::KeyPair>);

impl HeldPair {
    pub(crate) fn new(pair: aws_lc_rs::rsa::KeyPair) -> Self {
        Self(std::mem::ManuallyDrop::new(pair))
    }
}

impl std::ops::Deref for HeldPair {
    type Target = aws_lc_rs::rsa::KeyPair;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for HeldPair {
    #[inline(never)]
    fn drop(&mut self) {
        // SAFETY: the field is dropped here and nowhere else, and `self`
        // is not used afterwards.
        unsafe { std::mem::ManuallyDrop::drop(&mut self.0) }
    }
}

/// An RSA-4096 private key: it signs, it opens what was encrypted to it.
pub struct PrivateKey {
    pair: HeldPair,
    // The PKCS#8 bytes, for a decrypting key made at each use: aws-lc's
    // `PrivateDecryptingKey` is not `Send`, and a vault crosses threads
    // (`spawn_blocking` in the gateway and fleet_ops; `vault::VAULT_IS_SEND`
    // holds that).
    pkcs8: Vec<u8>,
    public: PublicKey,
}

impl std::fmt::Debug for PrivateKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrivateKey")
            .field("public", &self.public)
            .finish_non_exhaustive()
    }
}

impl PrivateKey {
    pub fn from_pkcs8(pkcs8: &[u8]) -> Result<Self> {
        let pair = aws_lc_rs::rsa::KeyPair::from_pkcs8(pkcs8)
            .map_err(|_| anyhow::anyhow!("not an RSA private key (PKCS#8)"))?;
        aws_lc_rs::rsa::PrivateDecryptingKey::from_pkcs8(pkcs8)
            .map_err(|_| anyhow::anyhow!("not an RSA private key (PKCS#8)"))?;
        let public = PublicKey::from_der(pair.public_key().as_ref())?;
        Ok(Self {
            pair: HeldPair::new(pair),
            pkcs8: pkcs8.to_vec(),
            public,
        })
    }

    /// From a PKCS#8 PEM file's text.
    pub fn from_pem(text: &str) -> Result<Self> {
        Self::from_pkcs8(&pem_decode(text)?)
    }

    pub fn public(&self) -> &PublicKey {
        &self.public
    }

    /// RSASSA-PSS, SHA-512: [`MODULUS_BYTES`] bytes.
    pub fn sign(&self, msg: &[u8]) -> Result<Vec<u8>> {
        let mut sig = vec![0u8; self.pair.public_modulus_len()];
        self.pair
            .sign(
                &aws_lc_rs::signature::RSA_PSS_SHA512,
                &aws_lc_rs::rand::SystemRandom::new(),
                msg,
                &mut sig,
            )
            .map_err(|_| anyhow::anyhow!("signing failed"))?;
        Ok(sig)
    }

    /// RSA-OAEP (SHA-256, MGF1-SHA-256) decryption under `label`.
    fn oaep_decrypt(&self, ciphertext: &[u8], label: &[u8]) -> Result<Vec<u8>> {
        let oaep = aws_lc_rs::rsa::OaepPrivateDecryptingKey::new(
            aws_lc_rs::rsa::PrivateDecryptingKey::from_pkcs8(&self.pkcs8)
                .map_err(|_| anyhow::anyhow!("not an RSA private key (PKCS#8)"))?,
        )
        .map_err(|_| anyhow::anyhow!("not an RSA private key"))?;
        let mut out = vec![0u8; oaep.min_output_size()];
        let n = oaep
            .decrypt(
                &aws_lc_rs::rsa::OAEP_SHA256_MGF1SHA256,
                ciphertext,
                &mut out,
                Some(label),
            )
            .map_err(|_| anyhow::anyhow!("RSA-OAEP decryption failed"))?
            .len();
        out.truncate(n);
        Ok(out)
    }
}

/// A PKCS#8 private key as PEM, the whole file: nothing before the
/// first marker, because age reads a file as a PEM key only when it
/// starts with one.
pub fn pem_encode(pkcs8: &[u8]) -> String {
    let body = b64().encode(pkcs8);
    let mut out = format!("-----BEGIN {PEM_LABEL}-----\n");
    for chunk in body.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push('\n');
    }
    out.push_str(&format!("-----END {PEM_LABEL}-----\n"));
    out
}

/// The DER inside a PKCS#8 PEM block.
pub fn pem_decode(text: &str) -> Result<Vec<u8>> {
    let begin = format!("-----BEGIN {PEM_LABEL}-----");
    let end = format!("-----END {PEM_LABEL}-----");
    let start = text
        .find(&begin)
        .with_context(|| format!("no {begin} block"))?;
    let rest = &text[start + begin.len()..];
    let stop = rest.find(&end).with_context(|| format!("no {end} line"))?;
    let body: String = rest[..stop].split_whitespace().collect();
    b64()
        .decode(body.as_bytes())
        .context("the PEM body is not base64")
}

// ─────────────────────────────────────────────────────────────────
// Generation, and the keys tests share
// ─────────────────────────────────────────────────────────────────

/// A fresh RSA-4096 key, PKCS#8. Seconds on a laptop, longer on a
/// phone: the caller logs that first.
///
/// In this crate's own tests, keys come from [`test_pkcs8`] by a
/// per-thread index instead (libtest runs each test on its own thread,
/// so the nodes of one test get different keys), unless the test asked
/// for real ones ([`real_keys_on_this_thread`]).
pub fn generate_pkcs8() -> Result<Vec<u8>> {
    #[cfg(test)]
    if !REAL_KEYS.with(|r| r.get()) {
        let i = NEXT_TEST_KEY.with(|n| {
            let i = n.get();
            n.set(i + 1);
            i
        });
        return Ok(test_pkcs8(i));
    }
    generate_real()
}

fn generate_real() -> Result<Vec<u8>> {
    let pair = aws_lc_rs::rsa::KeyPair::generate(aws_lc_rs::rsa::KeySize::Rsa4096)
        .map_err(|_| anyhow::anyhow!("{NAME} key generation failed"))?;
    let der = pair
        .as_der()
        .map_err(|_| anyhow::anyhow!("{NAME} key generation produced an unwritable key"))?;
    Ok(der.as_ref().to_vec())
}

#[cfg(test)]
thread_local! {
    static NEXT_TEST_KEY: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static REAL_KEYS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The rest of this test thread generates real keys.
#[cfg(test)]
pub(crate) fn real_keys_on_this_thread() {
    REAL_KEYS.with(|r| r.set(true));
}

/// How many distinct test keys there are; index `i` is key `i % POOL`.
const POOL: usize = 24;

/// Keys for tests, made once per test process and handed out by index:
/// key `i` is the same key every time, and keys of different indices
/// differ (below [`POOL`]). Each is an ordinary freshly generated key,
/// shared within the process, made on first use (an RSA-4096 key takes
/// seconds in a debug build, and the vault's tests need nodes by the
/// dozen). Other crates' tests reach it through
/// `vault::test_seed_keys`; nothing outside tests calls either.
#[doc(hidden)]
pub fn test_pkcs8(i: usize) -> Vec<u8> {
    static KEYS: [std::sync::OnceLock<Vec<u8>>; POOL] =
        [const { std::sync::OnceLock::new() }; POOL];
    KEYS[i % POOL]
        .get_or_init(|| generate_real().expect("a test key"))
        .clone()
}

// ─────────────────────────────────────────────────────────────────
// age's ssh-rsa stanza
// ─────────────────────────────────────────────────────────────────

/// An RSA-4096 public key as an age recipient.
pub struct AgeRecipient<'a>(pub &'a PublicKey);

impl age::Recipient for AgeRecipient<'_> {
    fn wrap_file_key(
        &self,
        file_key: &age_core::format::FileKey,
    ) -> std::result::Result<(Vec<age_core::format::Stanza>, HashSet<String>), age::EncryptError>
    {
        use age::secrecy::ExposeSecret as _;
        let body = self
            .0
            .oaep_encrypt(file_key.expose_secret(), AGE_OAEP_LABEL)
            .map_err(|e| age::EncryptError::Io(std::io::Error::other(format!("{e:#}"))))?;
        Ok((
            vec![age_core::format::Stanza {
                tag: AGE_STANZA_TAG.to_string(),
                args: vec![self.0.ssh_tag_b64()],
                body,
            }],
            HashSet::new(),
        ))
    }
}

/// An RSA-4096 private key as an age identity.
pub struct AgeIdentity<'a>(pub &'a PrivateKey);

impl age::Identity for AgeIdentity<'_> {
    fn unwrap_stanza(
        &self,
        stanza: &age_core::format::Stanza,
    ) -> Option<std::result::Result<age_core::format::FileKey, age::DecryptError>> {
        if stanza.tag != AGE_STANZA_TAG {
            return None;
        }
        // Not this key's stanza: another recipient's.
        let [arg] = stanza.args.as_slice() else {
            return None;
        };
        let tag = base64::engine::general_purpose::STANDARD_NO_PAD
            .decode(arg.as_bytes())
            .ok()?;
        if tag != self.0.public.ssh_tag() {
            return None;
        }
        // The tag is this key's: from here a failure is an error, as in
        // age's own implementations (a 32-bit tag collision is not
        // expected).
        if stanza.body.len() != MODULUS_BYTES {
            return Some(Err(age::DecryptError::InvalidHeader));
        }
        let Ok(mut pt) = self.0.oaep_decrypt(&stanza.body, AGE_OAEP_LABEL) else {
            return Some(Err(age::DecryptError::DecryptionFailed));
        };
        let out = age_core::format::FileKey::try_init_with_mut(|k| {
            if pt.len() == FILE_KEY_BYTES {
                k.copy_from_slice(&pt);
                Ok(())
            } else {
                Err(age::DecryptError::DecryptionFailed)
            }
        });
        pt.fill(0);
        std::hint::black_box(&pt);
        Some(out)
    }
}

/// `value` as one armored age file, encrypted to every key in `to`.
pub fn age_encrypt(value: &[u8], to: &[PublicKey]) -> Result<String> {
    use std::io::Write as _;
    if to.is_empty() {
        bail!("no recipients to encrypt to");
    }
    let recipients: Vec<AgeRecipient> = to.iter().map(AgeRecipient).collect();
    let enc = age::Encryptor::with_recipients(recipients.iter().map(|r| r as &dyn age::Recipient))
        .map_err(|e| anyhow::anyhow!("encrypt: {e}"))?;
    let mut out = Vec::new();
    let armor = age::armor::ArmoredWriter::wrap_output(&mut out, age::armor::Format::AsciiArmor)?;
    let mut w = enc.wrap_output(armor)?;
    w.write_all(value)?;
    w.finish()?.finish()?;
    String::from_utf8(out).context("armored output is not UTF-8")
}

/// Open an age file (armored or binary) with `key`.
pub fn age_decrypt(key: &PrivateKey, cipher: &[u8]) -> Result<Vec<u8>> {
    age::decrypt(&AgeIdentity(key), cipher).map_err(|e| anyhow::anyhow!("decrypt: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(i: usize) -> PrivateKey {
        PrivateKey::from_pkcs8(&test_pkcs8(i)).unwrap()
    }

    #[test]
    fn the_public_forms_round_trip_and_are_canonical() {
        let k = key(0);
        let p = k.public();
        let ssh = p.to_ssh();
        assert!(ssh.starts_with("ssh-rsa AAAAB3NzaC1yc2E"), "{ssh}");
        assert!(!ssh.contains(char::is_whitespace) || ssh.split(' ').count() == 2);
        assert_eq!(&PublicKey::from_ssh(&ssh).unwrap(), p);
        // A comment after the key is what `ssh-keygen -y` adds; it is
        // read past, and the key is the same.
        assert_eq!(
            &PublicKey::from_ssh(&format!("{ssh} someone@somewhere")).unwrap(),
            p
        );
        let tagged = p.to_tagged();
        assert!(tagged.starts_with("rsa4096:"), "{tagged}");
        assert_eq!(&PublicKey::from_tagged(&tagged).unwrap(), p);
        // The wire: string "ssh-rsa", mpint 65537, mpint n with its
        // leading zero (the top bit of a 4096-bit modulus is set).
        let w = p.ssh_wire();
        assert_eq!(&w[..11], b"\0\0\0\x07ssh-rsa");
        assert_eq!(&w[11..18], b"\0\0\0\x03\x01\x00\x01");
        assert_eq!(&w[18..23], b"\0\0\x02\x01\0");
        assert_eq!(w.len(), 23 + 512);
        // The same encoding as a ticket signer's key in config.
        assert_eq!(
            tagged,
            format!(
                "rsa4096:{}",
                b64url().encode(
                    aws_lc_rs::rsa::KeyPair::from_pkcs8(&test_pkcs8(0))
                        .unwrap()
                        .public_key()
                        .as_ref()
                )
            )
        );
    }

    /// Every way a key comes in checks its size and exponent, and the
    /// refusal says which.
    #[test]
    fn a_key_that_is_not_rsa_4096_with_exponent_65537_is_refused_and_named() {
        let p = key(0).public().clone();
        // 4095 bits: the top bit cleared, the next one set.
        let mut short = p.n.clone();
        short[0] = (short[0] & 0x7f) | 0x40;
        let spki = aws_lc_rs::rsa::PublicKeyComponents {
            n: short.as_slice(),
            e: p.e.as_slice(),
        }
        .as_der()
        .unwrap();
        let e = format!("{:#}", PublicKey::from_der(spki.as_ref()).unwrap_err());
        assert!(e.contains("4095 bits") && e.contains("RSA-4096"), "{e}");
        let der8017 = aws_lc_rs::rsa::PublicKey::from_der(spki.as_ref())
            .unwrap()
            .as_ref()
            .to_vec();
        let e = format!(
            "{:#}",
            PublicKey::from_tagged(&format!("rsa4096:{}", b64url().encode(&der8017))).unwrap_err()
        );
        assert!(e.contains("4095 bits"), "{e}");
        let mut wire = Vec::new();
        put_string(&mut wire, b"ssh-rsa");
        put_mpint(&mut wire, &p.e);
        put_mpint(&mut wire, &short);
        let e = format!(
            "{:#}",
            PublicKey::from_ssh(&format!("ssh-rsa {}", b64().encode(&wire))).unwrap_err()
        );
        assert!(e.contains("4095 bits"), "{e}");
        // Exponent 3 on a 4096-bit modulus.
        let mut wire = Vec::new();
        put_string(&mut wire, b"ssh-rsa");
        put_mpint(&mut wire, &[3]);
        put_mpint(&mut wire, &p.n);
        let e = format!(
            "{:#}",
            PublicKey::from_ssh(&format!("ssh-rsa {}", b64().encode(&wire))).unwrap_err()
        );
        assert!(e.contains("exponent 3") && e.contains("65537"), "{e}");
        let spki = aws_lc_rs::rsa::PublicKeyComponents {
            n: p.n.as_slice(),
            e: &[3u8][..],
        }
        .as_der()
        .unwrap();
        let e = format!("{:#}", PublicKey::from_der(spki.as_ref()).unwrap_err());
        assert!(e.contains("exponent 3"), "{e}");
        // A 2048-bit key, made for this test.
        let small = aws_lc_rs::rsa::KeyPair::generate(aws_lc_rs::rsa::KeySize::Rsa2048).unwrap();
        let e = format!(
            "{:#}",
            PrivateKey::from_pkcs8(small.as_der().unwrap().as_ref()).unwrap_err()
        );
        assert!(e.contains("2048 bits"), "{e}");
        // Not an ssh-rsa line at all.
        assert!(PublicKey::from_ssh("ssh-dss AAAA").is_err());
        assert!(PublicKey::from_tagged("rsa2048:AAAA").is_err());
    }

    #[test]
    fn a_signature_verifies_and_one_of_another_length_is_refused_first() {
        let k = key(0);
        let sig = k.sign(b"message").unwrap();
        assert_eq!(sig.len(), 512);
        assert!(k.public().verify(b"message", &sig));
        assert!(!k.public().verify(b"other", &sig));
        assert!(!key(1).public().verify(b"message", &sig));
        assert!(!k.public().verify(b"message", &sig[..511]));
        let mut long = sig.clone();
        long.push(0);
        assert!(!k.public().verify(b"message", &long));
    }

    #[test]
    fn a_value_round_trips_through_ages_ssh_rsa_stanza() {
        let (a, b, c) = (key(0), key(1), key(2));
        let armored = age_encrypt(b"the value", &[a.public().clone(), b.public().clone()]).unwrap();
        assert!(armored.starts_with("-----BEGIN AGE ENCRYPTED FILE-----"));
        assert_eq!(age_decrypt(&a, armored.as_bytes()).unwrap(), b"the value");
        assert_eq!(age_decrypt(&b, armored.as_bytes()).unwrap(), b"the value");
        assert!(age_decrypt(&c, armored.as_bytes()).is_err());
        // The header as age writes it: one `-> ssh-rsa <tag>` stanza per
        // recipient, the tag being this key's.
        let raw = age::armor::ArmoredReader::new(armored.as_bytes());
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut { raw }, &mut bytes).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        let stanza = format!("-> ssh-rsa {}\n", a.public().ssh_tag_b64());
        assert!(text.contains(&stanza), "{text}");
        assert_eq!(a.public().ssh_tag_b64().len(), 6);
    }

    #[test]
    fn pem_round_trips_and_starts_the_file() {
        let pkcs8 = test_pkcs8(0);
        let pem = pem_encode(&pkcs8);
        assert!(
            pem.starts_with(&format!("-----BEGIN {PEM_LABEL}-----\n")),
            "{pem}"
        );
        assert!(pem.lines().all(|l| l.len() <= 64));
        assert_eq!(pem_decode(&pem).unwrap(), pkcs8);
        assert!(PrivateKey::from_pem(&pem).is_ok());
    }

    /// What stock age 1.3.2 wrote to a committed test key opens here,
    /// and our `ssh-rsa` line for that key is the one OpenSSH printed
    /// (tests/fixtures/vault-age-interop/README.md).
    #[test]
    fn a_file_stock_age_wrote_opens_here() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/vault-age-interop");
        let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap();
        let k = PrivateKey::from_pem(&read("key.pem")).unwrap();
        assert_eq!(k.public().to_ssh(), read("key.pub").trim());
        assert_eq!(
            &PublicKey::from_ssh(read("key.pub").trim()).unwrap(),
            k.public()
        );
        let value = age_decrypt(&k, read("from-stock-age.age").as_bytes()).unwrap();
        assert_eq!(value, b"value-from-stock-age-1.3.2");
        // Another key does not open it.
        assert!(age_decrypt(&key(0), read("from-stock-age.age").as_bytes()).is_err());
    }

    /// The one test here that makes a key for real.
    #[test]
    fn a_generated_key_is_rsa_4096_with_exponent_65537() {
        real_keys_on_this_thread();
        let k = PrivateKey::from_pkcs8(&generate_pkcs8().unwrap()).unwrap();
        assert_eq!(bit_len(&k.public().n), 4096);
        assert_eq!(k.public().e, vec![1, 0, 1]);
        assert_ne!(k.public(), key(0).public());
    }
    /// Pitfall 396. A value that owns an AWS-LC object is freed by glue
    /// made in whichever crate drops it, and an optimised build inlines
    /// the object's `Drop` there. The gateway binary, the signer and the
    /// modules get this crate through the runtime dylib, which does not
    /// export AWS-LC's C symbols, so `veles` failed to link on
    /// `EVP_PKEY_free`. Only `HeldPair` may own such an object: its field
    /// has no glue and its `drop` is compiled here. A debug build never
    /// shows the fault, so this reads the sources.
    #[test]
    fn only_the_holder_owns_an_aws_lc_object() {
        use std::path::{Path, PathBuf};
        fn walk(d: &Path, out: &mut Vec<PathBuf>) {
            for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
                let p = e.path();
                let s = p.to_string_lossy();
                if s.contains("/target") || s.contains("/fixtures") || s.ends_with("/tests") {
                    continue;
                }
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push(p);
                }
            }
        }
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut files = Vec::new();
        walk(&crates, &mut files);
        assert!(files.len() > 100, "found {} files", files.len());
        // The two that may: the holder itself, and the installer's test
        // keys, which no shipped build has (release_sig.rs, `test_keys`).
        let allowed = [
            (
                "veles-core/src/rsa4096.rs",
                "pub(crate) struct HeldPair(std::mem::ManuallyDrop<aws_lc_rs::rsa::KeyPair>);",
            ),
            (
                "veles-install/src/release_sig.rs",
                "pair: aws_lc_rs::rsa::KeyPair,",
            ),
        ];
        let mut hits = Vec::new();
        for p in files {
            let s = p.to_string_lossy().replace('\\', "/");
            let text = std::fs::read_to_string(&p).unwrap_or_default();
            for (i, line) in text.lines().enumerate() {
                let l = line.trim();
                if !l.contains("aws_lc_rs::")
                    || l.starts_with("//")
                    || l.starts_with("let ")
                    || l.starts_with('"')
                {
                    continue;
                }
                // A named field (`name: Type,`) or a tuple struct's.
                let field = l
                    .trim_start_matches("pub(crate) ")
                    .trim_start_matches("pub(super) ")
                    .trim_start_matches("pub ");
                let named = field.ends_with(',')
                    && !field.contains("fn ")
                    && !field.contains('(')
                    && field.split_once(':').is_some_and(|(name, ty)| {
                        !name.is_empty()
                            && name.chars().all(|c| c.is_ascii_lowercase() || c == '_')
                            && ty.contains("aws_lc_rs::")
                    });
                let tuple = l.contains("struct ") && l.contains('(');
                if (named || tuple) && !allowed.iter().any(|(f, text)| s.ends_with(f) && l == *text)
                {
                    hits.push(format!("{s}:{}: {l}", i + 1));
                }
            }
        }
        assert!(
            hits.is_empty(),
            "an AWS-LC object owned outside rsa4096::HeldPair (pitfall 396):\n{}",
            hits.join("\n")
        );
    }
}
