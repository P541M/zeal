//! Daemon control-token authentication and peer-PID ancestry checks (D18).

use rand::RngCore;
use rand::rngs::OsRng;
use std::collections::{HashMap, HashSet};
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
    children: RwLock<HashMap<u32, Marker>>,
}

impl ChildPidRegistry {
    /// Creates an empty [`ChildPidRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a daemon-spawned child PID.
    pub fn register_child(&self, pid: u32) {
        let marker = Marker::attach(pid);
        let mut guard = self
            .children
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(pid, marker);
    }

    /// Removes a previously registered child PID after it exits.
    pub fn unregister_child(&self, pid: u32) {
        let mut guard = self
            .children
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(&pid);
    }

    /// Returns `true` if `peer_pid` is itself a registered child PID or descends from one.
    ///
    /// Also `true` if the peer cannot be inspected or no longer exists: it can have passed
    /// its connection on to any other process.
    ///
    /// On Linux and macOS, a process whose parent ended is only recognized while it stays in the
    /// process group or session of a registered child.
    #[must_use]
    pub fn is_descendant(&self, peer_pid: u32) -> bool {
        let guard = self
            .children
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_empty() {
            return false;
        }
        if guard.contains_key(&peer_pid) || guard.values().any(|marker| marker.covers(peer_pid)) {
            return true;
        }
        let registered: HashSet<u32> = guard.keys().copied().collect();
        drop(guard);

        let Some(processes) = ProcessTable::load() else {
            return true;
        };
        descends_from(peer_pid, &registered, |pid| processes.get(pid))
    }
}

/// How one process relates to others.
#[derive(Debug, Clone, Copy)]
struct ProcessInfo {
    parent: u32,
    /// Process group and session; `0` where the system has none.
    groups: [u32; 2],
    /// Only to be compared with the value of other processes.
    started: Option<u64>,
}

impl ProcessInfo {
    /// Whether this process cannot have started `child`, because it is younger: the parent
    /// of `child` ended and its ID was given to this process.
    fn is_younger_than(&self, child: &Self) -> bool {
        matches!((self.started, child.started), (Some(own), Some(other)) if own > other)
    }
}

fn descends_from(
    peer_pid: u32,
    registered: &HashSet<u32>,
    lookup: impl Fn(u32) -> Option<ProcessInfo>,
) -> bool {
    let Some(mut info) = lookup(peer_pid) else {
        return true;
    };
    let mut current = peer_pid;
    let mut visited = HashSet::from([peer_pid]);
    for _ in 0..MAX_ANCESTOR_DEPTH {
        if info.groups.iter().any(|group| registered.contains(group)) {
            return true;
        }
        let parent = lookup(info.parent);
        if parent.is_some_and(|parent| parent.is_younger_than(&info)) {
            return false;
        }
        if registered.contains(&info.parent) {
            return true;
        }
        if info.parent == 0 || info.parent == current || !visited.insert(info.parent) {
            return false;
        }
        current = info.parent;
        // A parent that ended says nothing about the process: this is normal for clients.
        let Some(parent) = parent else {
            return false;
        };
        info = parent;
    }
    // Too many ancestors to tell.
    true
}

/// Job object without limits that a registered child and everything it starts belong to. It
/// still tells where a process comes from after the processes in between ended.
#[cfg(windows)]
#[derive(Debug)]
struct Marker(Option<OwnedHandle>);

#[cfg(windows)]
impl Marker {
    fn attach(pid: u32) -> Self {
        use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW};
        use windows_sys::Win32::System::Threading::{PROCESS_SET_QUOTA, PROCESS_TERMINATE};

