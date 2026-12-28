//! The calls into Windows: the file permissions and their record, the profiles, the process in
//! a container and the pipe that leads out of it. Every handle, SID and buffer that the system
//! gives out is owned by a guard.

use std::ffi::{OsStr, OsString, c_void};
use std::fs::File;
use std::io::{self, Write};
use std::mem::{size_of, size_of_val};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::net::windows::named_pipe::{NamedPipeClient, NamedPipeServer};
use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_ACCESS_DENIED, ERROR_PIPE_BUSY, GetLastError,
    HANDLE, INVALID_HANDLE_VALUE, LocalFree, WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    ConvertStringSidToSidW, EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW,
    SDDL_REVISION_1, SE_FILE_OBJECT, SetEntriesInAclW, SetNamedSecurityInfoW, TRUSTEE_IS_SID,
    TRUSTEE_IS_UNKNOWN,
};
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeleteAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
    DACL_SECURITY_INFORMATION, DeleteAce, DeriveCapabilitySidsFromName, EqualSid, FreeSid, GetAce,
    GetAclInformation, GetSecurityDescriptorControl, GetTokenInformation,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED,
    SECURITY_ATTRIBUTES, SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, DELETE, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_FIRST_PIPE_INSTANCE,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_OVERLAPPED, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ,
    FILE_GENERIC_WRITE, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, GetFileInformationByHandle,
    GetFinalPathNameByHandleW, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Console::{
    GetConsoleCP, GetConsoleMode, GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
    STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::Pipes::{
    CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_MESSAGE, PIPE_UNLIMITED_INSTANCES, SetNamedPipeHandleState,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CreateMutexW, CreateProcessW, DETACHED_PROCESS,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
    GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    OpenMutexW, OpenProcess, OpenProcessToken, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, PROCESS_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW, ReleaseMutex, ResumeThread,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject,
};

use super::{
    ContainerCheck, ContainerSpec, GrantRight, NET_CAPABILITY, PREFIX, capability_name,
    is_profile_name, normalized, plan_grants,
};
use crate::SandboxError;
use crate::exec::{ExecSpec, exec_args};
use crate::policy::SandboxPolicy;

/// Inherited by files and by folders.
const INHERIT: u8 = 0x3;
const ALLOW_ACE: u8 = 0;
/// All application packages, which Windows lets read its own folders and `Program Files`.
const ALL_PACKAGES: &str = "S-1-15-2-1";
/// Read and write a pipe, but not create an instance of it.
const PIPE_CLIENT_ACCESS: u32 = FILE_GENERIC_READ | FILE_WRITE_DATA | FILE_WRITE_ATTRIBUTES;
const SE_GROUP_ENABLED: u32 = 0x4;
/// How long the record is waited for, and the run that checks the system.
const PATIENCE: Duration = Duration::from_secs(60);

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

fn last_error(what: &str) -> io::Error {
    let error = io::Error::last_os_error();
    io::Error::new(error.kind(), format!("{what}: {error}"))
}

fn win32_error(what: &str, code: u32) -> io::Error {
    let error = io::Error::from_raw_os_error(code as i32);
    io::Error::new(error.kind(), format!("{what}: {error}"))
}

/// Takes over a handle that the system gave out.
fn owned(handle: HANDLE, what: &str) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(last_error(what));
    }
    // SAFETY: a handle that was just created or opened, and that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle.cast()) })
}

/// Memory that the system allocated with `LocalAlloc`.
struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: allocated by the system for the caller, and freed once.
            unsafe {
                LocalFree(self.0);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Named mutexes
// ---------------------------------------------------------------------------

/// A named mutex, which exists as long as some process has it open.
struct Mutex(OwnedHandle);

impl Mutex {
    fn create(name: &str) -> io::Result<Self> {
        let name = wide(name);
        // SAFETY: the name ends in zero; the default security applies.
        let handle = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
        owned(handle, "CreateMutexW").map(Self)
    }

    fn exists(name: &str) -> bool {
        const SYNCHRONIZE: u32 = 0x0010_0000;
        let name = wide(name);
        // SAFETY: the name ends in zero.
        let handle = unsafe { OpenMutexW(SYNCHRONIZE, 0, name.as_ptr()) };
        // SAFETY: reads the error of the call above.
        let denied = handle.is_null() && unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
        owned(handle, "OpenMutexW").is_ok() || denied
    }

    /// Waits until this thread has the mutex.
    fn lock(&self) -> io::Result<Locked<'_>> {
        let millis = u32::try_from(PATIENCE.as_millis()).unwrap_or(u32::MAX);
        // SAFETY: an open mutex handle.
        match unsafe { WaitForSingleObject(self.0.as_raw_handle().cast(), millis) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Locked(self)),
            _ => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the record of file permissions is in use",
            )),
        }
    }
}

struct Locked<'a>(&'a Mutex);

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        // SAFETY: this thread has the mutex; the guard cannot move to another one.
        unsafe {
            ReleaseMutex(self.0.0.as_raw_handle().cast());
        }
    }
}

// ---------------------------------------------------------------------------
// SIDs
// ---------------------------------------------------------------------------

/// The SIDs of a capability name. The system allocates two lists and every SID in them.
struct Capability {
    groups: *mut PSID,
    group_count: u32,
    sids: *mut PSID,
    sid_count: u32,
}

impl Capability {
    fn derive(name: &str) -> io::Result<Self> {
        let wide_name = wide(name);
        let mut capability = Self {
            groups: null_mut(),
            group_count: 0,
            sids: null_mut(),
            sid_count: 0,
        };
        // SAFETY: the name ends in zero and the four out pointers are valid.
        let ok = unsafe {
            DeriveCapabilitySidsFromName(
                wide_name.as_ptr(),
                &mut capability.groups,
                &mut capability.group_count,
                &mut capability.sids,
                &mut capability.sid_count,
            )
        };
        if ok == 0 || capability.sid_count == 0 || capability.sids.is_null() {
            return Err(last_error("DeriveCapabilitySidsFromName"));
        }
        Ok(capability)
    }

