//! The vault as veles wrote it before 0.3.1 (`vault.json` version 1),
//! read only, and its migration to version 2 (PLAN-pq.md P2, D7).
//!
//! Version 1 encrypted every value to age's native X25519 recipients
//! (`identity.txt`, the file `age-keygen` writes) and signed every row
//! with Ed25519 (`signing.key`, PKCS#8 in base64). This module is the
//! only code left that knows either: it verifies a version 1 file
//! exactly as 0.3.0 did (the same replay, [`vault::verified_in`], with
//! version 1's signatures) and decrypts with the node's old identity.
//! It never writes a version 1 file. It goes in the release after 0.3.1
//! (docs/issues/open-items/vault-v1-reader.md).
//!
//! ## The migration
//!
//! Per node, needing no other node, at the one place every entry point
//! opens the vault (`vault::open_dir`), under the vault's lock:
//!
//! 1. verify the version 1 file and decrypt every current value this
//!    node can read, keeping its name, its policy and the time it was
//!    written;
//! 2. make the two RSA-4096 keys and a version 2 vault whose only
//!    member is this node, holding every value;
//! 3. write `vault.json.migrating` and `signing.pem`, then
//!    `identity.pem` — the commit: `identity.pem` is what says "this
//!    directory is version 2";
//! 4. set the version 1 files aside as `<name>.bak-<stamp>` (0600, as
//!    `veles vault reidentify` does), never deleting them, and move
//!    `vault.json.migrating` into place.
//!
//! A crash before step 3 ends leaves the version 1 files untouched, and
//! the next start migrates again. A crash after it leaves a complete
//! version 2 vault whose step 4 the next start finishes. A value this
//! node cannot read stays in the set-aside `vault.json.bak-…` and the
//! report names it; a node of the old pool that could read it carries
//! it over when the pool is put back together (`Vault::adopt`).

use crate::vault::{self, NodeKeys, Policy, Vault, VaultFile};
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

/// Version 1's key files: the age X25519 identity and the Ed25519
/// signing key.
pub(crate) const IDENTITY_FILE: &str = "identity.txt";
pub(crate) const SIGNING_FILE: &str = "signing.key";
/// The version 2 file a migration writes before it commits.
const PENDING_FILE: &str = "vault.json.migrating";
const SIG_DOMAIN: &str = "veles-vault-v1";

/// Version 1's rows: Ed25519 over the `veles-vault-v1` domain, keys and
/// signatures in standard base64.
static V1: vault::Scheme = vault::Scheme {
    domain: SIG_DOMAIN,
    verify: verify_ed25519,
    keys_ok: |_, _| true,
};

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

fn verify_ed25519(sign_pk_b64: &str, msg: &[u8], sig_b64: &str) -> bool {
    use base64::Engine as _;
    let (Ok(pk), Ok(sig)) = (b64().decode(sign_pk_b64), b64().decode(sig_b64)) else {
        return false;
    };
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, pk)
        .verify(msg, &sig)
        .is_ok()
}

/// Is there anything to migrate in `dir`: version 1 keys, a migration
/// that did not finish, or a version 1 `vault.json` on a node without
/// version 2 keys? A few `stat`s; the file is read only in the last
/// case.
pub fn pending(dir: &Path) -> bool {
    dir.join(IDENTITY_FILE).exists()
        || dir.join(SIGNING_FILE).exists()
        || dir.join(PENDING_FILE).exists()
        || (!dir.join(vault::IDENTITY_FILE).exists() && file_version(dir) == Some(1))
}

/// The `version` of `dir/vault.json`, if it reads as a vault file.
fn file_version(dir: &Path) -> Option<u32> {
    #[derive(serde::Deserialize)]
    struct Head {
        #[serde(default = "one")]
        version: u32,
    }
    fn one() -> u32 {
        1
    }
    let raw = std::fs::read_to_string(dir.join(vault::VAULT_FILE)).ok()?;
    serde_json::from_str::<Head>(&raw).ok().map(|h| h.version)
}

/// This node's version 1 identity, if its file is there.
fn load_identity(dir: &Path) -> Result<Option<age::x25519::Identity>> {
    let path = dir.join(IDENTITY_FILE);
    let raw = match std::fs::read_to_string(&path) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };
    let line = raw
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("AGE-SECRET-KEY-"))
        .with_context(|| format!("{}: no AGE-SECRET-KEY line", path.display()))?;
    line.parse()
        .map(Some)
        .map_err(|e: &str| anyhow::anyhow!("{}: {e}", path.display()))
}

/// The version 1 fingerprint of this node (the one the old pool's
/// `veles vault status` showed), when both key files load.
fn old_fingerprint(dir: &Path, identity: &age::x25519::Identity) -> Option<String> {
    use base64::Engine as _;
    use ring::signature::KeyPair as _;
    let raw = std::fs::read_to_string(dir.join(SIGNING_FILE)).ok()?;
    let pkcs8 = b64().decode(raw.trim()).ok()?;
    let pair = ring::signature::Ed25519KeyPair::from_pkcs8(&pkcs8).ok()?;
    Some(vault::fingerprint(
        &identity.to_public().to_string(),
        &b64().encode(pair.public_key().as_ref()),
    ))
}

/// One value a version 1 vault held that this node can read.
pub(crate) struct OldValue {
    pub name: String,
    pub value: String,
    pub policy: Policy,
    /// When it was written.
    pub at: String,
}

