//! The Windows AppContainer: which folders one is given, and under which names. What calls the
//! system is in [`win`].
//!
//! A container has no network capability, and can use only what grants it one of its custom
//! capabilities: one per folder and right, plus [`NET_CAPABILITY`] for the pipe of the proxy.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeal_protocol::SandboxMode;

use crate::SandboxError;
use crate::policy::SandboxPolicy;

#[cfg(windows)]
mod win;

#[cfg(windows)]
pub use win::{GrantLedger, remove_stale_profiles};
#[cfg(windows)]
pub(crate) use win::{
    OwnedProfile, connect_pipe, is_launcher_process, launch_argv, listen_pipe, run_container,
};

/// The capability that opens the pipe of the proxy.
pub const NET_CAPABILITY: &str = "zeal.net";

/// What the names of the profiles and capabilities of Zeal start with.
pub(crate) const PREFIX: &str = "zeal.";

/// The container that the launcher is to create, or, with `inner`, that it runs in.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerSpec {
    /// The name of the profile, one per run.
    pub name: String,
    /// The names of the capabilities of the container.
    pub capabilities: Vec<String>,
    pub inner: bool,
}

/// What a container may do in a folder that it is given.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GrantRight {
    #[serde(rename = "rw")]
    ReadWrite,
    #[serde(rename = "ro")]
    ReadOnly,
}

/// Whether this system can run a container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContainerCheck {
    pub available: bool,
    /// Whether the `NUL` device can be opened in one. `git` and Git Bash need it.
    pub nul_device: bool,
}

/// Runs a container once to see whether this system can. The answer is kept.
#[must_use]
pub fn check_container() -> ContainerCheck {
    #[cfg(windows)]
    {
        win::check_container()
    }
    #[cfg(not(windows))]
    {
        ContainerCheck {
            available: false,
            nul_device: false,
        }
    }
}

/// Whether `name` is that of a profile: `prefix` and sixteen hexadecimal digits.
pub(crate) fn is_profile_name(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|rest| {
        rest.len() == 16
            && rest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// The path as Windows compares it: in lower case, with `\` and without the `\\?\` prefix.
fn normalized(path: &Path) -> String {
    let text = path.to_string_lossy().replace('/', "\\").to_lowercase();
    let text = match text.strip_prefix(r"\\?\unc\") {
        Some(share) => format!(r"\\{share}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(&text).to_string(),
    };
    text.trim_end_matches('\\').to_string()
}

/// The name of the capability that stands for `right` on `path`.
#[must_use]
pub fn capability_name(path: &Path, right: GrantRight) -> String {
    let right = match right {
        GrantRight::ReadWrite => "rw",
        GrantRight::ReadOnly => "ro",
    };
    let hash: String = Sha256::digest(normalized(path).as_bytes())
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{PREFIX}fs.{right}.{hash}")
}

/// Whether `path` is `root` or lies below it. Both are [`normalized`].
fn within(path: &str, root: &str) -> bool {
    path.strip_prefix(root)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
}

/// Whether the folder is a whole drive or share.
fn is_drive(path: &str) -> bool {
    let (rest, names) = match path.strip_prefix(r"\\") {
        Some(share) => (share, 2),
        None => (path, 1),
    };
    rest.split('\\').filter(|part| !part.is_empty()).count() <= names
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Root {
    /// The workspace and the temporary directory, which win over a denied path around them.
    Own,
    /// From the settings or of an agent: left closed below a denied path.
    Other,
    Launcher,
}

/// The folders and files that the container of `policy` is given, and with which right.
///
/// The paths must have no links in them: the rules compare them as they are, and the same
/// paths are then granted. Refuses the whole plan if one root would open too much.
pub fn plan_grants(
    policy: &SandboxPolicy,
    launcher: &Path,
    home: &Path,
    windir: &Path,
) -> Result<Vec<(PathBuf, GrantRight)>, SandboxError> {
    let state = policy
        .state_dir
        .as_deref()
        .map(normalized)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| refused("app_container needs a state directory".to_string()))?;
    let home = normalized(home);
    let windir = normalized(windir);
    let denied: Vec<(&PathBuf, String)> = policy
        .denied_read_paths
        .iter()
        .map(|path| (path, normalized(path)))
        .filter(|(_, text)| !text.is_empty())
        .collect();

    let writing = policy.mode == SandboxMode::WorkspaceWrite;
    let workspace_right = if writing {
        GrantRight::ReadWrite
    } else {
        GrantRight::ReadOnly
    };
    let extra: &[PathBuf] = if writing {
        &policy.extra_writable_roots
    } else {
        &[]
    };
    let own = [
        (&policy.workspace_root, workspace_right, Root::Own),
        (&policy.temp_dir, GrantRight::ReadWrite, Root::Own),
    ];
    let others = extra
        .iter()
        .chain(&policy.always_writable_roots)
        .map(|path| (path, GrantRight::ReadWrite, Root::Other))
        .chain(
            policy
                .app_container_read_roots
                .iter()
                .map(|path| (path, GrantRight::ReadOnly, Root::Other)),
        )
        .filter(|(path, ..)| !path.as_os_str().is_empty());
    let launcher = launcher.to_path_buf();
    let all = own.into_iter().chain(others).chain(std::iter::once((
        &launcher,
        GrantRight::ReadOnly,
        Root::Launcher,
    )));

    let mut grants: Vec<(String, PathBuf, GrantRight)> = Vec::new();
    for (path, right, kind) in all {
        let text = normalized(path);
        let shown = path.display();
        if is_drive(&text) {
            return Err(refused(format!("'{shown}' is a whole drive")));
        }
        if within(&home, &text) {
            return Err(refused(format!("'{shown}' contains the user folder")));
        }
        if within(&text, &windir) || within(&windir, &text) {
            return Err(refused(format!("'{shown}' is part of Windows")));
        }
        if within(&state, &text) || (kind != Root::Launcher && within(&text, &state)) {
            return Err(refused(format!("'{shown}' would open the state directory")));
        }
        if let Some((secret, _)) = denied.iter().find(|(_, secret)| within(secret, &text)) {
            return Err(refused(format!(
                "'{shown}' contains '{}', which is denied",
                secret.display()
            )));
        }
        if kind == Root::Other && denied.iter().any(|(_, secret)| within(&text, secret)) {
            continue;
        }
        match grants.iter_mut().find(|(known, ..)| *known == text) {
            Some(grant) if right == GrantRight::ReadWrite => grant.2 = right,
            Some(_) => {}
            None => grants.push((text, path.clone(), right)),
        }
    }
    Ok(grants
        .into_iter()
        .map(|(_, path, right)| (path, right))
        .collect())
}

fn refused(reason: String) -> SandboxError {
    SandboxError::InvalidPolicy(format!("app_container: {reason}"))
}