    fn sid(&self) -> PSID {
        // SAFETY: `derive` made sure that the list has an entry.
        unsafe { *self.sids }
    }
}

impl Drop for Capability {
    fn drop(&mut self) {
        for (list, count) in [(self.groups, self.group_count), (self.sids, self.sid_count)] {
            if list.is_null() {
                continue;
            }
            for index in 0..count as usize {
                // SAFETY: the system gave `count` SIDs in this list.
                drop(Local(unsafe { *list.add(index) }));
            }
            drop(Local(list.cast()));
        }
    }
}

fn sid_text(sid: PSID) -> io::Result<String> {
    let mut text: *mut u16 = null_mut();
    // SAFETY: a valid SID and out pointer.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return Err(last_error("ConvertSidToStringSidW"));
    }
    let _guard = Local(text.cast());
    // SAFETY: the system ends the text with zero.
    let len = (0..).take_while(|i| unsafe { *text.add(*i) } != 0).count();
    // SAFETY: the `len` units before the zero.
    Ok(String::from_utf16_lossy(unsafe {
        std::slice::from_raw_parts(text, len)
    }))
}

/// The SID of the user of this process.
fn user_sid() -> io::Result<String> {
    let mut token: HANDLE = null_mut();
    // SAFETY: the pseudo handle of this process and a valid out pointer.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(last_error("OpenProcessToken"));
    }
    let token = owned(token, "OpenProcessToken")?;
    // Aligned for the structure at its start.
    let mut buffer = [0u64; 32];
    let mut len = 0;
    // SAFETY: the buffer is as long as it is said to be.
    let ok = unsafe {
        GetTokenInformation(
            token.as_raw_handle().cast(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut len,
        )
    };
    if ok == 0 {
        return Err(last_error("GetTokenInformation"));
    }
    // SAFETY: the call filled the buffer with a `TOKEN_USER` and the SID that it points to.
    sid_text(unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid })
}

// ---------------------------------------------------------------------------
// File permissions
// ---------------------------------------------------------------------------

/// A file or folder that is held open, so that it cannot be moved or replaced meanwhile.
struct Pinned {
    _handle: File,
    directory: bool,
    volume: u32,
    index: u64,
}

/// What [`Pinned::open`] fails with if the path leads through a link.
const LINKED: io::ErrorKind = io::ErrorKind::InvalidData;

impl Pinned {
    /// Opens `path`, which must have no link in it.
    fn open(path: &Path) -> io::Result<Self> {
        // Without `FILE_SHARE_DELETE`, and with a right that sharing is checked for.
        let handle = std::fs::OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let raw: HANDLE = handle.as_raw_handle().cast();
        // SAFETY: plain data that the call fills.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: an open handle and a valid out pointer.
        if unsafe { GetFileInformationByHandle(raw, &mut info) } == 0 {
            return Err(last_error("GetFileInformationByHandle"));
        }
        let link = info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0;
        let mut buffer = vec![0u16; 32 * 1024];
        // SAFETY: the buffer is as long as it is said to be.
        let len =
            unsafe { GetFinalPathNameByHandleW(raw, buffer.as_mut_ptr(), buffer.len() as u32, 0) }
                as usize;
        if len == 0 || len >= buffer.len() {
            return Err(last_error("GetFinalPathNameByHandleW"));
        }
        let real = PathBuf::from(OsString::from_wide(&buffer[..len]));
        if link || normalized(&real) != normalized(path) {
            return Err(io::Error::new(LINKED, "the path leads through a link"));
        }
        Ok(Self {
            _handle: handle,
            directory: info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0,
            volume: info.dwVolumeSerialNumber,
            index: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        })
    }
}

/// The access list of a file or folder.
struct Dacl {
    descriptor: Local,
    /// Points into `descriptor`. Null lets everyone do everything.
    acl: *mut ACL,
}

impl Dacl {
    fn read(path: &[u16]) -> io::Result<Self> {
        let mut acl: *mut ACL = null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: the path ends in zero and the out pointers are valid.
        let code = unsafe {
            GetNamedSecurityInfoW(
                path.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut acl,
                null_mut(),
                &mut descriptor,
            )
        };
        if code != 0 {
            return Err(win32_error("GetNamedSecurityInfoW", code));
        }
        Ok(Self {
            descriptor: Local(descriptor),
            acl,
        })
    }

    /// Writes `acl` to `path`, and keeps whether the list inherits.
    fn write(&self, path: &[u16], acl: *const ACL) -> io::Result<()> {
        let (mut control, mut revision) = (0, 0);
        // SAFETY: the descriptor that was read, and valid out pointers.
        if unsafe { GetSecurityDescriptorControl(self.descriptor.0, &mut control, &mut revision) }
            == 0
        {
            return Err(last_error("GetSecurityDescriptorControl"));
        }
        let mut what = DACL_SECURITY_INFORMATION;
        if control & SE_DACL_PROTECTED != 0 {
            what |= PROTECTED_DACL_SECURITY_INFORMATION;
        }
        // SAFETY: the path ends in zero and `acl` is a valid list.
        let code = unsafe {
            SetNamedSecurityInfoW(
                path.as_ptr(),
                SE_FILE_OBJECT,
                what,
                null_mut(),
                null_mut(),
                acl,
                null(),
            )
        };
        if code != 0 {
            return Err(win32_error("SetNamedSecurityInfoW", code));
        }
        Ok(())
    }

