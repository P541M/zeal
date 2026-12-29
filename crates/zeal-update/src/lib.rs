//! Signed release update verification and installation for Zeal.

pub mod install;
pub mod manifest;
pub mod source;
#[doc(hidden)]
pub mod tool;

use std::path::PathBuf;

use thiserror::Error;

pub use install::{UpdateLock, download, remove_old_programs, replace_program, verify_program};
pub use manifest::{Artifact, Decision, Manifest, ReleaseKey, decide, verify_manifest};
/// Versions of releases, for callers of [`check`] and [`download`].
pub use semver::Version;
pub use source::{BoxFuture, ByteStream, GithubReleases, ReleaseSource, check, http_source};

/// Target triple of the current build (`x86_64-pc-windows-msvc`, `x86_64-unknown-linux-gnu`, `aarch64-apple-darwin`).
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub const TARGET: &str = "x86_64-pc-windows-msvc";

/// Target triple of the current build on Linux `x86_64`.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub const TARGET: &str = "x86_64-unknown-linux-gnu";

/// Target triple of the current build on macOS Apple Silicon.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub const TARGET: &str = "aarch64-apple-darwin";

/// Target triple of the current build on unsupported platforms.
#[cfg(not(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64"),
)))]
pub const TARGET: &str = "unsupported";

/// Errors returned during update checking, verification, download, or installation.
#[derive(Debug, Error)]
pub enum UpdateError {
    #[error("This build has no embedded update verification key.")]
    NoKey,
    #[error("No release has been published yet.")]
    NoRelease,
    #[error("No release package is available for this platform ({TARGET}).")]
    NoPackage,
    #[error("Network error while checking for updates: {0}")]
    Network(String),
    #[error("Release manifest signature verification failed.")]
    BadSignature,
    #[error("Invalid release manifest: {0}")]
    BadManifest(String),
    #[error("Downloaded update failed verification: {0}")]
    BadDownload(String),
    #[error("Cannot write to {}: please run the Zeal installer instead.", .0.display())]
    NotWritable(PathBuf),
    #[error("Another Zeal update is already in progress.")]
    Busy,
    #[error("Update installation failed: {0}")]
    Install(String),
    #[error("Update failed and was rolled back: {0}")]
    RolledBack(String),
}
