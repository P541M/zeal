//! Daemon control-token authentication and peer-PID ancestry checks (D18).

use rand::RngCore;
use rand::rngs::OsRng;
use std::collections::HashSet;
use std::fmt;
use std::sync::RwLock;
use subtle::ConstantTimeEq;

/// Maximum ancestor-walk depth to guard against malformed or cyclic process tables.
const MAX_ANCESTOR_DEPTH: usize = 64;

/// 256-bit random authentication token required in the IPC `Hello` handshake.
///
/// The token value is intentionally redacted in [`fmt::Debug`] output so it is
/// never accidentally logged or printed.
#[derive(Clone)]
pub struct ControlToken(String);

impl ControlToken {
    /// Generates a fresh cryptographically random 256-bit token encoded as
    /// 64 lowercase hexadecimal characters.
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        let mut hex = String::with_capacity(64);
        for b in bytes {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{b:02x}");
        }
        Self(hex)
    }

    /// Constructs a [`ControlToken`] from an existing hex string.
    #[must_use]
    pub fn from_hex(hex: String) -> Self {
        Self(hex)
    }

    /// Returns the hex string representation of the token.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Verifies `candidate` against this token using constant-time comparison.
    #[must_use]
    pub fn verify(&self, candidate: &str) -> bool {
        bool::from(self.0.as_bytes().ct_eq(candidate.as_bytes()))
    }
}

impl fmt::Debug for ControlToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ControlToken(<redacted>)")
    }
}

/// Thread-safe registry of PIDs spawned by the daemon (shells, external CLIs,
/// MCP servers) used to reject privileged IPC commands originating from any
/// descendant of a daemon-spawned process.
#[derive(Debug, Default)]
pub struct ChildPidRegistry {
    pids: RwLock<HashSet<u32>>,
}

impl ChildPidRegistry {
    /// Creates an empty [`ChildPidRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a daemon-spawned child PID.
    pub fn register_child(&self, pid: u32) {
        let mut guard = self
            .pids
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(pid);
    }

    /// Removes a previously registered child PID after it exits.
    pub fn unregister_child(&self, pid: u32) {
        let mut guard = self
            .pids
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(&pid);
    }

    /// Returns `true` if `peer_pid` is itself a registered child PID or has any
    /// registered child PID as an ancestor in the OS process tree.
    #[must_use]
    pub fn is_descendant(&self, peer_pid: u32) -> bool {
        let registered: HashSet<u32> = {
            let guard = self
                .pids
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.is_empty() {
                return false;
            }
            if guard.contains(&peer_pid) {
                return true;
            }
            guard.clone()
        };

        has_registered_ancestor(peer_pid, &registered)
    }
}

#[cfg(windows)]
fn has_registered_ancestor(peer_pid: u32, registered: &HashSet<u32>) -> bool {
    use std::collections::HashMap;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                // SAFETY: `self.0` is a valid snapshot handle owned by this guard.
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    // SAFETY: `CreateToolhelp32Snapshot` with `TH32CS_SNAPPROCESS` takes no pointers.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot.is_null() || snapshot == INVALID_HANDLE_VALUE {
        // Fail closed (D18): when daemon-spawned child PIDs are registered and we
        // cannot inspect the process tree, treat the peer as an unprivileged descendant.
        return !registered.is_empty();
    }
    let _guard = HandleGuard(snapshot);

    // SAFETY: `PROCESSENTRY32W` is a plain-old-data C struct; zero-init + setting `dwSize`
    // is the documented Win32 initialization protocol.
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;

    let mut parent_by_pid = HashMap::new();
    // SAFETY: `snapshot` is valid and `entry.dwSize` is initialized.
    let mut ok = unsafe { Process32FirstW(snapshot, &mut entry) };
    if ok == 0 {
        // Fail closed (D18) if snapshot enumeration fails unexpectedly.
        return !registered.is_empty();
    }
    while ok != 0 {
        parent_by_pid.insert(entry.th32ProcessID, entry.th32ParentProcessID);
        // SAFETY: `snapshot` is valid and `entry.dwSize` remains initialized.
        ok = unsafe { Process32NextW(snapshot, &mut entry) };
    }

    let mut current = peer_pid;
    let mut visited = HashSet::new();
    visited.insert(current);

    for _ in 0..MAX_ANCESTOR_DEPTH {
        let Some(&ppid) = parent_by_pid.get(&current) else {
            break;
        };
        if ppid == 0 || ppid == current || !visited.insert(ppid) {
            break;
        }
        if registered.contains(&ppid) {
            return true;
        }
        current = ppid;
    }

    false
}

#[cfg(target_os = "linux")]
fn has_registered_ancestor(peer_pid: u32, registered: &HashSet<u32>) -> bool {
    let mut current = peer_pid;
    let mut visited = HashSet::new();
    visited.insert(current);

    for _ in 0..MAX_ANCESTOR_DEPTH {
        let Some(ppid) = linux_parent_pid(current) else {
            break;
        };
        if ppid == 0 || ppid == current || !visited.insert(ppid) {
            break;
        }
        if registered.contains(&ppid) {
            return true;
        }
        current = ppid;
    }

    false
}

#[cfg(target_os = "linux")]
fn linux_parent_pid(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The comm field is enclosed in parentheses and may contain spaces or parens,
    // so locate the last `')'` before parsing fields: `<state> <ppid> ...`.
    let close_paren = stat.rfind(')')?;
    let rest = stat.get(close_paren + 1..)?.trim_start();
    let mut parts = rest.split_whitespace();
    let _state = parts.next()?;
    let ppid_str = parts.next()?;
    ppid_str.parse::<u32>().ok()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn has_registered_ancestor(_peer_pid: u32, registered: &HashSet<u32>) -> bool {
    // Fail closed (D18): macOS `proc_pidinfo` will replace this before Phase 1 spawns child processes.
    !registered.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_token_debug_is_redacted_and_verifies() {
        let token = ControlToken::generate();
        assert_eq!(token.as_str().len(), 64);
        assert!(token.as_str().bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(token.verify(token.as_str()));
        assert!(!token.verify(&"0".repeat(64)));

        let dbg = format!("{token:?}");
        assert_eq!(dbg, "ControlToken(<redacted>)");
        assert!(!dbg.contains(token.as_str()));
    }

    #[test]
    fn child_pid_registry_tracks_and_unregisters_pid() {
        let reg = ChildPidRegistry::new();
        let pid = std::process::id();
        assert!(!reg.is_descendant(pid));

        reg.register_child(pid);
        assert!(reg.is_descendant(pid));

        reg.unregister_child(pid);
        assert!(!reg.is_descendant(pid));
    }
}