    /// The entries that allow something: their position, flags, rights and SID.
    fn allowed(&self) -> io::Result<Vec<(u32, u8, u32, PSID)>> {
        if self.acl.is_null() {
            return Ok(Vec::new());
        }
        let size = self.size()?;
        let mut entries = Vec::new();
        for position in 0..size.AceCount {
            let mut ace: *mut c_void = null_mut();
            // SAFETY: `position` is below the number of entries of the list.
            if unsafe { GetAce(self.acl, position, &mut ace) } == 0 {
                return Err(last_error("GetAce"));
            }
            // SAFETY: every entry starts with a header.
            let header = unsafe { &*ace.cast::<ACE_HEADER>() };
            if header.AceType == ALLOW_ACE {
                let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
                // SAFETY: an entry of this type holds the rights and then the SID.
                let (mask, sid) =
                    unsafe { ((*ace).Mask, (&raw mut (*ace).SidStart).cast::<c_void>()) };
                entries.push((position, header.AceFlags, mask, sid));
            }
        }
        Ok(entries)
    }

    fn size(&self) -> io::Result<ACL_SIZE_INFORMATION> {
        // SAFETY: plain data that the call fills.
        let mut size: ACL_SIZE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid list and a buffer of the size of this class.
        let ok = unsafe {
            GetAclInformation(
                self.acl,
                (&raw mut size).cast(),
                size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        };
        if ok == 0 {
            return Err(last_error("GetAclInformation"));
        }
        Ok(size)
    }

    /// The positions of the entries that [`grant`](GrantLedger::grant) makes for `sid`.
    fn entries_of(&self, sid: PSID, mask: u32, flags: u8) -> io::Result<Vec<u32>> {
        Ok(self
            .allowed()?
            .into_iter()
            // SAFETY: both point to valid SIDs.
            .filter(|(_, f, m, s)| *f == flags && *m == mask && unsafe { EqualSid(*s, sid) } != 0)
            .map(|(position, ..)| position)
            .collect())
    }

    /// Whether all containers may already do `mask` here, and below if this is a folder.
    fn open_to_all_packages(&self, mask: u32, inherit: u8) -> io::Result<bool> {
        let text = wide(ALL_PACKAGES);
        let mut sid: PSID = null_mut();
        // SAFETY: the text ends in zero and the out pointer is valid.
        if unsafe { ConvertStringSidToSidW(text.as_ptr(), &mut sid) } == 0 {
            return Err(last_error("ConvertStringSidToSidW"));
        }
        let _guard = Local(sid);
        Ok(self.allowed()?.into_iter().any(|(_, flags, m, s)| {
            flags & inherit == inherit
                && m & mask == mask
                // SAFETY: both point to valid SIDs.
                && unsafe { EqualSid(s, sid) } != 0
        }))
    }
}

fn mask(right: GrantRight) -> u32 {
    let read = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
    match right {
        GrantRight::ReadWrite => read | FILE_GENERIC_WRITE | DELETE,
        GrantRight::ReadOnly => read,
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Record {
    entries: Vec<Entry>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    path: PathBuf,
    right: GrantRight,
    /// Which file or folder the path named.
    volume: u32,
    index: u64,
}

/// The record of the file permissions that Zeal added, in `<dir>/acl_grants.json`. It is
/// written before each change, so that `zeal sandbox revoke` can undo all of them.
pub struct GrantLedger {
    file: PathBuf,
    /// Keeps other processes, and other ledgers of this one, out of the record.
    lock: Mutex,
}

impl GrantLedger {
    pub fn open(dir: &Path) -> Result<Self, SandboxError> {
        std::fs::create_dir_all(dir)?;
        let file = dir.join("acl_grants.json");
        let hash: String = Sha256::digest(normalized(&file).as_bytes())
            .iter()
            .take(16)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let lock = Mutex::create(&format!(r"Global\{PREFIX}ledger.{hash}"))?;
        Ok(Self { file, lock })
    }

    fn load(&self) -> io::Result<Record> {
        match std::fs::read(&self.file) {
            Ok(text) => serde_json::from_slice(&text).map_err(|err| {
                io::Error::other(format!("cannot read '{}': {err}", self.file.display()))
            }),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Record::default()),
            Err(err) => Err(err),
        }
    }

    /// Replaces the record, which is on the disk when this returns.
    fn save(&self, record: &Record) -> io::Result<()> {
        let new = self.file.with_extension("json.new");
        let mut file = File::create(&new)?;
        file.write_all(&serde_json::to_vec_pretty(record)?)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&new, &self.file)
    }

    /// Lets the containers that get the capability for `path` and `right` use it. `path` must
    /// have no link in it. A folder passes the permission on to all that it holds.
    pub fn grant(&mut self, path: &Path, right: GrantRight) -> Result<(), SandboxError> {
        self.add(path, right).map_err(|err| {
            SandboxError::SetupFailed(format!(
                "app_container: cannot give access to '{}': {err}",
                path.display()
            ))
        })
    }

    fn add(&mut self, path: &Path, right: GrantRight) -> io::Result<()> {
        let _locked = self.lock.lock()?;
        let pinned = Pinned::open(path)?;
        let name = wide(path);
        let dacl = Dacl::read(&name)?;
        let capability = Capability::derive(&capability_name(path, right))?;
        let inherit = if pinned.directory { INHERIT } else { 0 };
        if dacl.acl.is_null()
            || !dacl
                .entries_of(capability.sid(), mask(right), inherit)?
                .is_empty()
            || (right == GrantRight::ReadOnly && dacl.open_to_all_packages(mask(right), inherit)?)
        {
            return Ok(());
        }

        // The record comes first: a stop between the two leaves an entry too many in it.
        let mut record = self.load()?;
        // Such as the folders of sessions that ended.
        record.entries.retain(|entry| !is_gone(&entry.path));
        let entry = Entry {
            path: path.to_path_buf(),
            right,
            volume: pinned.volume,
            index: pinned.index,
        };
        if !record.entries.contains(&entry) {
            record.entries.push(entry);
        }
        self.save(&record)?;

        // SAFETY: plain data; every field that matters is set below.
        let mut access: EXPLICIT_ACCESS_W = unsafe { std::mem::zeroed() };
        access.grfAccessPermissions = mask(right);
        access.grfAccessMode = GRANT_ACCESS;
        access.grfInheritance = u32::from(inherit);
        access.Trustee.TrusteeForm = TRUSTEE_IS_SID;
        access.Trustee.TrusteeType = TRUSTEE_IS_UNKNOWN;
        access.Trustee.ptstrName = capability.sid().cast();
        let mut merged: *mut ACL = null_mut();
        // SAFETY: one entry whose SID lives until the end of the call, and a valid list.
        let code = unsafe { SetEntriesInAclW(1, &access, dacl.acl, &mut merged) };
        if code != 0 {
            return Err(win32_error("SetEntriesInAclW", code));
        }
        let _merged = Local(merged.cast());
        dacl.write(&name, merged)
    }

    /// Removes the permissions of the record, and nothing else. What could not be removed
    /// stays in it, except entries of files and folders that were replaced: those are only
    /// reported, because no later try can succeed.
    pub fn revoke_all(&mut self) -> Vec<(PathBuf, Result<(), String>)> {
        let failed = |err: io::Error| vec![(self.file.clone(), Err(err.to_string()))];
        let _locked = match self.lock.lock() {
            Ok(locked) => locked,
            Err(err) => return failed(err),
        };
        let record = match self.load() {
            Ok(record) => record,
            Err(err) => return failed(err),
        };
        if record.entries.is_empty() {
            return Vec::new();
        }
        let mut results = Vec::new();
        let mut kept = Record::default();
        for entry in record.entries {
            let path = entry.path.clone();
            let result = match remove(&entry) {
                Ok(Removal::Done) => Ok(()),
                Ok(Removal::Replaced(what)) => Err(format!(
                    "not touched: {what}. If the one that had the permission was moved, it \
                     still has it"
                )),
                Err(err) => {
                    kept.entries.push(entry);
                    Err(format!("not removed, run this again later: {err}"))
                }
            };
            results.push((path, result));
        }
        if let Err(err) = self.save(&kept) {
            results.extend(failed(err));
        }
        results
    }
}

/// Whether there is nothing at `path`, on a drive that is there.
fn is_gone(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|err| err.kind() == io::ErrorKind::NotFound)
        && path.ancestors().last().is_some_and(Path::is_dir)
}