        // SAFETY: an unnamed job with default security needs no pointers.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        let attached = OwnedHandle::new(job).and_then(|job| {
            let process = open_process(pid, PROCESS_SET_QUOTA | PROCESS_TERMINATE)?;
            // SAFETY: both handles are valid for the duration of the call.
            (unsafe { AssignProcessToJobObject(job.0, process.0) } != 0).then_some(job)
        });
        if attached.is_none() {
            // The process can already have ended. Its parents are still checked.
            tracing::debug!(pid, "failed to mark a child process");
        }
        Self(attached)
    }

    /// Whether `pid` belongs to the marked child, or cannot be checked.
    fn covers(&self, pid: u32) -> bool {
        use windows_sys::Win32::System::JobObjects::IsProcessInJob;
        use windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION;

        let Some(job) = &self.0 else {
            return false;
        };
        let Some(process) = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION) else {
            return true;
        };
        let mut inside = 0;
        // SAFETY: both handles are valid and `inside` is writable.
        let ok = unsafe { IsProcessInJob(process.0, job.0, &mut inside) };
        ok == 0 || inside != 0
    }
}

#[cfg(windows)]
#[derive(Debug)]
struct OwnedHandle(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl OwnedHandle {
    fn new(handle: windows_sys::Win32::Foundation::HANDLE) -> Option<Self> {
        let valid =
            !handle.is_null() && handle != windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        valid.then_some(Self(handle))
    }
}

// SAFETY: kernel handles can be used from every thread.
#[cfg(windows)]
unsafe impl Send for OwnedHandle {}
// SAFETY: as above; no method changes the handle.
#[cfg(windows)]
unsafe impl Sync for OwnedHandle {}

#[cfg(windows)]
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: this value owns the valid handle.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(windows)]
fn open_process(pid: u32, access: u32) -> Option<OwnedHandle> {
    // SAFETY: the call takes no pointers.
    OwnedHandle::new(unsafe { windows_sys::Win32::System::Threading::OpenProcess(access, 0, pid) })
}

/// Other systems have no such mark.
#[cfg(not(windows))]
#[derive(Debug)]
struct Marker;

#[cfg(not(windows))]
impl Marker {
    fn attach(_pid: u32) -> Self {
        Self
    }

    fn covers(&self, _pid: u32) -> bool {
        false
    }
}

#[cfg(windows)]
struct ProcessTable(HashMap<u32, u32>);

#[cfg(windows)]
impl ProcessTable {
    fn load() -> Option<Self> {
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        };

        // SAFETY: `CreateToolhelp32Snapshot` with `TH32CS_SNAPPROCESS` takes no pointers.
        let snapshot =
            OwnedHandle::new(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) })?;
        // SAFETY: `PROCESSENTRY32W` is a plain-old-data C struct; zero-init + setting `dwSize`
        // is the documented Win32 initialization protocol.
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;

        let mut parents = HashMap::new();
        // SAFETY: `snapshot` is valid and `entry.dwSize` is initialized.
        let mut more = unsafe { Process32FirstW(snapshot.0, &mut entry) } != 0;
        while more {
            parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
            // SAFETY: as above.
            more = unsafe { Process32NextW(snapshot.0, &mut entry) } != 0;
        }
        (!parents.is_empty()).then_some(Self(parents))
    }

    fn get(&self, pid: u32) -> Option<ProcessInfo> {
        self.0.get(&pid).map(|&parent| ProcessInfo {
            parent,
            groups: [0; 2],
            started: start_time(pid),
        })
    }
}

#[cfg(windows)]
fn start_time(pid: u32) -> Option<u64> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let process = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let mut times = [FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    }; 4];
    let [created, exited, kernel, user] = &mut times;
    // SAFETY: the handle is valid and all four values are writable.
    let ok = unsafe { GetProcessTimes(process.0, created, exited, kernel, user) } != 0;
    ok.then(|| (u64::from(times[0].dwHighDateTime) << 32) | u64::from(times[0].dwLowDateTime))
}

#[cfg(target_os = "linux")]
struct ProcessTable;

#[cfg(target_os = "linux")]
impl ProcessTable {
    fn load() -> Option<Self> {
        Some(Self)
    }