/// What a version 1 vault holds for this node.
pub(crate) struct OldVault {
    /// Did it have a root (was there a vault at all)?
    pub root: bool,
    pub values: Vec<OldValue>,
    /// Current names this node cannot open.
    pub unreadable: Vec<String>,
    /// Rows the version 1 verification refused, each with why.
    pub refused: Vec<String>,
    /// The other current members, by name.
    pub others: Vec<String>,
}

/// Read `dir/vault.json` as version 1: verified as 0.3.0 verified an
/// incoming file, every current value decrypted with `identity` where
/// it can be.
pub(crate) fn read(dir: &Path, node: &str, identity: &age::x25519::Identity) -> Result<OldVault> {
    let path = dir.join(vault::VAULT_FILE);
    let file: VaultFile = match std::fs::read_to_string(&path) {
        Ok(raw) => {
            serde_json::from_str(&raw).with_context(|| format!("parse {}", path.display()))?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => VaultFile {
            version: 1,
            ..VaultFile::default()
        },
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };
    if file.version != 1 {
        bail!(
            "{} is version {} while this node's keys are from before 0.3.1 ({IDENTITY_FILE}): \
             nothing was migrated; set one of them aside by hand",
            path.display(),
            file.version
        );
    }
    let (kept, refused) = vault::verified_in(&file, &V1);
    let m = vault::membership_and_accepted(&kept.members, &V1).0;
    let mut values = Vec::new();
    let mut unreadable = Vec::new();
    for w in vault::current_writes(&kept).values() {
        if w.is_tombstone() {
            continue;
        }
        // Every encoding, newest first: the ones addressed to this node
        // and, to lose nothing, the others too (a wrong key fails fast).
        let mut encs = vault::ciphers_of(&kept, w);
        encs.sort_by_key(|e| !e.to.iter().any(|n| n == node));
        let opened = encs.iter().find_map(|e| {
            let bytes = age::decrypt(identity, e.cipher.as_bytes()).ok()?;
            String::from_utf8(bytes).ok()
        });
        match opened {
            Some(value) => values.push(OldValue {
                name: w.name.clone(),
                value,
                policy: w.policy.clone(),
                at: w.at.clone(),
            }),
            None => unreadable.push(w.name.clone()),
        }
    }
    Ok(OldVault {
        root: m.root.is_some(),
        values,
        unreadable,
        refused,
        others: m
            .current
            .iter()
            .filter(|(id, _)| id.as_str() != node)
            .map(|(_, r)| r.name.clone())
            .collect(),
    })
}

/// What one migration did: what `veles vault migrate` prints and the
/// log says once.
#[derive(Debug, Default)]
pub struct Migrated {
    /// Names now in the version 2 vault.
    pub carried: Vec<String>,
    /// Names this node could not read in the old vault.
    pub unreadable: Vec<String>,
    /// Rows the old vault's own verification refused.
    pub refused: Vec<String>,
    /// Names the new vault would not take, with why.
    pub not_stored: Vec<(String, String)>,
    /// The version 1 files, under their set-aside names.
    pub set_aside: Vec<PathBuf>,
    /// The new keys' fingerprint.
    pub fingerprint: Option<String>,
    /// The old keys' fingerprint.
    pub old_fingerprint: Option<String>,
    /// The old vault's other members.
    pub others: Vec<String>,
    /// The old key files were missing: nothing could be read.
    pub keys_missing: bool,
    /// Only finished a migration an earlier start was interrupted in.
    pub finished_earlier: bool,
}

impl Migrated {
    /// The report, one line each, never a value.
    pub fn lines(&self) -> Vec<String> {
        use crate::i18n::lookup;
        let mut out = Vec::new();
        if self.finished_earlier {
            out.push(lookup(
                "finished moving the files of a migration to version 2 that an earlier start \
                 was interrupted in",
                &[],
            ));
        } else if self.keys_missing {
            out.push(lookup(
                "the vault here is from before 0.3.1 and this node's old keys (identity.txt) \
                 are not here, so nothing in it could be read or carried; join the pool again \
                 (`veles vault join`)",
                &[],
            ));
        } else {
            out.push(lookup(
                "migrated this node's vault from before 0.3.1 to version 2: new RSA-4096 keys, \
                 fingerprint %{fp} (the old one was %{old})",
                &[
                    ("fp", self.fingerprint.clone().unwrap_or_default()),
                    (
                        "old",
                        self.old_fingerprint
                            .clone()
                            .unwrap_or_else(|| "unknown".into()),
                    ),
                ],
            ));
            out.push(lookup(
                "%{n} secret(s) carried into it: %{names}",
                &[
                    ("n", self.carried.len().to_string()),
                    ("names", list(&self.carried)),
                ],
            ));
        }
        if !self.unreadable.is_empty() {
            out.push(lookup(
                "NOT carried, because this node could not read them in the old vault: \
                 %{names}. They stay in the set-aside vault.json; a node of the old pool that \
                 can read them carries them over when the pool is put back together",
                &[("names", list(&self.unreadable))],
            ));
        }
        for r in &self.refused {
            out.push(lookup(
                "NOT carried, refused by the old vault's own verification: %{row}",
                &[("row", r.clone())],
            ));
        }
        for (n, why) in &self.not_stored {
            out.push(lookup(
                "NOT carried: %{name} (%{why})",
                &[("name", n.clone()), ("why", why.clone())],
            ));
        }
        if !self.set_aside.is_empty() {
            out.push(lookup(
                "the old files are set aside, not deleted: %{paths}",
                &[(
                    "paths",
                    self.set_aside
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", "),
                )],
            ));
        }
        if !self.others.is_empty() {
            out.push(lookup(
                "the old vault was shared with %{names}, and every node migrates on its own, \
                 so the pool must be put back together: choose the node that keeps the pool's \
                 vault; on each other node run `veles vault join --push <that node>`; on that \
                 node compare the fingerprint with `veles vault whoami` on the joining node \
                 and run `veles vault admit <node> --fingerprint <fingerprint>`; then on the \
                 joining node `veles vault apply --inbox --trust <that node's fingerprint>` \
                 adopts the pool's vault and carries over the names it lacks",
                &[("names", list(&self.others))],
            ));
        }
        if !self.finished_earlier && !self.keys_missing && !self.carried.is_empty() {
            out.push(lookup(
                "rotate the secrets the old vault held at their providers when convenient: \
                 whoever kept a copy of the old vault.json can read them the day X25519 is \
                 broken, and re-encrypting does not change that",
                &[],
            ));
        }
        out
    }
}