enum Removal {
    Done,
    /// The path names something else now. Says what.
    Replaced(String),
}

/// Takes the entry of the record off its file or folder, if that is still the same one.
fn remove(entry: &Entry) -> io::Result<Removal> {
    if is_gone(&entry.path) {
        return Ok(Removal::Done);
    }
    let pinned = match Pinned::open(&entry.path) {
        Ok(pinned) => pinned,
        Err(err) if err.kind() == LINKED => return Ok(Removal::Replaced(err.to_string())),
        Err(err) => return Err(err),
    };
    if (pinned.volume, pinned.index) != (entry.volume, entry.index) {
        let what = "it is a different file or folder now";
        return Ok(Removal::Replaced(what.to_string()));
    }
    let name = wide(&entry.path);
    let dacl = Dacl::read(&name)?;
    if dacl.acl.is_null() {
        return Ok(Removal::Done);
    }
    let capability = Capability::derive(&capability_name(&entry.path, entry.right))?;
    let inherit = if pinned.directory { INHERIT } else { 0 };
    let positions = dacl.entries_of(capability.sid(), mask(entry.right), inherit)?;
    if positions.is_empty() {
        return Ok(Removal::Done);
    }
    // A copy of the list, to take the entries out of.
    let size = dacl.size()?;
    let len = (size.AclBytesInUse + size.AclBytesFree) as usize;
    let mut copy = vec![0u32; len.div_ceil(4)];
    // SAFETY: the list is `len` bytes long, and the copy at least as long.
    unsafe {
        std::ptr::copy_nonoverlapping(dacl.acl.cast::<u8>(), copy.as_mut_ptr().cast(), len);
    }
    let acl = copy.as_mut_ptr().cast::<ACL>();
    for position in positions.into_iter().rev() {
        // SAFETY: a valid list with this entry; later positions were removed first.
        if unsafe { DeleteAce(acl, position) } == 0 {
            return Err(last_error("DeleteAce"));
        }
    }
    dacl.write(&name, acl)?;
    Ok(Removal::Done)
}

// ---------------------------------------------------------------------------
// Profiles
// ---------------------------------------------------------------------------

fn new_profile_name(prefix: &str) -> String {
    let id = uuid::Uuid::new_v4().simple().to_string();
    // The end of the identifier is all random.
    format!("{prefix}{}", &id[16..])
}

fn owner_of(name: &str) -> String {
    format!(r"Global\{name}.owner")
}

/// The claim on a profile name. The profile is deleted with it, whoever made it.
pub(crate) struct OwnedProfile {
    name: String,
    /// While it is open, [`remove_stale_profiles`] leaves the profile alone.
    _owner: Mutex,
}

