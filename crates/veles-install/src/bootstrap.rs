//! Signed release bootstrap. Downloaded metadata never decides its own
//! trust: the operator names the release (repository, tag, source commit),
//! `SHA256SUMS` must verify under a release key compiled into this binary
//! (`release_sig`, PLAN-pq.md D8), and the manifest and the selected archive
//! must be listed in it with their exact SHA-256. No external program runs.
use crate::release_sig::{self, ReleaseKey, Sums};
use crate::{ArtifactTrust, BundlePlan, Component, InstallRecord};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

const MANIFEST_LIMIT: u64 = 2 * 1024 * 1024;
const SUMS_LIMIT: u64 = 1024 * 1024;
const ARCHIVE_LIMIT: u64 = 4 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseRequest {
    pub release_url: String,
    pub repository: String,
    pub tag: String,
    pub commit: String,
}

impl ReleaseRequest {
    fn validate_url(&self) -> Result<reqwest::Url> {
        let url = reqwest::Url::parse(&self.release_url).context("invalid release URL")?;
        #[cfg(all(any(test, feature = "test-support"), unix))]
        let loopback = std::env::var_os("VELES_TEST_RELEASE_UNIX_SOCKET").is_some()
            && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        #[cfg(not(all(any(test, feature = "test-support"), unix)))]
        let loopback = false;
        if loopback {
            anyhow::ensure!(
                url.scheme() == "http",
                "test release transport must be loopback HTTP"
            );
            return Ok(url);
        }
        anyhow::ensure!(url.scheme() == "https", "release download requires HTTPS");
        anyhow::ensure!(
            url.host_str() == Some("github.com"),
            "release URL must name github.com"
        );
        Ok(url)
    }

    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            cfg!(target_os = "linux"),
            "signed bootstrap currently supports Linux bundles only"
        );
        anyhow::ensure!(
            !self.repository.trim().is_empty()
                && !self.tag.trim().is_empty()
                && !self.commit.trim().is_empty(),
            "signed download requires explicit repository, tag and source commit"
        );
        let url = self.validate_url()?;
        anyhow::ensure!(url.username().is_empty() && url.password().is_none());
        let path = format!("/{}/releases/download/{}/", self.repository, self.tag);
        anyhow::ensure!(
            url.path() == path,
            "release URL does not match repository and tag"
        );
        anyhow::ensure!(url.query().is_none() && url.fragment().is_none());
        anyhow::ensure!(
            self.repository
                .split('/')
                .collect::<Vec<_>>()
                .iter()
                .all(|part| valid_owner_part(part))
                && self.repository.split('/').count() == 2,
            "invalid release repository"
        );
        anyhow::ensure!(
            valid_sha(&self.commit),
            "source commit must be a full lowercase Git SHA"
        );
        anyhow::ensure!(valid_tag(&self.tag), "invalid release tag");
        Ok(())
    }
}