fn list(names: &[String]) -> String {
    if names.is_empty() {
        "none".into()
    } else {
        names.join(", ")
    }
}

/// Make the version 1 → 2 migration in `dir`, or finish one an earlier
/// start was interrupted in. `None`: nothing to migrate (a version 2
/// vault, or none). Under the vault's lock, so a gateway and a CLI
/// started together migrate once: the second finds nothing to do.
///
/// Refused while another gateway runs on this state (pitfall 397): it
/// is older than 0.3.1, or the vault would be migrated already, and it
/// reads nothing once the old files are moved.
pub fn migrate(dir: &Path, node: &str, name: &str) -> Result<Option<Migrated>> {
    migrate_unless(dir, node, name, older_gateway_running(dir))
}

/// The gateway that still runs on the state `dir` is the vault of, if
/// there is one and it is not this process. A 0.3.1 gateway writes its
/// pid before it opens anything (`run_gateway`), so the vault it finds
/// in version 1 it migrates itself; a gateway found running beside a
/// version 1 vault is therefore an older one. Only this machine's own
/// vault has a pid file to ask: a directory named by hand does not.
fn older_gateway_running(dir: &Path) -> Option<u32> {
    if dir != vault::vault_dir() {
        return None;
    }
    blocking_gateway(
        crate::lifecycle::read_pid(),
        std::process::id(),
        crate::lifecycle::is_running,
    )
}

/// `recorded` when it is another process and a gateway runs under it.
/// Not this process's own pid: a container's gateway is always pid 1,
/// and a pid file its predecessor left names the new one
/// (`lifecycle::blocks_start`).
fn blocking_gateway(recorded: Option<u32>, own: u32, running: impl Fn(u32) -> bool) -> Option<u32> {
    recorded.filter(|&pid| pid != own && running(pid))
}

fn migrate_unless(
    dir: &Path,
    node: &str,
    name: &str,
    other_gateway: Option<u32>,
) -> Result<Option<Migrated>> {
    if !dir.exists() {
        return Ok(None);
    }
    let _lock = vault::lock(dir)?;
    if !pending(dir) {
        return Ok(None);
    }
    let stamp = vault::aside_stamp();
    if dir.join(vault::IDENTITY_FILE).exists() {
        // Committed already (the version 2 keys are in place): only the
        // files are left to move.
        let set_aside = finish(dir, &stamp)?;
        return Ok(Some(Migrated {
            set_aside,
            finished_earlier: true,
            ..Default::default()
        }));
    }
    // From here on the old files move and an older veles reads nothing.
    if let Some(pid) = other_gateway {
        anyhow::bail!(
            "the vault in {} is from before 0.3.1 and a gateway is running on this state \
             (pid {pid}); it is older than 0.3.1 and would lose the vault if it were migrated \
             now. Nothing was changed: stop that gateway, then start the 0.3.1 one (it migrates \
             the vault at its start) or run `veles vault migrate`",
            dir.display()
        );
    }
    let Some(identity) = load_identity(dir)? else {
        // A version 1 vault.json without its keys: nothing in it can be

        // read here. Set it aside so this node starts afresh.
        let set_aside = finish(dir, &stamp)?;
        return Ok(Some(Migrated {
            set_aside,
            keys_missing: true,
            ..Default::default()
        }));
    };
    let old = read(dir, node, &identity)?;
    let old_fingerprint = old_fingerprint(dir, &identity);
    let (id_pkcs8, sk_pkcs8) = vault::new_key_pair()?;
    let keys = NodeKeys::from_pkcs8(node, name, &id_pkcs8, &sk_pkcs8)?;
    let fingerprint = keys.fingerprint();
    let mut v = Vault {
        dir: dir.to_path_buf(),
        keys,
        file: VaultFile::default(),
    };
    let mut carried = Vec::new();
    let mut not_stored = Vec::new();
    if old.root {
        v.init()?;
        for o in &old.values {
            match v.set_written_at(&o.name, &o.value, o.policy.clone(), Some(&o.at)) {
                Ok(()) => carried.push(o.name.clone()),
                Err(e) => not_stored.push((o.name.clone(), format!("{e:#}"))),
            }
        }
        let json = serde_json::to_vec_pretty(&v.file)?;
        vault::write_private_atomic(&dir.join(PENDING_FILE), &json)?;
    }
    crash_point(1)?;
    vault::write_private_atomic(
        &dir.join(vault::SIGNING_FILE),
        crate::rsa4096::pem_encode(&sk_pkcs8).as_bytes(),
    )?;
    crash_point(2)?;
    // The commit.
    vault::write_private_atomic(
        &dir.join(vault::IDENTITY_FILE),
        crate::rsa4096::pem_encode(&id_pkcs8).as_bytes(),
    )?;
    sync_dir(dir);
    crash_point(3)?;
    let set_aside = finish(dir, &stamp)?;
    Ok(Some(Migrated {
        carried,
        unreadable: old.unreadable,
        refused: old.refused,
        not_stored,
        set_aside,
        fingerprint: Some(fingerprint),
        old_fingerprint,
        others: old.others,
        keys_missing: false,
        finished_earlier: false,
    }))
}