impl OwnedProfile {
    /// Claims `name` before there is a profile.
    fn claim(name: &str) -> io::Result<Self> {
        Ok(Self {
            name: name.to_string(),
            _owner: Mutex::create(&owner_of(name))?,
        })
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// Creates the profile and returns its SID.
    fn create(&self) -> io::Result<Sid> {
        create_profile(&self.name)
    }
}

impl Drop for OwnedProfile {
    fn drop(&mut self) {
        delete_profile(&self.name);
    }
}

/// Creates the profile and returns its SID.
fn create_profile(name: &str) -> io::Result<Sid> {
    const ALREADY_EXISTS: i32 = 0x8007_00B7_u32 as i32;
    let name = wide(name);
    let text = wide("Zeal sandbox");
    let mut sid = Sid(null_mut());
    // SAFETY: the texts end in zero, there are no capabilities, and the out pointer is
    // valid.
    let mut code = unsafe {
        CreateAppContainerProfile(
            name.as_ptr(),
            text.as_ptr(),
            text.as_ptr(),
            null(),
            0,
            &mut sid.0,
        )
    };
    if code == ALREADY_EXISTS {
        // SAFETY: as above.
        code = unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid.0) };
    }
    if code < 0 {
        return Err(io::Error::other(format!(
            "cannot create the container: 0x{:08x}",
            code as u32
        )));
    }
    Ok(sid)
}

fn delete_profile(name: &str) {
    let name = wide(name);
    // SAFETY: the name ends in zero. A profile that does not exist is no error to act on.
    unsafe {
        DeleteAppContainerProfile(name.as_ptr());
    }
}

/// The SID of a container.
struct Sid(PSID);

impl Drop for Sid {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: allocated by the profile functions, and freed once.
            unsafe {
                FreeSid(self.0);
            }
        }
    }
}

/// Deletes the profiles of runs that ended without doing so, for example in a crash.
pub fn remove_stale_profiles() {
    remove_stale(PREFIX);
}

fn remove_stale(prefix: &str) {
    let Some(local) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let Ok(folders) = std::fs::read_dir(Path::new(&local).join("Packages")) else {
        return;
    };
    for folder in folders.flatten() {
        let name = folder.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if is_profile_name(name, prefix) && !Mutex::exists(&owner_of(name)) {
            delete_profile(name);
        }
    }
}

// ---------------------------------------------------------------------------
// The process in a container
// ---------------------------------------------------------------------------

/// Adds `arg` to a command line, so that the program reads it back as it is. Quoted only
/// where needed, because `cmd.exe` does not know a switch in quotes.
fn quote(arg: &OsStr, line: &mut Vec<u16>) {
    const QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    if !line.is_empty() {
        line.push(u16::from(b' '));
    }
    let plain = !arg.is_empty()
        && !arg
            .encode_wide()
            .any(|unit| unit == QUOTE || matches!(u8::try_from(unit), Ok(b' ' | b'\t' | b'\n')));
    if plain {
        line.extend(arg.encode_wide());
        return;
    }
    line.push(QUOTE);
    let mut backslashes = 0;
    for unit in arg.encode_wide() {
        if unit == BACKSLASH {
            backslashes += 1;
        } else {
            if unit == QUOTE {
                // Those before it are doubled, and one more escapes it.
                line.extend(std::iter::repeat_n(BACKSLASH, backslashes + 1));
            }
            backslashes = 0;
        }
        line.push(unit);
    }
    // Those at the end must not escape the closing quote.
    line.extend(std::iter::repeat_n(BACKSLASH, backslashes));
    line.push(QUOTE);
}

/// The attributes with which a process is created.
struct Attributes<'a> {
    buffer: Vec<usize>,
    /// What the list points to must live as long as it.
    values: std::marker::PhantomData<&'a ()>,
}

impl<'a> Attributes<'a> {
    fn new(count: u32) -> io::Result<Self> {
        let mut size = 0;
        // SAFETY: asks for the size only, which fails by design.
        unsafe {
            InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size);
        }
        let mut buffer = vec![0usize; size.div_ceil(size_of::<usize>())];
        let list: LPPROC_THREAD_ATTRIBUTE_LIST = buffer.as_mut_ptr().cast();
        // SAFETY: the buffer has the size that was asked for.
        if unsafe { InitializeProcThreadAttributeList(list, count, 0, &mut size) } == 0 {
            return Err(last_error("InitializeProcThreadAttributeList"));
        }
        Ok(Self {
            buffer,
            values: std::marker::PhantomData,
        })
    }

    fn list(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.buffer.as_mut_ptr().cast()
    }

    fn set<T: ?Sized>(&mut self, attribute: u32, value: &'a T) -> io::Result<()> {
        // SAFETY: an initialised list; the value lives as long as the list does.
        let ok = unsafe {
            UpdateProcThreadAttribute(
                self.list(),
                0,
                attribute as usize,
                (value as *const T).cast(),
                size_of_val(value),
                null_mut(),
                null(),
            )
        };
        if ok == 0 {
            return Err(last_error("UpdateProcThreadAttribute"));
        }
        Ok(())
    }
}

impl Drop for Attributes<'_> {
    fn drop(&mut self) {
        // SAFETY: initialised in `new`, and deleted once.
        unsafe { DeleteProcThreadAttributeList(self.list()) }
    }
}

/// Copies of the standard handles of this process that a child may inherit. `None` if the
/// child gets them without help: they are those of a console that it shares.
fn standard_handles() -> io::Result<Option<[Option<OwnedHandle>; 3]>> {
    let ids = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];
    // SAFETY: asks for a handle of this process.
    let handles = ids.map(|id| unsafe { GetStdHandle(id) });
    let console = handles.iter().all(|handle| {
        let mut mode = 0;
        // SAFETY: a handle or an invalid value, and a valid out pointer.
        unsafe { GetConsoleMode(*handle, &mut mode) != 0 }
    });
    if console {
        return Ok(None);
    }
    let mut copies = [None, None, None];
    for (copy, handle) in copies.iter_mut().zip(handles) {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            continue;
        }
        let mut new: HANDLE = null_mut();
        // SAFETY: an open handle of this process and a valid out pointer.
        let ok = unsafe {
            let process = GetCurrentProcess();
            DuplicateHandle(
                process,
                handle,
                process,
                &mut new,
                0,
                1,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if ok == 0 {
            return Err(last_error("DuplicateHandle"));
        }
        *copy = Some(owned(new, "DuplicateHandle")?);
    }
    Ok(Some(copies))
}

