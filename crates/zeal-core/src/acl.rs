use crate::CoreError;
use std::borrow::Cow;
use std::io::Write;
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;

/// Returns an extended-length (`\\?\`) Windows path when `path` is at or near
/// `MAX_PATH` so `std::fs` and Win32 ACL calls succeed even when
/// `LongPathsEnabled` is disabled.
#[cfg(windows)]
fn windows_long_path(path: &Path) -> Cow<'_, Path> {
    let raw = path.to_string_lossy();
    if raw.starts_with(r"\\?\") || raw.encode_utf16().count() < 248 {
        return Cow::Borrowed(path);
    }
    if let Some(unc) = raw.strip_prefix(r"\\") {
        Cow::Owned(PathBuf::from(format!(r"\\?\UNC\{unc}")))
    } else if path.is_absolute() {
        Cow::Owned(PathBuf::from(format!(r"\\?\{raw}")))
    } else if let Ok(cwd) = std::env::current_dir() {
        let joined = cwd.join(path);
        let joined_str = joined.to_string_lossy();
        if joined_str.starts_with(r"\\?\") {
            Cow::Owned(joined)
        } else {
            Cow::Owned(PathBuf::from(format!(r"\\?\{joined_str}")))
        }
    } else {
        Cow::Borrowed(path)
    }
}

#[cfg(not(windows))]
fn windows_long_path(path: &Path) -> Cow<'_, Path> {
    Cow::Borrowed(path)
}

/// Writes `bytes` to `path` with owner-only filesystem permissions.
///
/// The file is created/truncated and restricted to the current user *before*
/// `bytes` are written so sensitive material (such as the daemon control token)
/// is never written under permissive inherited ACLs.
pub fn write_owner_only_file(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    let fs_path = windows_long_path(path);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    let mut file = options
        .open(fs_path.as_ref())
        .map_err(|source| CoreError::Io {
            path: Some(path.to_path_buf()),
            source,
        })?;

    restrict_path_to_owner(fs_path.as_ref())?;

    file.write_all(bytes).map_err(|source| CoreError::Io {
        path: Some(path.to_path_buf()),
        source,
    })?;
    file.sync_all().map_err(|source| CoreError::Io {
        path: Some(path.to_path_buf()),
        source,
    })?;

    Ok(())
}

/// Replaces the file at `path` in one step with one that only the current user can access.
///
/// Readers see the old content or the new one, never a part. On an error the old file is
/// unchanged.
pub fn replace_owner_only_file(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    let name = path
        .file_name()
        .ok_or_else(|| CoreError::InvalidData("the path names no file".to_string()))?;
    let mut temp_name = std::ffi::OsString::from(".");
    temp_name.push(name);
    temp_name.push(format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
    let temp = path.with_file_name(temp_name);
    let fs_temp = windows_long_path(&temp);
    let fs_path = windows_long_path(path);
    let replaced = write_owner_only_file(&temp, bytes).and_then(|()| {
        std::fs::rename(fs_temp.as_ref(), fs_path.as_ref()).map_err(|source| CoreError::Io {
            path: Some(path.to_path_buf()),
            source,
        })
    });
    if replaced.is_err() {
        let _ = std::fs::remove_file(fs_temp.as_ref());
    }
    replaced
}

/// Restricts an existing file or directory at `path` so that only the current
/// user can access it.
///
/// - On Unix, sets mode `0o700` for directories and `0o600` for files.
/// - On Windows, applies a protected DACL granting `GENERIC_ALL` solely to the
///   current process user's SID.
pub fn restrict_path_to_owner(path: &Path) -> Result<(), CoreError> {
    #[cfg(unix)]
    {
        restrict_path_to_owner_unix(path)
    }

    #[cfg(windows)]
    {
        restrict_path_to_owner_windows(path)
    }
}

#[cfg(unix)]
fn restrict_path_to_owner_unix(path: &Path) -> Result<(), CoreError> {
    use std::os::unix::fs::PermissionsExt;

    let metadata = std::fs::metadata(path).map_err(|source| CoreError::Io {
        path: Some(path.to_path_buf()),
        source,
    })?;
    let mode = if metadata.is_dir() { 0o700 } else { 0o600 };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).map_err(|source| {
        CoreError::Io {
            path: Some(path.to_path_buf()),
            source,
        }
    })
}

