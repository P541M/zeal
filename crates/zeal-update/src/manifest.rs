//! Signed release manifest verification and update decision logic.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ring::signature::{ED25519, UnparsedPublicKey};
use semver::Version;
use serde::{Deserialize, Serialize};

use crate::UpdateError;
use crate::source::MAX_PROGRAM_BYTES;

/// Supported manifest schema version.
pub const MANIFEST_SCHEMA: u32 = 1;

/// Ed25519 public key used to verify signed release manifests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseKey([u8; 32]);

impl ReleaseKey {
    /// Loads the Ed25519 public key embedded at build time via `ZEAL_UPDATE_PUBLIC_KEY`.
    ///
    /// Fails closed with [`UpdateError::NoKey`] when the key is missing or malformed.
    pub fn embedded() -> Result<Self, UpdateError> {
        let raw = option_env!("ZEAL_UPDATE_PUBLIC_KEY").ok_or(UpdateError::NoKey)?;
        Self::from_base64(raw)
    }

    /// Parses a base64-encoded 32-byte Ed25519 public key.
    pub fn from_base64(text: &str) -> Result<Self, UpdateError> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err(UpdateError::NoKey);
        }
        let decoded = STANDARD.decode(trimmed).map_err(|_| UpdateError::NoKey)?;
        let bytes: [u8; 32] = decoded.try_into().map_err(|_| UpdateError::NoKey)?;
        Ok(Self(bytes))
    }

    /// Returns the raw 32-byte Ed25519 public key.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// Signed release manifest describing available artifacts for a version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub schema: u32,
    #[serde(with = "version_serde")]
    pub version: Version,
    pub published: String,
    pub artifacts: Vec<Artifact>,
}

mod version_serde {
    use semver::Version;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(version: &Version, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&version.to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Version, D::Error> {
        let s = String::deserialize(deserializer)?;
        Version::parse(&s).map_err(serde::de::Error::custom)
    }
}

/// One downloadable release artifact inside a [`Manifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub target: String,
    pub file: String,
    pub size: u64,
    pub sha256: String,
}

/// Result of comparing a verified manifest against the running version and target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision<'a> {
    UpToDate,
    Newer {
        version: Version,
        artifact: &'a Artifact,
    },
}

#[derive(Deserialize)]
struct SchemaProbe {
    schema: u32,
}

/// Returns the exact expected release binary file name for `version` and `target`.
#[must_use]
pub(crate) fn expected_file_name(version: &Version, target: &str) -> String {
    if target.contains("windows") {
        format!("zeal-{version}-{target}.exe")
    } else {
        format!("zeal-{version}-{target}")
    }
}

/// Verifies the Ed25519 signature over the exact manifest bytes before parsing JSON.
pub fn verify_manifest(
    bytes: &[u8],
    signature_base64: &str,
    key: &ReleaseKey,
) -> Result<Manifest, UpdateError> {
    let sig_bytes = STANDARD
        .decode(signature_base64.trim())
        .map_err(|_| UpdateError::BadSignature)?;
    if sig_bytes.len() != 64 {
        return Err(UpdateError::BadSignature);
    }

    let verifier = UnparsedPublicKey::new(&ED25519, key.as_bytes());
    verifier
        .verify(bytes, &sig_bytes)
        .map_err(|_| UpdateError::BadSignature)?;

    let probe: SchemaProbe = serde_json::from_slice(bytes)
        .map_err(|e| UpdateError::BadManifest(format!("invalid manifest JSON: {e}")))?;
    if probe.schema != MANIFEST_SCHEMA {
        return Err(UpdateError::BadManifest(format!(
            "unsupported manifest schema {}; please install the update manually",
            probe.schema
        )));
    }

    let manifest: Manifest = serde_json::from_slice(bytes)
        .map_err(|e| UpdateError::BadManifest(format!("invalid manifest JSON: {e}")))?;

    for artifact in &manifest.artifacts {
        validate_artifact(&manifest.version, artifact)?;
    }

    Ok(manifest)
}

pub(crate) fn validate_artifact(version: &Version, artifact: &Artifact) -> Result<(), UpdateError> {
    let expected = expected_file_name(version, &artifact.target);
    if artifact.file != expected {
        return Err(UpdateError::BadManifest(format!(
            "unexpected artifact file name {:?} (expected {:?})",
            artifact.file, expected
        )));
    }
    if artifact.size == 0 || artifact.size > MAX_PROGRAM_BYTES {
        return Err(UpdateError::BadManifest(format!(
            "artifact size {} is outside allowed bounds",
            artifact.size
        )));
    }
    if artifact.sha256.len() != 64 || !artifact.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(UpdateError::BadManifest(
            "artifact sha256 must be 64 hex characters".to_string(),
        ));
    }
    Ok(())
}

/// Decides whether `manifest` offers a strictly newer stable release for `target`.
pub fn decide<'a>(
    manifest: &'a Manifest,
    current: &Version,
    target: &str,
) -> Result<Decision<'a>, UpdateError> {
    if manifest.schema != MANIFEST_SCHEMA {
        return Err(UpdateError::BadManifest(format!(
            "unsupported manifest schema {}; please install the update manually",
            manifest.schema
        )));
    }
    if !manifest.version.pre.is_empty() || manifest.version <= *current {
        return Ok(Decision::UpToDate);
    }

    let artifact = manifest
        .artifacts
        .iter()
        .find(|a| a.target == target)
        .ok_or(UpdateError::NoPackage)?;

    validate_artifact(&manifest.version, artifact)?;

    Ok(Decision::Newer {
        version: manifest.version.clone(),
        artifact,
    })
}