    fn get(&self, pid: u32) -> Option<ProcessInfo> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The comm field is enclosed in parentheses and may contain spaces or parens, so
        // locate the last `')'` before parsing: `<state> <ppid> <pgrp> <session> ...`. The
        // start time is the 18th field after `<ppid>`.
        let mut fields = stat.get(stat.rfind(')')? + 1..)?.split_whitespace().skip(1);
        let mut next = || fields.next()?.parse::<u32>().ok();
        let (parent, groups) = (next()?, [next()?, next()?]);
        Some(ProcessInfo {
            parent,
            groups,
            started: fields.nth(15).and_then(|ticks| ticks.parse().ok()),
        })
    }
}

#[cfg(target_os = "macos")]
struct ProcessTable;

#[cfg(target_os = "macos")]
impl ProcessTable {
    fn load() -> Option<Self> {
        Some(Self)
    }

    fn get(&self, pid: u32) -> Option<ProcessInfo> {
        let pid = libc::pid_t::try_from(pid).ok()?;
        // SAFETY: the call takes no pointers.
        let session = u32::try_from(unsafe { libc::getsid(pid) }).ok()?;
        // SAFETY: the flavor fills this plain C struct.
        let full = unsafe { process_record::<libc::proc_bsdinfo>(pid, libc::PROC_PIDTBSDINFO) };
        if let Some(info) = full {
            return Some(ProcessInfo {
                parent: info.pbi_ppid,
                groups: [info.pbi_pgid, session],
                started: Some(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec),
            });
        }
        // Processes of other users, such as `login` in a terminal, only show this much.
        // SAFETY: as above.
        let short = unsafe {
            process_record::<libc::proc_bsdshortinfo>(pid, libc::PROC_PIDT_SHORTBSDINFO)
        }?;
        Some(ProcessInfo {
            parent: short.pbsi_ppid,
            groups: [short.pbsi_pgid, session],
            started: None,
        })
    }
}