struct Start<'a> {
    program: &'a Path,
    args: &'a [OsString],
    /// Whether the process gets the standard handles of this one.
    stdio: bool,
    cwd: Option<&'a Path>,
}

/// Starts a process in the container `sid` with `capabilities`, in a job that ends with this
/// call, waits for it and returns its exit code.
fn run_in_container(
    sid: &Sid,
    capabilities: &[String],
    start: &Start<'_>,
    patience: Option<Duration>,
) -> io::Result<u32> {
    let derived = capabilities
        .iter()
        .map(|name| Capability::derive(name))
        .collect::<io::Result<Vec<_>>>()?;
    let mut entries: Vec<SID_AND_ATTRIBUTES> = derived
        .iter()
        .map(|capability| SID_AND_ATTRIBUTES {
            Sid: capability.sid(),
            Attributes: SE_GROUP_ENABLED,
        })
        .collect();
    let security = SECURITY_CAPABILITIES {
        AppContainerSid: sid.0,
        Capabilities: if entries.is_empty() {
            null_mut()
        } else {
            entries.as_mut_ptr()
        },
        CapabilityCount: entries.len() as u32,
        Reserved: 0,
    };

    let handles = if start.stdio {
        standard_handles()?
    } else {
        None
    };
    let raw: [HANDLE; 3] = std::array::from_fn(|i| {
        handles
            .as_ref()
            .and_then(|handles| handles[i].as_ref())
            .map_or(null_mut(), |handle| handle.as_raw_handle().cast())
    });
    let inherited: Vec<HANDLE> = raw.into_iter().filter(|h| !h.is_null()).collect();

    let mut attributes = Attributes::new(2)?;
    attributes.set(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, &security)?;
    if !inherited.is_empty() {
        attributes.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, inherited.as_slice())?;
    }

    let mut line = Vec::new();
    quote(start.program.as_os_str(), &mut line);
    for arg in start.args {
        quote(arg, &mut line);
    }
    line.push(0);
    let program = wide(start.program);
    let cwd = start.cwd.map(wide);

    // SAFETY: plain data; the fields that are used are set below.
    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.lpAttributeList = attributes.list();
    if handles.is_some() {
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = raw[0];
        startup.StartupInfo.hStdOutput = raw[1];
        startup.StartupInfo.hStdError = raw[2];
    }
    let mut flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED;
    if !start.stdio {
        flags |= DETACHED_PROCESS;
    // SAFETY: asks about the console of this process.
    } else if unsafe { GetConsoleCP() } == 0 {
        // Otherwise a console program opens a window.
        flags |= CREATE_NO_WINDOW;
    }
    // SAFETY: plain data that the call fills.
    let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: every text ends in zero, the command line is writable, and the attribute list
    // and what it points to live until after the call. The environment is inherited.
    let ok = unsafe {
        CreateProcessW(
            program.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            i32::from(!inherited.is_empty()),
            flags,
            null(),
            cwd.as_ref().map_or(null(), |cwd| cwd.as_ptr()),
            &startup.StartupInfo,
            &mut info,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let process = owned(info.hProcess, "CreateProcessW")?;
    let thread = owned(info.hThread, "CreateProcessW")?;
    drop(handles);
    let process_handle: HANDLE = process.as_raw_handle().cast();
    let end = || {
        // SAFETY: an open process handle.
        unsafe {
            TerminateProcess(process_handle, 1);
        }
    };

    // Ends all that the process started when this call returns, also if this process is
    // killed. Assigned while the process still waits, so nothing can escape it.
    let job = crate::windows::attach_handle_to_sandbox_job(process_handle, &SandboxPolicy::off());
    let _job = match job {
        Ok(job) => job,
        Err(err) => {
            end();
            return Err(io::Error::other(err.to_string()));
        }
    };
    // SAFETY: the handle of the suspended first thread.
    if unsafe { ResumeThread(thread.as_raw_handle().cast()) } == u32::MAX {
        let err = last_error("ResumeThread");
        end();
        return Err(err);
    }
    let millis = patience.map_or(INFINITE, |p| {
        u32::try_from(p.as_millis()).unwrap_or(INFINITE - 1)
    });
    // SAFETY: an open process handle.
    if unsafe { WaitForSingleObject(process_handle, millis) } != WAIT_OBJECT_0 {
        end();
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the process in the container did not end",
        ));
    }
    let mut code = 0;
    // SAFETY: an open process handle and a valid out pointer.
    if unsafe { GetExitCodeProcess(process_handle, &mut code) } == 0 {
        return Err(last_error("GetExitCodeProcess"));
    }
    Ok(code)
}

/// The outer launcher: creates the profile of `container`, starts `program <args…>` in it,
/// waits and deletes the profile, also when the start fails.
pub(crate) fn run_container(
    container: &ContainerSpec,
    program: &Path,
    args: &[OsString],
) -> io::Result<u32> {
    let profile = OwnedProfile::claim(&container.name)?;
    let sid = profile.create()?;
    let start = Start {
        program,
        args,
        stdio: true,
        cwd: None,
    };
    run_in_container(&sid, &container.capabilities, &start, None).map_err(|err| {
        let hint = if err.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) {
            " (the container may not use this folder; see app_container_read_roots)"
        } else {
            ""
        };
        io::Error::new(
            err.kind(),
            format!("cannot start '{}': {err}{hint}", program.display()),
        )
    })
}