#[cfg(windows)]
fn restrict_path_to_owner_windows(path: &Path) -> Result<(), CoreError> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, GetLastError, HANDLE, HLOCAL,
        LocalFree,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW,
    };
    use windows_sys::Win32::Security::{
        ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetTokenInformation,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, TOKEN_QUERY, TOKEN_USER,
        TokenUser,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is a valid handle owned by this guard.
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    struct LocalAllocGuard(HLOCAL);
    impl Drop for LocalAllocGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by a Windows API returning LocalAlloc memory.
                unsafe {
                    LocalFree(self.0);
                }
            }
        }
    }

    // Apply the Windows extended-length prefix before canonicalize/metadata/SetNamedSecurityInfoW
    // so unprefixed >260-char paths succeed under default LongPathsEnabled = 0.
    let fs_path = windows_long_path(path);
    let target_path =
        std::fs::canonicalize(fs_path.as_ref()).unwrap_or_else(|_| fs_path.into_owned());
    let metadata = std::fs::metadata(&target_path).map_err(|source| CoreError::Io {
        path: Some(path.to_path_buf()),
        source,
    })?;

    // 1. Open current process token.
    let mut raw_token: HANDLE = null_mut();
    // SAFETY: `GetCurrentProcess()` returns a pseudo-handle; `raw_token` is a valid out-pointer.
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        return Err(CoreError::Acl(format!(
            "OpenProcessToken failed with error {code}"
        )));
    }
    let token = HandleGuard(raw_token);

    // 2. Query TOKEN_USER to obtain the current user's SID.
    let mut needed: u32 = 0;
    // SAFETY: Querying required buffer size with null buffer is standard Win32 usage.
    let _ = unsafe { GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut needed) };
    let last_err = unsafe { GetLastError() };
    if last_err != ERROR_INSUFFICIENT_BUFFER
        || (needed as usize) < std::mem::size_of::<TOKEN_USER>()
    {
        return Err(CoreError::Acl(format!(
            "GetTokenInformation(size) failed with error {last_err} (size {needed})"
        )));
    }

    let words = (needed as usize).div_ceil(std::mem::size_of::<usize>());
    let mut token_buf = vec![0usize; words];
    let buf_bytes = (token_buf.len() * std::mem::size_of::<usize>()) as u32;
    // SAFETY: `token_buf` is `usize`-aligned (>= `align_of::<TOKEN_USER>()`) and has at least
    // `needed` writable bytes for `TOKEN_USER`.
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            token_buf.as_mut_ptr().cast(),
            buf_bytes,
            &mut needed,
        )
    };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        return Err(CoreError::Acl(format!(
            "GetTokenInformation failed with error {code}"
        )));
    }
    if (needed as usize) < std::mem::size_of::<TOKEN_USER>() {
        return Err(CoreError::Acl(format!(
            "GetTokenInformation returned truncated TOKEN_USER ({needed} bytes)"
        )));
    }

    // SAFETY: `token_buf` is `usize`-aligned, has at least `size_of::<TOKEN_USER>()` bytes,
    // and was populated with a valid `TOKEN_USER` struct by `GetTokenInformation`.
    let user_sid = unsafe { (*token_buf.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    if user_sid.is_null() {
        return Err(CoreError::Acl(
            "current process token returned a null user SID".to_string(),
        ));
    }

    // 3. Convert SID to SDDL string.
    let mut sid_ptr: *mut u16 = null_mut();
    // SAFETY: `user_sid` is a valid SID pointer inside `token_buf`.
    let ok = unsafe { ConvertSidToStringSidW(user_sid, &mut sid_ptr) };
    if ok == 0 || sid_ptr.is_null() {
        let code = unsafe { GetLastError() };
        return Err(CoreError::Acl(format!(
            "ConvertSidToStringSidW failed with error {code}"
        )));
    }
    let _sid_guard = LocalAllocGuard(sid_ptr.cast());

    let sid_str = {
        let mut len = 0usize;
        // SAFETY: `ConvertSidToStringSidW` returns a NUL-terminated UTF-16 string.
        unsafe {
            while *sid_ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(sid_ptr, len);
            String::from_utf16(slice).map_err(|err| {
                CoreError::Acl(format!(
                    "ConvertSidToStringSidW produced invalid UTF-16: {err}"
                ))
            })?
        }
    };

    // 4. Build protected DACL granting GENERIC_ALL solely to the current user SID.
    // Directories use OICI inheritance so newly created child files (such as SQLite
    // -wal/-shm sidecars) inherit the protected owner-only DACL.
    let sddl = if metadata.is_dir() {
        format!("D:P(A;OICI;GA;;;{sid_str})")
    } else {
        format!("D:P(A;;GA;;;{sid_str})")
    };
    let sddl_wide: Vec<u16> = OsStr::new(&sddl).encode_wide().chain(Some(0)).collect();

    let mut sd: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: `sddl_wide` is NUL-terminated UTF-16; `sd` receives LocalAlloc-owned descriptor.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl_wide.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            null_mut(),
        )
    };
    if ok == 0 || sd.is_null() {
        let code = unsafe { GetLastError() };
        return Err(CoreError::Acl(format!(
            "ConvertStringSecurityDescriptorToSecurityDescriptorW failed with error {code}"
        )));
    }
    let _sd_guard = LocalAllocGuard(sd.cast());

    let mut dacl_present: i32 = 0;
    let mut dacl: *mut ACL = null_mut();
    let mut dacl_defaulted: i32 = 0;
    // SAFETY: `sd` is a valid security descriptor owned by `_sd_guard`.
    let ok =
        unsafe { GetSecurityDescriptorDacl(sd, &mut dacl_present, &mut dacl, &mut dacl_defaulted) };
    if ok == 0 || dacl_present == 0 || dacl.is_null() {
        let code = unsafe { GetLastError() };
        return Err(CoreError::Acl(format!(
            "GetSecurityDescriptorDacl failed with error {code}"
        )));
    }

    // 5. Apply protected DACL to the target path.
    let mut wide_path: Vec<u16> = OsStr::new(&target_path)
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: `wide_path` is NUL-terminated UTF-16 and `dacl` points inside live `_sd_guard`.
    let status = unsafe {
        SetNamedSecurityInfoW(
            wide_path.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            dacl,
            null_mut(),
        )
    };
    if status != ERROR_SUCCESS {
        return Err(CoreError::Acl(format!(
            "SetNamedSecurityInfoW failed for '{}' with error {status}",
            path.display()
        )));
    }

    Ok(())
}