fn valid_owner_part(part: &str) -> bool {
    !part.is_empty()
        && part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn valid_sha(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_tag(tag: &str) -> bool {
    let Some(version) = tag.strip_prefix('v') else {
        return false;
    };
    let mut pieces = version.splitn(3, '.');
    let (Some(major), Some(minor), Some(rest)) = (pieces.next(), pieces.next(), pieces.next())
    else {
        return false;
    };
    !major.is_empty()
        && !minor.is_empty()
        && !rest.is_empty()
        && major.bytes().all(|b| b.is_ascii_digit())
        && minor.bytes().all(|b| b.is_ascii_digit())
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

#[derive(Debug, Deserialize)]
struct ReleaseManifest {
    #[serde(rename = "schemaVersion")]
    schema_version: u32,
    repository: String,
    tag: String,
    commit: String,
    version: String,
    systems: Vec<String>,
    source: String,
    signing: Signing,
    artifacts: Vec<ReleaseArtifact>,
}

#[derive(Debug, Deserialize)]
struct Signing {
    files: String,
    android: String,
}

#[derive(Debug, Deserialize)]
struct ReleaseArtifact {
    name: String,
    sha256: String,
    size: u64,
    kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SignedDownload {
    pub archive_name: String,
    pub archive_sha256: String,
    pub manifest_sha256: String,
    pub version: String,
    pub revision: String,
    pub repository: String,
    pub tag: String,
    pub commit: String,
    pub verification: String,
}

struct Downloaded {
    manifest_version: String,
    manifest_sha256: String,
    archive_name: String,
    archive_sha256: String,
    archive: PathBuf,
}

fn stage_path(stage: &Path, name: &str) -> Result<PathBuf> {
    anyhow::ensure!(
        !name.is_empty()
            && name.len() <= 240
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')),
        "unsafe release artifact name {name:?}"
    );
    Ok(stage.join(name))
}

/// Download `url` into `path`. `Ok(false)` when the server says 404 and
/// `missing_ok`; every other failure is an error.
async fn fetch_inner(
    client: &reqwest::Client,
    url: &str,
    path: &Path,
    limit: u64,
    missing_ok: bool,
) -> Result<bool> {
    let response = tokio::time::timeout(Duration::from_secs(60), client.get(url).send())
        .await
        .context("release download connection timed out")?
        .with_context(|| format!("fetching {url}"))?;
    if missing_ok && response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(false);
    }
    let response = response
        .error_for_status()
        .with_context(|| format!("downloading {url}"))?;
    let mut response = response;
    if response
        .content_length()
        .is_some_and(|length| length > limit)
    {
        bail!("download {url} exceeds its size limit");
    }
    let mut file = std::fs::File::create(path)?;
    let mut length = 0u64;
    while let Some(chunk) = tokio::time::timeout(Duration::from_secs(60), response.chunk())
        .await
        .context("release download stalled")??
    {
        length = length
            .checked_add(chunk.len() as u64)
            .context("download size overflow")?;
        anyhow::ensure!(length <= limit, "download {url} exceeds its size limit");
        file.write_all(&chunk)?;
    }
    file.sync_all()?;
    Ok(true)
}

async fn fetch(client: &reqwest::Client, url: &str, path: &Path, limit: u64) -> Result<()> {
    fetch_inner(client, url, path, limit, false)
        .await
        .map(|_| ())
}

pub(crate) fn hash(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest)?;
    Ok(digest
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Verify the staged `SHA256SUMS` against its staged signature and the
/// trusted release keys, and return the list it carries.
fn verify_staged_sums(stage: &Path, keys: &[ReleaseKey]) -> Result<Sums> {
    let sums = std::fs::read(stage_path(stage, release_sig::SUMS)?)?;
    let signature = std::fs::read(stage_path(stage, release_sig::SIGNATURE)?)?;
    release_sig::verify(keys, &sums, &signature)?;
    Sums::parse(&sums)
}

fn architecture() -> (&'static str, &'static str) {
    if cfg!(target_arch = "x86_64") {
        ("x86_64", "x86_64-linux")
    } else if cfg!(target_arch = "aarch64") {
        ("aarch64", "aarch64-linux")
    } else {
        (std::env::consts::ARCH, "")
    }
}

async fn download(
    request: &ReleaseRequest,
    stage: &Path,
    keys: &[ReleaseKey],
) -> Result<Downloaded> {
    request.validate()?;
    #[cfg(all(any(test, feature = "test-support"), unix))]
    let client = {
        let mut builder = reqwest::Client::builder()
            .https_only(std::env::var_os("VELES_TEST_RELEASE_UNIX_SOCKET").is_none());
        // The real URL and its identity remain unchanged; this test seam
        // only chooses a loopback transport. There is no HTTP/insecure
        // production switch and no ambient test-env shortcut.
        if std::env::var_os("VELES_TEST_RELEASE_UNIX_SOCKET").is_some() {
            builder = builder.unix_socket(PathBuf::from(
                std::env::var_os("VELES_TEST_RELEASE_UNIX_SOCKET").unwrap(),
            ));
        }
        builder.build()?
    };
    #[cfg(not(all(any(test, feature = "test-support"), unix)))]
    let client = reqwest::Client::builder().https_only(true).build()?;
    let base = request.release_url.trim_end_matches('/');
    // 1. The signed list, and its signature, before anything it names.
    fetch(
        &client,
        &format!("{base}/{}", release_sig::SUMS),
        &stage_path(stage, release_sig::SUMS)?,
        SUMS_LIMIT,
    )
    .await?;
    let present = fetch_inner(
        &client,
        &format!("{base}/{}", release_sig::SIGNATURE),
        &stage_path(stage, release_sig::SIGNATURE)?,
        // A longer file is fetched only to be refused by its length.
        release_sig::SIGNATURE_LEN as u64 + 1,
        true,
    )
    .await?;
    anyhow::ensure!(present, "{}", release_sig::NO_SIGNATURE);
    let sums = verify_staged_sums(stage, keys)?;
    // 2. The manifest, which the list must name with these exact bytes.
    let manifest_path = stage_path(stage, "release-manifest.json")?;
    fetch(
        &client,
        &format!("{base}/release-manifest.json"),
        &manifest_path,
        MANIFEST_LIMIT,
    )
    .await?;
    let manifest_sha256 = sums.check_file("release-manifest.json", &manifest_path)?;
    let manifest: ReleaseManifest = serde_json::from_slice(&std::fs::read(&manifest_path)?)?;
    anyhow::ensure!(
        manifest.schema_version == 1,
        "unsupported release manifest schema"
    );
    anyhow::ensure!(
        manifest.repository == request.repository,
        "signed manifest repository differs"
    );
    anyhow::ensure!(manifest.tag == request.tag, "signed manifest tag differs");
    anyhow::ensure!(
        manifest.commit == request.commit,
        "signed manifest source commit differs"
    );
    anyhow::ensure!(
        request.tag == format!("v{}", manifest.version)
            || request.tag.starts_with(&format!("v{}-", manifest.version)),
        "manifest version does not match release tag"
    );
    anyhow::ensure!(
        manifest.source
            == format!(
                "git+https://github.com/{}?rev={}",
                request.repository, request.commit
            ),
        "signed manifest source differs"
    );
    anyhow::ensure!(
        manifest.signing.files == release_sig::SCHEME
            && manifest.signing.android == "explicit-upload-key",
        "manifest does not declare the expected signing methods"
    );
    let (cpu, system) = architecture();
    anyhow::ensure!(
        !system.is_empty() && manifest.systems.iter().any(|s| s == system),
        "manifest has no host system"
    );
    let short = request
        .commit
        .get(..7)
        .context("source commit is too short")?;
    let name = format!("veles-{}-{short}-linux-{cpu}.tar.zst", manifest.version);
    let matching = manifest
        .artifacts
        .iter()
        .filter(|a| a.name == name)
        .collect::<Vec<_>>();
    anyhow::ensure!(
        matching.len() == 1,
        "manifest does not select exactly one host archive"
    );
    let artifact = matching[0];
    anyhow::ensure!(artifact.kind == "archive" && crate::valid_hash(&artifact.sha256));
    anyhow::ensure!(
        artifact.size > 0 && artifact.size <= ARCHIVE_LIMIT,
        "archive size is invalid"
    );
    // 3. The archive: the signed list and the manifest must agree on it
    //    before it is fetched, and its bytes must be what they name.
    anyhow::ensure!(
        sums.hash_of(&artifact.name)? == artifact.sha256,
        "the manifest and the signed SHA256SUMS disagree about {}",
        artifact.name
    );
    let archive = stage_path(stage, &artifact.name)?;
    fetch(
        &client,
        &format!("{base}/{}", artifact.name),
        &archive,
        artifact.size,
    )
    .await?;
    let actual_hash = sums.check_file(&artifact.name, &archive)?;
    anyhow::ensure!(
        std::fs::metadata(&archive)?.len() == artifact.size,
        "archive length differs from the signed manifest"
    );
    Ok(Downloaded {
        manifest_version: manifest.version,
        manifest_sha256,
        archive_name: artifact.name.clone(),
        archive_sha256: actual_hash,
        archive,
    })
}

/// A verified archive and its exact unpacked preview. Staging belongs to
/// the plan: dropping it never leaves a reviewed-looking local source.
#[derive(Debug)]
pub struct SignedPlan {
    pub download: SignedDownload,
    pub bundle: BundlePlan,
    archive_name: String,
    stage: PathBuf,
    pub(crate) destination_root: PathBuf,
}

impl Drop for SignedPlan {
    fn drop(&mut self) {
        match std::fs::remove_dir_all(&self.stage) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => eprintln!(
                "signed-download staging cleanup failed for {}: {error}",
                self.stage.display()
            ),
        }
    }
}

impl SignedPlan {
    pub fn review(&self) -> serde_json::Value {
        let mut review = self.bundle.review();
        review["action"] = serde_json::Value::String("install-signed-bundle".into());
        review["download"] = serde_json::to_value(&self.download).unwrap();
        review["verification"] = serde_json::Value::String(self.download.verification.clone());
        review["actions"] = serde_json::json!([
            format!("install verified archive {}", self.download.archive_name),
            "switch current atomically and retain the previous payload",
        ]);
        review["unsupported"] =
            serde_json::json!(["core selection changes require the separate restart step",]);
        review
    }

    pub fn install(
        self,
        root: &Path,
        record: &mut InstallRecord,
    ) -> Result<(Component, SignedDownload)> {
        let keys = release_sig::trusted_keys()?;
        self.install_with(root, record, &keys)
    }

    fn install_with(
        self,
        root: &Path,
        record: &mut InstallRecord,
        keys: &[ReleaseKey],
    ) -> Result<(Component, SignedDownload)> {
        // The signature covers the archive's bytes, not its pathname. Bind
        // those exact bytes once more at the install boundary, against the
        // staged list verified once more, so a staged replacement cannot
        // inherit the earlier verification result.
        let archive = stage_path(&self.stage, &self.archive_name)?;
        anyhow::ensure!(
            hash(&archive)? == self.download.archive_sha256,
            "archive changed after signed download; refusing installation"
        );
        let sums = verify_staged_sums(&self.stage, keys)?;
        sums.check_file(&self.archive_name, &archive)?;
        let component = crate::bundle::install_bundle_archive_reviewed(
            root,
            &archive,
            ArtifactTrust::SignatureVerified,
            Some(&self.bundle.plan_sig),
            record,
        )?;
        let version = component.version.clone();
        let mut download = self.download.clone();
        download.version = version;
        Ok((component, download))
    }
}

/// Verify before confirmation. The returned plan retains the exact
/// downloaded archive and the identities used to verify it.
pub fn preview(request: &ReleaseRequest, root: &Path, stage: &Path) -> Result<SignedPlan> {
    request.validate()?;
    let parent = stage.parent().context("signed staging needs a parent")?;
    std::fs::create_dir_all(parent)?;
    let meta = std::fs::symlink_metadata(parent)?;
    anyhow::ensure!(
        meta.file_type().is_dir() && !meta.file_type().is_symlink(),
        "signed staging parent must be a directory, not a symlink"
    );
    veles_core::platform::private_dir(parent)?;
    #[cfg(unix)]
    for ancestor in parent.ancestors().skip(1).take(2) {
        let meta = std::fs::symlink_metadata(ancestor)
            .with_context(|| format!("checking signed staging parent {}", ancestor.display()))?;
        anyhow::ensure!(
            meta.file_type().is_dir() && !meta.file_type().is_symlink(),
            "signed staging ancestors must be directories, not symlinks"
        );
    }
    anyhow::ensure!(
        !stage.exists(),
        "signed staging already exists: {}",
        stage.display()
    );
    std::fs::create_dir(stage)?;
    veles_core::platform::private_dir(stage)?;
    let result = (|| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let downloaded =
            runtime.block_on(download(request, stage, &release_sig::trusted_keys()?))?;
        let unpack = stage.join("preview-tree");
        crate::bundle::unpack_archive(&downloaded.archive, &unpack)?;
        let bundle = crate::review_bundle(&unpack, root)?;
        anyhow::ensure!(
            bundle.info.version == downloaded.manifest_version
                && bundle.info.revision == request.commit[..7],
            "bundle metadata differs from signed release identity"
        );
        Ok((downloaded, bundle))
    })();
    let (downloaded, bundle) = match result {
        Ok(value) => value,
        Err(error) => {
            std::fs::remove_dir_all(stage)
                .with_context(|| format!("cleaning failed signed staging after: {error:#}"))?;
            return Err(error);
        }
    };
    let download = SignedDownload {
        archive_name: downloaded.archive_name.clone(),
        archive_sha256: downloaded.archive_sha256,
        manifest_sha256: downloaded.manifest_sha256,
        version: bundle.info.version.clone(),
        revision: bundle.info.revision.clone(),
        repository: request.repository.clone(),
        tag: request.tag.clone(),
        commit: request.commit.clone(),
        verification: "SHA256SUMS verified under the pinned RSA-4096 release key (RSASSA-PSS, SHA-512); the manifest and the archive match their SHA-256 lines in it".into(),
    };
    Ok(SignedPlan {
        download,
        bundle,
        archive_name: downloaded.archive_name,
        stage: stage.to_path_buf(),
        destination_root: root.to_path_buf(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    // Only the Linux-only plan tests below sign anything.
    #[cfg(target_os = "linux")]
    use crate::release_sig::test_keys::rsa4096;

    fn request() -> ReleaseRequest {
        ReleaseRequest {
            release_url: "https://github.com/77787777778777/veles/releases/download/v1.0.0/".into(),
            repository: "77787777778777/veles".into(),
            tag: "v1.0.0".into(),
            commit: "abcdef1234567890abcdef1234567890abcdef12".into(),
        }
    }

    /// A plan reviewed over the bytes "originally reviewed bytes", whose
    /// staged archive now holds `staged`, and whose staged SHA256SUMS lists
    /// `listed` and is signed by test key `signer`. Installing it under
    /// test key 0 must refuse with `refusal`.
    #[cfg(target_os = "linux")]
    fn apply_refuses(staged: &[u8], listed: &[u8], signer: usize, refusal: &str) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("install");
        let stage = temp.path().join("stage");
        std::fs::create_dir(&stage).unwrap();
        let info = crate::BundleInfo {
            version: "1.0.0".into(),
            revision: "abcdef1".into(),
            architecture: "x86_64".into(),
        };
        let bundle = crate::BundlePlan {
            plan_sig: "reviewed-tree".into(),
            info,
            actions: vec![],
            unsupported: vec![],
        };
        let archive_name = "veles-1.0.0-abcdef1-linux-x86_64.tar.zst";
        std::fs::write(stage.join(archive_name), staged).unwrap();
        let sums = format!("{}  {archive_name}\n", crate::sha256(listed));
        std::fs::write(stage.join("SHA256SUMS"), &sums).unwrap();
        std::fs::write(
            stage.join("SHA256SUMS.rsa4096.sig"),
            rsa4096(signer).sign(sums.as_bytes()),
        )
        .unwrap();
        let plan = SignedPlan {
            download: SignedDownload {
                archive_name: archive_name.into(),
                archive_sha256: crate::sha256(b"originally reviewed bytes"),
                manifest_sha256: crate::sha256(b"manifest"),
                version: "1.0.0".into(),
                revision: "abcdef1".into(),
                repository: request().repository,
                tag: request().tag,
                commit: request().commit,
                verification: "fixture".into(),
            },
            bundle,
            archive_name: archive_name.into(),
            stage: stage.clone(),
            destination_root: root.clone(),
        };
        let mut record = InstallRecord {
            schema: 1,
            profile: crate::Profile::Workstation,
            components: vec![],
            history: vec![],
            recovery: None,
        };
        let keys = [ReleaseKey::from_pem(&rsa4096(0).public_pem).unwrap()];
        let error = plan.install_with(&root, &mut record, &keys).unwrap_err();
        assert!(format!("{error:#}").contains(refusal), "{error:#}");
        assert!(!root.join("current").exists());
        assert!(record.components.is_empty());
        assert!(!stage.exists(), "the failed plan did not clean its staging");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_apply_plan_cannot_bless_replaced_staged_archive_bytes() {
        apply_refuses(
            b"replaced after preview\n",
            b"originally reviewed bytes",
            0,
            "archive changed after signed download",
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_apply_plan_reverifies_the_staged_signature() {
        // The reviewed bytes, but a staged list signed by a key that is not
        // trusted: refused by its signature.
        apply_refuses(
            b"originally reviewed bytes",
            b"originally reviewed bytes",
            1,
            "does not verify",
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_apply_plan_rechecks_the_archive_against_the_staged_list() {
        // A validly signed staged list that names other bytes is refused.
        apply_refuses(
            b"originally reviewed bytes",
            b"other bytes",
            0,
            "bytes differ from the signed SHA256SUMS",
        );
    }

    #[cfg(unix)]
    #[test]
    fn signed_staging_refuses_symlinked_install_sources() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("actual");
        std::fs::create_dir(&target).unwrap();
        std::os::unix::fs::symlink(&target, temp.path().join("install-sources")).unwrap();
        let error = preview(
            &request(),
            &temp.path().join("install"),
            &temp
                .path()
                .join("install-sources/.signed-download-staging/plan"),
        )
        .unwrap_err();
        assert!(
            format!("{error:#}")
                .contains("signed staging ancestors must be directories, not symlinks"),
            "{error:#}"
        );
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn signed_bootstrap_refuses_non_linux_hosts() {
        assert!(request().validate().is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn release_identity_and_archive_names_are_not_taken_from_arbitrary_urls() {
        let request = request();
        request.validate().unwrap();
        for url in [
            "http://github.com/77787777778777/veles/releases/download/v1.0.0/",
            "https://evil.example/77787777778777/veles/releases/download/v1.0.0/",
            "https://github.com/77787777778777/veles/releases/download/v2.0.0/",
        ] {
            let mut bad = request.clone();
            bad.release_url = url.into();
            assert!(bad.validate().is_err());
        }
        assert!(stage_path(Path::new("/tmp"), "../escape").is_err());
    }
}