pub(crate) fn check_container() -> ContainerCheck {
    static CHECK: OnceLock<ContainerCheck> = OnceLock::new();
    *CHECK.get_or_init(|| {
        let none = ContainerCheck {
            available: false,
            nul_device: false,
        };
        let Some(windir) = std::env::var_os("SystemRoot") else {
            return none;
        };
        let system = Path::new(&windir).join("System32");
        let cmd = system.join("cmd.exe");
        let run = || -> io::Result<ContainerCheck> {
            let profile = OwnedProfile::claim(&new_profile_name(PREFIX))?;
            let sid = profile.create()?;
            let succeeds = |line: &str| -> io::Result<bool> {
                let args = ["/d", "/c", line].map(OsString::from);
                let start = Start {
                    program: &cmd,
                    args: &args,
                    stdio: false,
                    cwd: Some(&system),
                };
                Ok(run_in_container(&sid, &[], &start, Some(PATIENCE))? == 0)
            };
            Ok(ContainerCheck {
                available: succeeds("exit 0")?,
                nul_device: succeeds("echo x>NUL")?,
            })
        };
        match run() {
            Ok(check) if check.available => check,
            _ => none,
        }
    })
}

// ---------------------------------------------------------------------------
// The launch from outside
// ---------------------------------------------------------------------------

/// The real path of `path`: that of its longest part that exists, and the rest as it is.
fn real_path(path: &Path) -> PathBuf {
    for ancestor in path.ancestors() {
        if let Ok(real) = std::fs::canonicalize(ancestor) {
            return match path.strip_prefix(ancestor) {
                Ok(rest) if !rest.as_os_str().is_empty() => real.join(rest),
                _ => real,
            };
        }
    }
    path.to_path_buf()
}

fn folder_from(variable: &str) -> Result<PathBuf, SandboxError> {
    std::env::var_os(variable)
        .filter(|value| !value.is_empty())
        .map(|value| real_path(Path::new(&value)))
        .ok_or_else(|| SandboxError::SetupFailed(format!("app_container: {variable} is not set")))
}

/// What starts the program of a container.
pub(crate) struct Launch {
    /// The name of the profile, which the launcher creates.
    pub(crate) profile: OwnedProfile,
    pub(crate) launcher: PathBuf,
    pub(crate) args: Vec<OsString>,
}

/// Gives the container of `policy` its folders and returns the launcher command that runs
/// `program` in it. The temporary directory of the policy must exist.
pub(crate) fn launch_argv(
    policy: &SandboxPolicy,
    program: &OsStr,
    args: &[&OsStr],
) -> Result<Launch, SandboxError> {
    let launcher = crate::exec::launcher().ok_or_else(|| {
        SandboxError::SetupFailed(
            "sandbox setting 'app_container' cannot be enforced on this system".to_string(),
        )
    })?;
    // Links are resolved once; the rules and the permissions both use the result.
    let mut resolved = policy.resolved();
    resolved.denied_read_paths = policy
        .denied_read_paths
        .iter()
        .map(|path| real_path(path))
        .collect();
    resolved.state_dir = policy.state_dir.as_deref().map(real_path);
    resolved.app_container_read_roots = policy
        .app_container_read_roots
        .iter()
        .filter_map(|path| std::fs::canonicalize(path).ok())
        .collect();
    let grants = plan_grants(
        &resolved,
        &real_path(launcher),
        &folder_from("USERPROFILE")?,
        &folder_from("SystemRoot")?,
    )?;

    // `plan_grants` refuses a policy without it.
    let state = resolved.state_dir.clone().unwrap_or_default();
    let mut ledger = GrantLedger::open(&state.join("sandbox"))?;
    let mut capabilities = Vec::new();
    for (path, right) in &grants {
        ledger.grant(path, *right)?;
        capabilities.push(capability_name(path, *right));
    }
    // The way out: only a policy that has a proxy gets it.
    let proxy = resolved
        .active_proxy()
        .filter(|proxy| proxy.local.is_some())
        .cloned();
    if proxy.is_some() {
        capabilities.push(NET_CAPABILITY.to_string());
    }

    let profile = OwnedProfile::claim(&new_profile_name(PREFIX))?;
    let spec = ExecSpec {
        proxy,
        syscall_filter: false,
        no_unix_sockets: false,
        container: Some(ContainerSpec {
            name: profile.name().to_string(),
            capabilities,
            inner: false,
        }),
    };
    Ok(Launch {
        profile,
        launcher: launcher.to_path_buf(),
        args: exec_args(&spec, program, args),
    })
}

/// Whether the process `pid` runs the registered launcher.
pub(crate) fn is_launcher_process(pid: u32) -> bool {
    let Some(launcher) = crate::exec::launcher() else {
        return false;
    };
    // SAFETY: asks for the right to read the path of the program only.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    let Ok(process) = owned(handle, "OpenProcess") else {
        return false;
    };
    let mut buffer = vec![0u16; 32 * 1024];
    let mut len = buffer.len() as u32;
    // SAFETY: the buffer is as long as `len` says.
    let ok = unsafe {
        QueryFullProcessImageNameW(
            process.as_raw_handle().cast(),
            0,
            buffer.as_mut_ptr(),
            &mut len,
        )
    };
    if ok == 0 {
        return false;
    }
    let image = PathBuf::from(OsString::from_wide(&buffer[..len as usize]));
    normalized(&real_path(&image)) == normalized(&real_path(launcher))
}

// ---------------------------------------------------------------------------
// The pipe to the proxy
// ---------------------------------------------------------------------------

/// Creates the instances of one pipe, which the user and the containers with
/// [`NET_CAPABILITY`] may open.
pub(crate) struct PipeListener {
    name: Vec<u16>,
    descriptor: Local,
}

