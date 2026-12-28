//! Cross-platform local IPC transport (Windows Named Pipes with per-user SID
//! protected DACL + `FILE_FLAG_FIRST_PIPE_INSTANCE`, Unix domain sockets with
//! `0600` permissions).

use crate::DaemonError;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::{OsStr, c_void};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null_mut;
    use std::time::Duration;
    use tokio::net::windows::named_pipe::{
        ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_INSUFFICIENT_BUFFER, ERROR_PIPE_BUSY, GetLastError,
        HANDLE, HLOCAL, LocalFree,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
        TokenUser,
    };
    use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    const PIPE_BUSY_MAX_RETRIES: usize = 50;
    const PIPE_BUSY_RETRY_DELAY: Duration = Duration::from_millis(10);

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
                // SAFETY: `self.0` was allocated by a Win32 API returning LocalAlloc memory.
                unsafe {
                    LocalFree(self.0);
                }
            }
        }
    }

    fn current_user_sid_string() -> Result<String, DaemonError> {
        let mut raw_token: HANDLE = null_mut();
        // SAFETY: `GetCurrentProcess()` returns a pseudo-handle; `raw_token` is a valid out-ptr.
        let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) };
        if ok == 0 {
            let code = unsafe { GetLastError() };
            return Err(DaemonError::Security(format!(
                "OpenProcessToken failed with error {code}"
            )));
        }
        let token = HandleGuard(raw_token);

        let mut needed: u32 = 0;
        // SAFETY: Querying required buffer size with null buffer is standard Win32 usage.
        let _ = unsafe { GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut needed) };
        let last_err = unsafe { GetLastError() };
        if last_err != ERROR_INSUFFICIENT_BUFFER
            || (needed as usize) < std::mem::size_of::<TOKEN_USER>()
        {
            return Err(DaemonError::Security(format!(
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
            return Err(DaemonError::Security(format!(
                "GetTokenInformation failed with error {code}"
            )));
        }
        if (needed as usize) < std::mem::size_of::<TOKEN_USER>() {
            return Err(DaemonError::Security(format!(
                "GetTokenInformation returned truncated TOKEN_USER ({needed} bytes)"
            )));
        }

        // SAFETY: `token_buf` is `usize`-aligned, has at least `size_of::<TOKEN_USER>()` bytes,
        // and was populated with a valid `TOKEN_USER` struct by `GetTokenInformation`.
        let user_sid = unsafe { (*token_buf.as_ptr().cast::<TOKEN_USER>()).User.Sid };
        if user_sid.is_null() {
            return Err(DaemonError::Security(
                "current process token returned a null user SID".to_string(),
            ));
        }

        let mut sid_ptr: *mut u16 = null_mut();
        // SAFETY: `user_sid` is a valid SID pointer inside `token_buf`.
        let ok = unsafe { ConvertSidToStringSidW(user_sid, &mut sid_ptr) };
        if ok == 0 || sid_ptr.is_null() {
            let code = unsafe { GetLastError() };
            return Err(DaemonError::Security(format!(
                "ConvertSidToStringSidW failed with error {code}"
            )));
        }
        let _sid_guard = LocalAllocGuard(sid_ptr.cast());

        let mut len = 0usize;
        // SAFETY: `ConvertSidToStringSidW` returns a NUL-terminated UTF-16 string.
        unsafe {
            while *sid_ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(sid_ptr, len);
            String::from_utf16(slice).map_err(|err| {
                DaemonError::Security(format!(
                    "ConvertSidToStringSidW produced invalid UTF-16: {err}"
                ))
            })
        }
    }

    fn create_pipe_instance(
        endpoint: &str,
        first_instance: bool,
    ) -> Result<NamedPipeServer, DaemonError> {
        let sid_str = current_user_sid_string()?;
        let sddl = format!("D:P(A;;GA;;;{sid_str})");
        let sddl_wide: Vec<u16> = OsStr::new(&sddl).encode_wide().chain(Some(0)).collect();

        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: `sddl_wide` is NUL-terminated UTF-16; `sd` receives a LocalAlloc-owned
        // security descriptor freed by `_sd_guard`.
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
            return Err(DaemonError::Security(format!(
                "ConvertStringSecurityDescriptorToSecurityDescriptorW failed with error {code}"
            )));
        }
        let _sd_guard = LocalAllocGuard(sd.cast());

        let mut sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };

        let mut opts = ServerOptions::new();
        opts.first_pipe_instance(first_instance);

        // SAFETY: `sa` and `sd` remain valid for the duration of `CreateNamedPipeW`.
        let res = unsafe {
            opts.create_with_security_attributes_raw(
                endpoint,
                (&mut sa as *mut SECURITY_ATTRIBUTES).cast::<c_void>(),
            )
        };

        match res {
            Ok(server) => Ok(server),
            Err(err)
                if first_instance
                    && (err.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32)
                        || matches!(
                            err.kind(),
                            std::io::ErrorKind::AddrInUse | std::io::ErrorKind::AlreadyExists
                        )) =>
            {
                Err(DaemonError::PipeAlreadyBound(endpoint.to_string()))
            }
            Err(err) => Err(DaemonError::Io(err)),
        }
    }

    pub struct IpcListener {
        endpoint: String,
        server: NamedPipeServer,
    }

    impl IpcListener {
        pub fn bind(endpoint: &str) -> Result<Self, DaemonError> {
            let server = create_pipe_instance(endpoint, true)?;
            Ok(Self {
                endpoint: endpoint.to_string(),
                server,
            })
        }

        pub async fn accept(&mut self) -> Result<IpcStream, DaemonError> {
            self.server.connect().await?;
            let next_server = create_pipe_instance(&self.endpoint, false)?;
            let connected = std::mem::replace(&mut self.server, next_server);
            Ok(IpcStream::Server(connected))
        }
    }

    pub enum IpcStream {
        Server(NamedPipeServer),
        Client(NamedPipeClient),
    }

    impl IpcStream {
        pub fn peer_pid(&self) -> Result<u32, DaemonError> {
            match self {
                Self::Server(server) => {
                    let handle = server.as_raw_handle() as HANDLE;
                    let mut pid: u32 = 0;
                    // SAFETY: `handle` is a connected `NamedPipeServer` handle and `pid` is a valid out-ptr.
                    let ok = unsafe { GetNamedPipeClientProcessId(handle, &mut pid) };
                    if ok == 0 {
                        return Err(DaemonError::Io(std::io::Error::last_os_error()));
                    }
                    Ok(pid)
                }
                Self::Client(_) => Err(DaemonError::Security(
                    "peer_pid is only supported on server-accepted pipe streams".to_string(),
                )),
            }
        }
    }

    impl AsyncRead for IpcStream {
        fn poll_read(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            match self.get_mut() {
                Self::Server(s) => Pin::new(s).poll_read(cx, buf),
                Self::Client(c) => Pin::new(c).poll_read(cx, buf),
            }
        }
    }

    impl AsyncWrite for IpcStream {
        fn poll_write(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            match self.get_mut() {
                Self::Server(s) => Pin::new(s).poll_write(cx, buf),
                Self::Client(c) => Pin::new(c).poll_write(cx, buf),
            }
        }

        fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            match self.get_mut() {
                Self::Server(s) => Pin::new(s).poll_flush(cx),
                Self::Client(c) => Pin::new(c).poll_flush(cx),
            }
        }

        fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            match self.get_mut() {
                Self::Server(s) => Pin::new(s).poll_shutdown(cx),
                Self::Client(c) => Pin::new(c).poll_shutdown(cx),
            }
        }
    }

    pub async fn connect_raw(endpoint: &str) -> Result<IpcStream, DaemonError> {
        let mut attempts = 0usize;
        loop {
            match ClientOptions::new().open(endpoint) {
                Ok(client) => return Ok(IpcStream::Client(client)),
                Err(err)
                    if err.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
                        && attempts < PIPE_BUSY_MAX_RETRIES =>
                {
                    attempts += 1;
                    tokio::time::sleep(PIPE_BUSY_RETRY_DELAY).await;
                }
                Err(err) => return Err(DaemonError::Io(err)),
            }
        }
    }
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use tokio::net::{UnixListener, UnixStream};

    pub struct IpcListener {
        path: PathBuf,
        listener: UnixListener,
    }

    impl IpcListener {
        pub fn bind(endpoint: &str) -> Result<Self, DaemonError> {
            let path = PathBuf::from(endpoint);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
                // `/tmp` belongs to the system and stays as it is. Its sticky bit keeps other
                // users from replacing the socket. Any other folder must become private.
                let folder = std::fs::metadata(parent)?;
                if folder.uid() != 0 || folder.mode() & 0o1000 == 0 {
                    std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
                }
            }

            if path.exists() {
                if std::os::unix::net::UnixStream::connect(&path).is_ok() {
                    return Err(DaemonError::PipeAlreadyBound(endpoint.to_string()));
                }
                std::fs::remove_file(&path)?;
            }

            let listener = UnixListener::bind(&path)?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;

            Ok(Self { path, listener })
        }

        pub async fn accept(&mut self) -> Result<IpcStream, DaemonError> {
            let (stream, _addr) = self.listener.accept().await?;
            Ok(IpcStream(stream))
        }
    }

    impl Drop for IpcListener {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    pub struct IpcStream(UnixStream);

    impl IpcStream {
        pub fn peer_pid(&self) -> Result<u32, DaemonError> {
            let cred = self.0.peer_cred()?;
            let pid = cred.pid().ok_or_else(|| {
                DaemonError::Security("peer credentials did not include a PID".to_string())
            })?;
            u32::try_from(pid)
                .map_err(|_| DaemonError::Security(format!("invalid peer PID: {pid}")))
        }
    }

    impl AsyncRead for IpcStream {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.0).poll_read(cx, buf)
        }
    }

    impl AsyncWrite for IpcStream {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            Pin::new(&mut self.0).poll_write(cx, buf)
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.0).poll_flush(cx)
        }

        fn poll_shutdown(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.0).poll_shutdown(cx)
        }
    }

    pub async fn connect_raw(endpoint: &str) -> Result<IpcStream, DaemonError> {
        let stream = UnixStream::connect(Path::new(endpoint)).await?;
        Ok(IpcStream(stream))
    }
}

pub use platform::{IpcListener, IpcStream, connect_raw};