/// Step 4: set the version 1 files aside and move the pending version 2
/// file into place. Each step is a rename that can be redone, so a
/// crash anywhere in here is finished by the next start.
fn finish(dir: &Path, stamp: &str) -> Result<Vec<PathBuf>> {
    let mut aside = Vec::new();
    if dir.join(vault::VAULT_FILE).exists() && file_version(dir) == Some(1) {
        aside.push(vault::set_aside(dir, vault::VAULT_FILE, stamp)?);
    }
    crash_point(4)?;
    if dir.join(PENDING_FILE).exists() {
        std::fs::rename(dir.join(PENDING_FILE), dir.join(vault::VAULT_FILE))
            .context("move the migrated vault.json into place")?;
    }
    crash_point(5)?;
    for f in [IDENTITY_FILE, SIGNING_FILE] {
        if dir.join(f).exists() {
            aside.push(vault::set_aside(dir, f, stamp)?);
            crash_point(6)?;
        }
    }
    sync_dir(dir);
    Ok(aside)
}

/// Make the renames in `dir` durable (a directory fsync, where there is
/// one).
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

#[cfg(test)]
thread_local! {
    static CRASH_AT: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// A test stops the migration here, as a power cut would.
fn crash_point(step: u8) -> Result<()> {
    #[cfg(test)]
    if CRASH_AT.with(|c| c.get()) == step {
        bail!("simulated crash at step {step}");
    }
    let _ = step;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::{Kind, VAULT_FILE};
    use std::collections::BTreeMap;

    /// A copy of one node of the version 1 fixture: three nodes of one
    /// pool as the 0.3.0 code left them (tests/fixtures/vault-v1/README.md).
    fn fixture(node: &str) -> (tempfile::TempDir, PathBuf) {
        let src = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/vault-v1")
            .join(node);
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("vault");
        crate::platform::private_dir(&dir).unwrap();
        for f in [IDENTITY_FILE, SIGNING_FILE, VAULT_FILE] {
            std::fs::copy(src.join(f), dir.join(f)).unwrap();
            crate::platform::restrict_file(&dir.join(f)).unwrap();
        }
        (t, dir)
    }

    fn read_fixture(dir: &Path, node: &str) -> OldVault {
        read(dir, node, &load_identity(dir).unwrap().unwrap()).unwrap()
    }

    /// What 0.3.0 wrote, as 0.3.0 read it: alder and birch read every value;
    /// cedar was admitted while birch wrote ONLY_AB and never got it
    /// re-encrypted. The removed name and the first PROVIDER_KEY are not
    /// current.
    fn expected() -> BTreeMap<&'static str, &'static str> {
        BTreeMap::from([
            ("BOT_TOKEN", "fixture-bot-token-123"),
            ("FROM_BIRCH", "fixture-from-birch"),
            ("NOTED", "fixture-noted-value"),
            ("ONLY_AB", "fixture-only-ab"),
            ("PROVIDER_KEY", "sk-fixture-provider-second"),
        ])
    }

    #[test]
    fn the_fixture_reads_as_0_3_left_it() {
        for node in ["alder", "birch", "cedar"] {
            let (_t, dir) = fixture(node);
            let old = read_fixture(&dir, node);
            assert!(old.root);
            assert!(old.refused.is_empty(), "{node}: {:?}", old.refused);
            let got: BTreeMap<&str, &str> = old
                .values
                .iter()
                .map(|v| (v.name.as_str(), v.value.as_str()))
                .collect();
            let mut want = expected();
            if node == "cedar" {
                want.remove("ONLY_AB");
                assert_eq!(old.unreadable, vec!["ONLY_AB".to_string()]);
            } else {
                assert!(old.unreadable.is_empty(), "{node}: {:?}", old.unreadable);
            }
            assert_eq!(got, want, "{node}");
            assert_eq!(old.others.len(), 2, "{node}: {:?}", old.others);
        }
    }

    /// A migrated node holds every value it could read, each with its
    /// policy and the time it was written, in a version 2 vault whose
    /// only member is itself; the version 1 files are set aside (0600),
    /// not deleted; a second run finds nothing to do.
    #[test]
    fn a_migration_keeps_every_value_its_policy_and_its_time() {
        let (_t, dir) = fixture("alder");
        let before = read_fixture(&dir, "alder");
        let originals: Vec<Vec<u8>> = [IDENTITY_FILE, SIGNING_FILE, VAULT_FILE]
            .iter()
            .map(|f| std::fs::read(dir.join(f)).unwrap())
            .collect();
        let done = migrate(&dir, "alder", "alder").unwrap().expect("migrated");
        let mut carried = done.carried.clone();
        carried.sort();
        assert_eq!(
            carried,
            expected().keys().map(|s| s.to_string()).collect::<Vec<_>>()
        );
        assert!(done.unreadable.is_empty() && done.refused.is_empty());
        assert_eq!(done.others, vec!["birch".to_string(), "cedar".to_string()]);
        let report = done.lines().join("\n");
        assert!(report.contains("5 secret(s) carried"), "{report}");
        assert!(report.contains("veles vault join --push"), "{report}");
        assert!(report.contains("rotate the secrets"), "{report}");
        assert!(
            report.contains(&done.fingerprint.clone().unwrap()),
            "{report}"
        );
        // The set-aside files are the originals, byte for byte, 0600.
        assert_eq!(done.set_aside.len(), 3);
        for (orig, name) in originals
            .iter()
            .zip([VAULT_FILE, IDENTITY_FILE, SIGNING_FILE])
        {
            let _ = name;
            assert!(done
                .set_aside
                .iter()
                .any(|p| &std::fs::read(p).unwrap() == orig));
        }
        for p in &done.set_aside {
            assert!(
                p.file_name().unwrap().to_string_lossy().contains(".bak-"),
                "{p:?}"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "{p:?}");
            }
        }
        assert!(!dir.join(IDENTITY_FILE).exists() && !dir.join(SIGNING_FILE).exists());
        assert!(!dir.join(PENDING_FILE).exists());
        // The new vault: version 2, this node its only member, every
        // value with its policy and time.
        let v = Vault::open(&dir, "alder", "alder").unwrap();
        assert_eq!(v.file.version, vault::VERSION);
        assert_eq!(v.file.members.len(), 1);
        assert_eq!(v.membership().root.unwrap().node, "alder");
        assert_eq!(v.keys.fingerprint(), done.fingerprint.clone().unwrap());
        for old in &before.values {
            let s = v.get(&old.name).unwrap().unwrap();
            assert_eq!(s.value, old.value, "{}", old.name);
            assert_eq!(s.policy, old.policy, "{}", old.name);
            let w = &vault::current_writes(&v.file)[&old.name];
            assert_eq!(w.at, old.at, "{}", old.name);
        }
        let noted = v.get("NOTED").unwrap().unwrap().policy;
        assert_eq!(noted.note, "a note that must survive the migration");
        assert_eq!(noted.hosts.len(), 2);
        assert!(!noted.shell);
        assert_eq!(
            v.get("BOT_TOKEN").unwrap().unwrap().policy.kind,
            Kind::Platform
        );
        assert!(v.get("REMOVED").unwrap().is_none());
        // Idempotent.
        assert!(!pending(&dir));
        assert!(migrate(&dir, "alder", "alder").unwrap().is_none());
    }

    /// The entry points migrate: opening the vault the ordinary way is
    /// what does it, once, however many open it at the same moment.
    #[test]
    fn opening_a_version_1_vault_migrates_it_once_under_the_lock() {
        let (_t, dir) = fixture("birch");
        let fps: Vec<String> = std::thread::scope(|s| {
            let hs: Vec<_> = (0..4)
                .map(|_| {
                    s.spawn(|| Vault::open(&dir, "birch", "birch").map(|v| v.keys.fingerprint()))
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap().unwrap()).collect()
        });
        assert!(fps.windows(2).all(|w| w[0] == w[1]), "{fps:?}");
        let aside = std::fs::read_dir(&dir)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".bak-")
            })
            .count();
        assert_eq!(aside, 3, "migrated once");
        let v = Vault::open(&dir, "birch", "birch").unwrap();
        assert_eq!(v.values().0.len(), 5);
        // The read-only paths migrate too.
        let (_t2, dir2) = fixture("alder");
        let h = vault::health_in(&dir2, "alder", "alder").unwrap();
        assert_eq!(h.identity, vault::IdentityStatus::Member);
        assert_eq!(h.total, 5);
    }

    /// cedar could not read ONLY_AB: the report names it, and it stays
    /// in the set-aside file, where the old pool's key still opens it.
    #[test]
    fn a_value_this_node_cannot_read_is_named_and_kept_in_the_set_aside_file() {
        let (_t, dir) = fixture("cedar");
        let done = migrate(&dir, "cedar", "cedar").unwrap().unwrap();
        assert_eq!(done.unreadable, vec!["ONLY_AB".to_string()]);
        let report = done.lines().join("\n");
        assert!(
            report.contains("NOT carried") && report.contains("ONLY_AB"),
            "{report}"
        );
        let v = Vault::open(&dir, "cedar", "cedar").unwrap();
        assert!(v.get("ONLY_AB").unwrap().is_none());
        let old_file = done
            .set_aside
            .iter()
            .find(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("vault.json")
            })
            .unwrap();
        // alder's old key opens it from cedar's set-aside copy.
        let (_t2, alder) = fixture("alder");
        let scratch = tempfile::tempdir().unwrap();
        std::fs::copy(old_file, scratch.path().join(VAULT_FILE)).unwrap();
        let old = read(
            scratch.path(),
            "alder",
            &load_identity(&alder).unwrap().unwrap(),
        )
        .unwrap();
        assert!(old
            .values
            .iter()
            .any(|v| v.name == "ONLY_AB" && v.value == "fixture-only-ab"));
    }

    /// A version 1 file whose rows do not verify: the migration drops
    /// what 0.3.0's verification drops, and names each row.
    #[test]
    fn rows_the_old_verification_refuses_are_named_not_carried() {
        let (_t, dir) = fixture("alder");
        let raw = std::fs::read_to_string(dir.join(VAULT_FILE)).unwrap();
        let mut file: VaultFile = serde_json::from_str(&raw).unwrap();
        let noted = file.records.iter_mut().find(|r| r.name == "NOTED").unwrap();
        noted.policy.shell = true;
        std::fs::write(dir.join(VAULT_FILE), serde_json::to_vec(&file).unwrap()).unwrap();
        let done = migrate(&dir, "alder", "alder").unwrap().unwrap();
        assert!(!done.carried.contains(&"NOTED".to_string()));
        assert!(
            done.refused.iter().any(|r| r.contains("write of NOTED")),
            "{:?}",
            done.refused
        );
        assert!(done.lines().join("\n").contains("write of NOTED"));
        assert_eq!(done.carried.len(), 4);
    }

    /// A power cut at any step leaves a version 1 vault that migrates on
    /// the next start, or a version 2 vault whose files the next start
    /// finishes moving; either way every value is there afterwards, and
    /// the version 1 files survive byte for byte.
    #[test]
    fn an_interrupted_migration_leaves_a_whole_vault_of_one_version() {
        for step in 1..=6u8 {
            let (_t, dir) = fixture("alder");
            let originals: Vec<Vec<u8>> = [VAULT_FILE, IDENTITY_FILE, SIGNING_FILE]
                .iter()
                .map(|f| std::fs::read(dir.join(f)).unwrap())
                .collect();
            CRASH_AT.with(|c| c.set(step));
            let e = format!("{:#}", migrate(&dir, "alder", "alder").unwrap_err());
            CRASH_AT.with(|c| c.set(0));
            assert!(e.contains(&format!("step {step}")), "{e}");
            if step < 3 {
                // Not committed: the version 1 vault is whole and reads.
                assert!(!dir.join(vault::IDENTITY_FILE).exists(), "step {step}");
                for (f, orig) in [VAULT_FILE, IDENTITY_FILE, SIGNING_FILE]
                    .iter()
                    .zip(&originals)
                {
                    assert_eq!(
                        &std::fs::read(dir.join(f)).unwrap(),
                        orig,
                        "step {step}: {f}"
                    );
                }
                assert_eq!(read_fixture(&dir, "alder").values.len(), 5);
            } else {
                assert!(dir.join(vault::IDENTITY_FILE).exists(), "step {step}");
            }
            assert!(pending(&dir), "step {step}");
            // The next start.
            let v = Vault::open(&dir, "alder", "alder").unwrap();
            assert_eq!(v.file.version, vault::VERSION, "step {step}");
            let (values, unreadable) = v.values();
            assert_eq!(values.len(), 5, "step {step}");
            assert!(unreadable.is_empty());
            assert!(!pending(&dir), "step {step}");
            assert!(!dir.join(PENDING_FILE).exists());
            let aside: Vec<Vec<u8>> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| p.to_string_lossy().contains(".bak-"))
                .map(|p| std::fs::read(p).unwrap())
                .collect();
            for orig in &originals {
                assert!(aside.contains(orig), "step {step}: an original is missing");
            }
        }
    }

    /// The pool put back together after each node migrated on its own:
    /// cedar (which lacks ONLY_AB) keeps the pool's vault, alder and
    /// birch join and adopt it. Every node ends reading every value, and
    /// the pool holds one write per name.
    #[test]
    fn three_nodes_migrated_from_one_v1_pool_re_form_it_with_one_copy_of_each_value() {
        let mut dirs = Vec::new();
        for n in ["alder", "birch", "cedar"] {
            let (t, dir) = fixture(n);
            migrate(&dir, n, n).unwrap().unwrap();
            dirs.push((t, dir));
        }
        let open = |i: usize, n: &str| Vault::open(&dirs[i].1, n, n).unwrap();
        let (mut alder, mut birch, mut cedar) =
            (open(0, "alder"), open(1, "birch"), open(2, "cedar"));
        let root_fp = cedar.keys.fingerprint();
        // alder joins.
        cedar
            .admit(&alder.join_request().unwrap(), &alder.keys.fingerprint())
            .unwrap();
        let r = alder.apply(&cedar.file, Some(&root_fp)).unwrap();
        let notes = r.summarize();
        assert!(notes.contains("adopted"), "{notes}");
        assert!(
            notes.contains("ONLY_AB: carried over from this node"),
            "{notes}"
        );
        assert!(
            notes.contains("NOTED: the pool has the same value"),
            "{notes}"
        );
        cedar.apply(&alder.file, None).unwrap();
        // birch joins after.
        cedar
            .admit(&birch.join_request().unwrap(), &birch.keys.fingerprint())
            .unwrap();
        let r = birch.apply(&cedar.file, Some(&root_fp)).unwrap();
        let notes = r.summarize();
        assert!(!notes.contains("carried over"), "{notes}");
        cedar.apply(&birch.file, None).unwrap();
        alder.apply(&cedar.file, None).unwrap();
        birch.apply(&cedar.file, None).unwrap();
        for v in [&alder, &birch, &cedar] {
            let (values, unreadable) = v.values();
            assert!(unreadable.is_empty(), "{}: {unreadable:?}", v.keys.node);
            let got: BTreeMap<String, String> =
                values.into_iter().map(|s| (s.name, s.value)).collect();
            let want: BTreeMap<String, String> = expected()
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            assert_eq!(got, want, "{}", v.keys.node);
            assert_eq!(v.membership().current.len(), 3);
            // One write per name: none duplicated by the re-forming.
            for name in want.keys() {
                let writes = v.file.records.iter().filter(|r| &r.name == name).count();
                assert_eq!(writes, 1, "{}: {name}", v.keys.node);
            }
        }
    }

    /// Old keys carry no trust into the new vault: rows signed with
    /// Ed25519 neither found a version 2 vault nor admit anyone to one,
    /// and what an older veles sends is refused, naming it.
    #[test]
    fn nothing_signed_with_ed25519_admits_anyone_to_a_v2_vault() {
        use base64::Engine as _;
        use ring::signature::KeyPair as _;
        let rng = ring::rand::SystemRandom::new();
        let ed = ring::signature::Ed25519KeyPair::from_pkcs8(
            ring::signature::Ed25519KeyPair::generate_pkcs8(&rng)
                .unwrap()
                .as_ref(),
        )
        .unwrap();
        let ed_pk = b64().encode(ed.public_key().as_ref());
        let x = age::x25519::Identity::generate().to_public().to_string();
        let ed_sign = |m: &vault::Member| -> String {
            b64().encode(ed.sign(&m.signed_bytes_in("veles-vault-v2")).as_ref())
        };
        // 1. A root signed with Ed25519, in a version 2 file.
        let mut root = vault::Member {
            node: "mallory".into(),
            name: "mallory".into(),
            recipient: x.clone(),
            sign_pk: ed_pk.clone(),
            op: vault::MemberOp::Admit,
            vouched: vec![],
            by: "mallory".into(),
            seq: 1,
            at: vault::now_stamp(),
            sig: String::new(),
        };
        root.sig = ed_sign(&root);
        assert!(vault::membership(std::slice::from_ref(&root))
            .root
            .is_none());
        // Even with a well-formed RSA recipient beside the Ed25519 key.
        let t = tempfile::tempdir().unwrap();
        let mut a = Vault::open_or_create(&t.path().join("a"), "a", "a").unwrap();
        a.init().unwrap();
        let mut root2 = root.clone();
        root2.recipient = a.keys.recipient();
        root2.sig = ed_sign(&root2);
        assert!(vault::membership(&[root2]).root.is_none());
        // 2. An admit into a real vault, signed with Ed25519 and claiming
        // to be by its root.
        let mut admit = root.clone();
        admit.by = "a".into();
        admit.seq = 99;
        admit.sig = ed_sign(&admit);
        let mut incoming = a.file.clone();
        incoming.members.push(admit.clone());
        let mut b = Vault::open_or_create(&t.path().join("b"), "b", "b").unwrap();
        a.admit(&b.join_request().unwrap(), &b.keys.fingerprint())
            .unwrap();
        b.apply(&a.file, Some(&a.keys.fingerprint())).unwrap();
        let report = b.apply(&incoming, None).unwrap();
        assert!(!b.membership().is_member("mallory"));
        assert!(!report.refused.is_empty(), "{}", report.summarize());
        // (An admit of old-form keys signed by the root's real key:
        // `vault::tests::an_admit_of_old_form_keys_is_refused_even_signed_by_a_member`.)
        // 3. A version 1 offer and an old-form join request.
        let v1 = VaultFile {
            version: 1,
            members: vec![root.clone()],
            ..VaultFile::default()
        };
        let e = format!("{:#}", b.apply(&v1, None).unwrap_err());
        assert!(e.contains("older than 0.3.1"), "{e}");
        let text = vault::encode_message(&vault::Message::Offer {
            from_node: "old".into(),
            from_name: "oldnode".into(),
            file: v1,
        })
        .unwrap();
        let e = format!("{:#}", vault::decode_message(&text).unwrap_err());
        assert!(
            e.contains("older than 0.3.1") && e.contains("oldnode"),
            "{e}"
        );
        let join = vault::JoinRequest {
            node: "old".into(),
            name: "oldnode".into(),
            recipient: x,
            sign_pk: ed_pk,
            at: vault::now_stamp(),
            sig: String::new(),
        };
        let fp = join.fingerprint();
        let e = format!("{:#}", a.admit(&join, &fp).unwrap_err());
        assert!(e.contains("older than 0.3.1"), "{e}");
        let text = vault::encode_message(&vault::Message::Join(join)).unwrap();
        let e = format!("{:#}", vault::decode_message(&text).unwrap_err());
        assert!(e.contains("older than 0.3.1"), "{e}");
    }

    /// Pitfall 397. A gateway older than 0.3.1 that still runs on this
    /// state reads nothing once the files are moved, and no one sees it
    /// happen: the laptop's 0.2.10 gateway lost its vault to a stray test
    /// thread on 2026-12-08. So a migration that another live gateway
    /// would not survive is refused and changes nothing.
    #[test]
    fn a_migration_under_another_running_gateway_is_refused_and_changes_nothing() {
        let (_t, dir) = fixture("alder");
        let before: Vec<(String, Vec<u8>)> = [IDENTITY_FILE, SIGNING_FILE, VAULT_FILE]
            .iter()
            .map(|f| (f.to_string(), std::fs::read(dir.join(f)).unwrap()))
            .collect();
        let e = migrate_unless(&dir, "alder", "alder", Some(4242)).unwrap_err();
        let e = format!("{e:#}");
        assert!(e.contains("4242") && e.contains("older than 0.3.1"), "{e}");
        assert!(
            e.contains("stop"),
            "the message does not say what to do: {e}"
        );
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|f| f.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n != "vault.lock")
            .collect();
        names.sort();
        assert_eq!(names, [IDENTITY_FILE, SIGNING_FILE, VAULT_FILE]);
        for (f, bytes) in &before {
            assert_eq!(&std::fs::read(dir.join(f)).unwrap(), bytes, "{f} changed");
        }
        // With that gateway gone the same directory migrates.
        assert!(migrate_unless(&dir, "alder", "alder", None)
            .unwrap()
            .is_some());
        assert!(dir.join(vault::IDENTITY_FILE).exists());
    }

    /// A migration an earlier start committed (the new keys are in
    /// place) is finished whoever runs: the old gateway lost the vault
    /// when the keys were written, and half-moved files help nobody.
    #[test]
    fn a_committed_migration_is_finished_even_under_a_running_gateway() {
        let (_t, dir) = fixture("alder");
        migrate_unless(&dir, "alder", "alder", None)
            .unwrap()
            .unwrap();
        // As an interrupted run leaves it: the keys written, an old file
        // not yet moved.
        std::fs::write(dir.join(SIGNING_FILE), "left behind").unwrap();
        assert!(pending(&dir));
        let done = migrate_unless(&dir, "alder", "alder", Some(4242))
            .unwrap()
            .unwrap();
        assert!(done.finished_earlier);
        assert!(!pending(&dir));
    }

    /// Whose pid stops a migration: the one in this state's pid file,
    /// when it is not this process (a container's gateway is always pid
    /// 1, and it migrates at its own start) and a gateway still runs
    /// under it. Only for this machine's own vault: a directory named by
    /// hand (a restore, a test) has no gateway of its own to ask about.
    #[test]
    fn only_another_live_gateway_on_this_state_stops_a_migration() {
        let running = |pid: u32| pid == 7 || pid == 9;
        assert_eq!(blocking_gateway(Some(7), 9, running), Some(7));
        assert_eq!(blocking_gateway(Some(9), 9, running), None, "its own pid");
        assert_eq!(blocking_gateway(Some(8), 9, running), None, "not running");
        assert_eq!(blocking_gateway(None, 9, running), None, "no pid file");
    }

    /// The same, asked of the machine: the pid file of this state and
    /// the process it names.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_gateway_asked_about_is_the_one_in_this_states_pid_file() {
        let (_home, _g) = crate::testenv::scratch_home();
        let local = vault::vault_dir();
        let elsewhere = tempfile::tempdir().unwrap();
        // A live process whose arguments include `gateway`, as a
        // gateway's do under every launcher. Spawned by lifecycle's
        // helper, which waits until /proc shows those arguments: asked
        // at once, the child's cmdline is often still empty, and this
        // test was red once in the gate on 0.3.1's errata (HANDOFF
        // pitfall 401).
        let other = crate::lifecycle::tests::spawn("sh", &["-c", "sleep 30; :", "gateway"]);
        let other_pid = other.0.id();
        let pid_file = crate::lifecycle::pid_file();
        std::fs::create_dir_all(pid_file.parent().unwrap()).unwrap();
        std::fs::write(&pid_file, format!("{other_pid}\n")).unwrap();
        let seen = older_gateway_running(&local);
        let seen_elsewhere = older_gateway_running(elsewhere.path());
        std::fs::write(&pid_file, format!("{}\n", std::process::id())).unwrap();
        let own = older_gateway_running(&local);
        // Killed and reaped; the pid file still names it.
        drop(other);
        std::fs::write(&pid_file, format!("{other_pid}\n")).unwrap();
        let gone = older_gateway_running(&local);
        assert_eq!(seen, Some(other_pid), "another live gateway on this state");
        assert_eq!(
            seen_elsewhere, None,
            "a directory that is not this node's vault"
        );
        assert_eq!(own, None, "this process's own pid");
        assert_eq!(gone, None, "a gateway that has stopped");
    }

    /// This module is the only code that knows the curves version 1
    /// used. A file that uses the vault (it names `vault::`, `vault_v1`
    /// or `rsa4096::`) naming X25519 or Ed25519 is a way back in.
    /// Outside the vault: pool.rs (WireGuard), veles-atproto (atproto's
    /// own keys), ticket.rs (its refusal of older signer keys), and the
    /// model-facing denylist of `id_ed25519` key files.
    #[test]
    fn no_other_vault_code_names_the_old_curves() {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut files = Vec::new();
        fn walk(d: &Path, out: &mut Vec<PathBuf>) {
            for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
                let p = e.path();
                let s = p.to_string_lossy();
                if s.contains("/target") || s.contains("/fixtures") {
                    continue;
                }
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push(p);
                }
            }
        }
        walk(&crates, &mut files);
        assert!(files.len() > 100, "found {} files", files.len());
        let mut hits = Vec::new();
        for p in files {
            let s = p.to_string_lossy().replace('\\', "/");
            if s.ends_with("/vault_v1.rs")
                || s.ends_with("/pool.rs")
                || s.ends_with("/ticket.rs")
                || s.contains("veles-atproto/")
            {
                continue;
            }
            let text = std::fs::read_to_string(&p).unwrap_or_default();
            let uses_vault = s.ends_with("/vault.rs")
                || s.ends_with("/rsa4096.rs")
                || ["vault::", "vault_v1", "rsa4096::"]
                    .iter()
                    .any(|k| text.contains(k));
            if !uses_vault {
                continue;
            }
            for (i, line) in text.lines().enumerate() {
                let l = line.to_ascii_lowercase();
                if (l.contains("x25519") || l.contains("ed25519")) && !l.contains("id_ed25519") {
                    hits.push(format!("{s}:{}: {}", i + 1, line.trim()));
                }
            }
        }
        assert!(
            hits.is_empty(),
            "the old curves, outside vault_v1.rs:\n{}",
            hits.join("\n")
        );
    }
}