// SAFETY: the descriptor is memory of this process that is only read after it was made.
unsafe impl Send for PipeListener {}

/// Creates the first instance of the pipe `name`, which must not exist yet. Must be called
/// inside a tokio runtime.
pub(crate) fn listen_pipe(name: &str) -> io::Result<(PipeListener, NamedPipeServer)> {
    if !name.starts_with(r"\\.\pipe\") {
        return Err(io::Error::other("not the name of a local pipe"));
    }
    let capability = Capability::derive(NET_CAPABILITY)?;
    // Containers run at low integrity, so the pipe must have that label too.
    let sddl = wide(format!(
        "D:P(A;;GA;;;{user})(A;;{PIPE_CLIENT_ACCESS:#x};;;{container})S:(ML;;NW;;;LW)",
        user = user_sid()?,
        container = sid_text(capability.sid())?,
    ));
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: the text ends in zero and the out pointer is valid.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(last_error(
            "ConvertStringSecurityDescriptorToSecurityDescriptorW",
        ));
    }
    let listener = PipeListener {
        name: wide(name),
        descriptor: Local(descriptor),
    };
    let first = listener.instance(true)?;
    Ok((listener, first))
}

impl PipeListener {
    pub(crate) fn instance(&self, first: bool) -> io::Result<NamedPipeServer> {
        let security = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.descriptor.0,
            bInheritHandle: 0,
        };
        let mut mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
        if first {
            mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        // SAFETY: the name ends in zero and the security attributes live until the end of
        // the call.
        let handle = unsafe {
            CreateNamedPipeW(
                self.name.as_ptr(),
                mode,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                64 * 1024,
                64 * 1024,
                0,
                &security,
            )
        };
        let handle = owned(handle, "CreateNamedPipeW")?;
        // SAFETY: a server handle that was opened for overlapped use, and is given away.
        unsafe { NamedPipeServer::from_raw_handle(handle.into_raw_handle()) }
    }
}

/// Connects to the pipe of the proxy with no more rights than a container has.
pub(crate) async fn connect_pipe(path: &Path) -> io::Result<NamedPipeClient> {
    let name = wide(path);
    let deadline = tokio::time::Instant::now() + PATIENCE;
    loop {
        // SAFETY: the name ends in zero.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                PIPE_CLIENT_ACCESS,
                0,
                null(),
                OPEN_EXISTING,
                // The server may learn who connects, but not act as them.
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                null_mut(),
            )
        };
        match owned(handle, "cannot open the pipe of the proxy") {
            Ok(handle) => {
                // Byte reads can consume the proxy's empty EOF message with preceding data.
                let mode = PIPE_READMODE_MESSAGE;
                // SAFETY: the handle and mode are valid for the duration of this call.
                let configured = unsafe {
                    SetNamedPipeHandleState(handle.as_raw_handle(), &mode, null(), null())
                };
                if configured == 0 {
                    return Err(io::Error::last_os_error());
                }
                // SAFETY: a client handle that was opened for overlapped use, and is given away.
                return unsafe { NamedPipeClient::from_raw_handle(handle.into_raw_handle()) };
            }
            Err(err) => {
                // SAFETY: reads the error of the call above.
                let busy = unsafe { GetLastError() } == ERROR_PIPE_BUSY;
                if !busy || tokio::time::Instant::now() >= deadline {
                    return Err(err);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn proxy_pipe_preserves_eof_queued_behind_response_data() {
        use std::pin::Pin;
        use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
        use tokio::net::windows::named_pipe::{PipeMode, ServerOptions};

        let name = format!(r"\\.\pipe\zeal-eof-{}", uuid::Uuid::new_v4());
        let mut server = ServerOptions::new()
            .pipe_mode(PipeMode::Message)
            .out_buffer_size(64 * 1024)
            .create(&name)
            .expect("create proxy pipe");
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut client = connect_pipe(Path::new(&name)).await.expect("connect");
            server.connect().await.expect("accept");
            let body = vec![b'x'; 16 * 1024];
            server.write_all(&body).await.expect("send response");
            std::future::poll_fn(|cx| Pin::new(&mut server).poll_write(cx, &[]))
                .await
                .expect("send EOF marker");

            let mut received = Vec::new();
            client
                .read_to_end(&mut received)
                .await
                .expect("read to EOF");
            assert_eq!(received, body);
        })
        .await
        .expect("client should see EOF while the server pipe is still open");
    }

    struct Delete(String);

    impl Drop for Delete {
        fn drop(&mut self) {
            delete_profile(&self.0);
        }
    }

    fn folder(name: &str) -> PathBuf {
        Path::new(&std::env::var_os("LOCALAPPDATA").expect("LOCALAPPDATA"))
            .join("Packages")
            .join(name)
    }

    #[test]
    fn stale_profiles_are_removed_and_owned_ones_are_not() {
        // A prefix of this test only, so that no profile of a running Zeal is looked at.
        let prefix = new_profile_name("zealtest") + ".";
        let owned = OwnedProfile::claim(&new_profile_name(&prefix)).expect("claim");
        // Left by a run that did not end properly: nobody claims it.
        let stale = Delete(new_profile_name(&prefix));
        if owned.create().is_err() {
            assert!(!check_container().available);
            return;
        }
        create_profile(&stale.0).expect("profile");
        assert!(folder(owned.name()).is_dir() && folder(&stale.0).is_dir());

        remove_stale(&prefix);

        assert!(folder(owned.name()).is_dir(), "a living owner");
        assert!(!folder(&stale.0).exists(), "no owner");
        let name = owned.name().to_string();
        drop(owned);
        assert!(!folder(&name).exists());
    }
}
