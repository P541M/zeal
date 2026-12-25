//! Plugin manifests, built-in presets, and mention syntax for Zeal.

pub mod catalog;
pub mod manifest;
pub mod mention;

pub use catalog::{Override, PluginCatalog};
pub use manifest::{MAX_MANIFEST_BYTES, ManifestError, MentionRule, Plugin, PluginCall};
pub use mention::{Found, Mention, find_mentions};