/// Reads one record about a process, or nothing if the system does not fill all of it.
///
/// # Safety
///
/// `T` must be the plain C struct that belongs to `flavor`.
#[cfg(target_os = "macos")]
unsafe fn process_record<T>(pid: libc::pid_t, flavor: libc::c_int) -> Option<T> {
    let mut record = std::mem::MaybeUninit::<T>::zeroed();
    let size = libc::c_int::try_from(std::mem::size_of::<T>()).ok()?;
    // SAFETY: `record` is writable for `size` bytes.
    let written = unsafe { libc::proc_pidinfo(pid, flavor, 0, record.as_mut_ptr().cast(), size) };
    // SAFETY: a plain C struct, which the system has filled completely.
    (written == size).then(|| unsafe { record.assume_init() })
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
struct ProcessTable;

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
impl ProcessTable {
    /// The process table is not read on this system yet, so every peer is unprivileged while
    /// a child runs (D18).
    fn load() -> Option<Self> {
        None
    }

    fn get(&self, _pid: u32) -> Option<ProcessInfo> {
        None
    }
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

    #[test]
    fn descent_follows_parents_and_groups_and_distrusts_missing_peers() {
        let info = |parent, group, session| ProcessInfo {
            parent,
            groups: [group, session],
            started: None,
        };
        // 100 is the registered shell.
        let processes = HashMap::from([
            (1, info(0, 1, 1)),
            (50, info(1, 50, 50)),
            (51, info(50, 51, 50)),
            (52, info(999, 0, 0)),
            (100, info(60, 100, 100)),
            (110, info(100, 110, 110)),
            (111, info(110, 111, 111)),
            // Its parent ended, so it was given to init.
            (120, info(1, 120, 100)),
        ]);
        let registered = HashSet::from([100]);
        let descends = |pid| descends_from(pid, &registered, |pid| processes.get(&pid).copied());
        assert!(descends(110) && descends(111));
        assert!(descends(120));
        assert!(descends(777), "a peer that is gone");
        assert!(!descends(50) && !descends(51));
        assert!(!descends(52), "a client whose parent ended");

        // The parent of a client ended, and the shell got its ID.
        let aged = |parent, started| ProcessInfo {
            started: Some(started),
            ..info(parent, 0, 0)
        };
        let reused = |pid| match pid {
            100 => Some(aged(60, 20)),
            200 => Some(aged(100, 10)),
            201 => Some(aged(100, 20)),
            _ => None,
        };
        assert!(!descends_from(200, &registered, reused));
        assert!(descends_from(201, &registered, reused));

        let chain = |pid: u32| Some(info(pid + 1, 0, 0));
        assert!(
            descends_from(1000, &registered, chain),
            "more ancestors than are checked"
        );
    }

    /// Shell that waits for a process it started, and the ID of that process.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn shell_with_child(own_group: bool) -> (std::process::Child, u32) {
        use std::io::BufRead;
        use std::os::unix::process::CommandExt;

        let mut command = std::process::Command::new("sh");
        command
            .args(["-c", "sleep 60 & echo $!; wait"])
            .stdout(std::process::Stdio::piped());
        if own_group {
            command.process_group(0);
        }
        let mut shell = command.spawn().expect("spawn");
        let mut line = String::new();
        std::io::BufReader::new(shell.stdout.take().expect("stdout"))
            .read_line(&mut line)
            .expect("read");
        (shell, line.trim().parse().expect("process ID"))
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn only_processes_of_a_registered_shell_are_recognized() {
        // The first process is known by its parent alone, the second by its group once its
        // parent ended.
        let (mut shell, child) = shell_with_child(false);
        let (mut ended, orphan) = shell_with_child(true);
        let reg = ChildPidRegistry::new();
        reg.register_child(shell.id());
        let child_recognized = reg.is_descendant(child);
        let client_recognized = reg.is_descendant(std::process::id());
        let other_recognized = reg.is_descendant(orphan);
        reg.register_child(ended.id());
        ended.kill().expect("kill");
        ended.wait().expect("wait");
        let orphan_recognized = reg.is_descendant(orphan);

        let _ = shell.kill();
        let _ = shell.wait();
        let _ = std::process::Command::new("kill")
            .args([child.to_string(), orphan.to_string()])
            .status();
        assert!(child_recognized);
        assert!(!client_recognized, "a client while an agent runs");
        assert!(!other_recognized);
        assert!(orphan_recognized);
    }

    /// Process that stays until its stdin closes.
    #[cfg(windows)]
    fn waiting_child() -> std::process::Child {
        std::process::Command::new("cmd")
            .args(["/D", "/Q", "/K"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("spawn")
    }

    #[cfg(windows)]
    #[test]
    fn a_process_is_recognized_after_its_parent_ended() {
        use std::io::{BufRead, BufReader, Write};

        let reg = ChildPidRegistry::new();
        let mut other = waiting_child();
        let mut shell = waiting_child();
        reg.register_child(shell.id());
        // The shell starts a process that reports its own ID, and then ends.
        let mut input = shell.stdin.take().expect("stdin");
        let script = "'CHILD='+$PID; Start-Sleep 60";
        writeln!(
            input,
            "start /b powershell -NoProfile -NonInteractive -Command \"{script}\" < NUL"
        )
        .expect("write");
        let output = BufReader::new(shell.stdout.take().expect("stdout"));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                // The shell writes its prompt to the same line.
                if let Some(Ok(pid)) = line.split("CHILD=").nth(1).map(|id| id.trim().parse()) {
                    let _ = tx.send(pid);
                    return;
                }
            }
        });
        let orphan = rx
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("the process did not report its ID");
        shell.kill().expect("kill");
        shell.wait().expect("wait");

        let recognized = reg.is_descendant(orphan);
        let other_recognized = reg.is_descendant(other.id());
        let gone_recognized = reg.is_descendant(shell.id());
        reg.unregister_child(shell.id());
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/PID", &orphan.to_string()])
            .output();
        let _ = other.kill();
        let _ = other.wait();
        assert!(recognized);
        assert!(!other_recognized);
        assert!(gone_recognized);
    }
}
