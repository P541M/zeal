//! Isolated invocations of the system `git` executable.

use crate::WorkspaceError;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, PoisonError, mpsc};
use std::time::Duration;

/// Oldest supported git: 2.32 introduced `GIT_CONFIG_GLOBAL`, which isolation relies on.
pub const MIN_GIT_VERSION: (u32, u32) = (2, 32);

const GIT_TIMEOUT: Duration = Duration::from_secs(120);

/// Git reads the entry of every worktree in these commands, and fails on one that another
/// `worktree add` has not finished writing.
static WORKTREE_LOCK: Mutex<()> = Mutex::new(());

/// A verified `git` executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitBinary {
    path: PathBuf,
    /// Overrides `core.worktree` of the repository.
    work_tree: Option<PathBuf>,
    /// The user's line ending settings, for commands that compare or write their files.
    line_endings: Vec<String>,
}

impl GitBinary {
    /// Returns the absolute path of the executable.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Runs git in a repository of the user, whose settings are not trusted: programs
    /// that they name, such as hooks and filters, never run.
    pub(crate) fn run_in_repo<I, S>(&self, cwd: &Path, args: I) -> Result<Vec<u8>, WorkspaceError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.run_in_repo_and(cwd, None, args)
    }

    /// The same git, which uses only the repository in `work_tree`, and that folder whatever
    /// `core.worktree` in the repository says.
    pub(crate) fn with_work_tree(&self, work_tree: PathBuf) -> Self {
        Self {
            work_tree: Some(work_tree),
            ..self.clone()
        }
    }

    /// The same git, which reads and writes files with the line endings that the user's git
    /// uses in `repo`. Git for Windows sets them in the system config, which isolated
    /// commands skip. Only these values are taken over, none that names a program.
    pub(crate) fn with_line_endings(&self, repo: &Path) -> Result<Self, WorkspaceError> {
        let mut line_endings = Vec::new();
        for (key, allowed) in [
            ("core.autocrlf", ["true", "false", "input"]),
            ("core.eol", ["lf", "crlf", "native"]),
        ] {
            let mut cmd = Command::new(&self.path);
            cmd.env_clear()
                .envs(isolated_base_env())
                .args(["config", "--get", key])
                .current_dir(repo)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            // Else git looks up the folder in `core.worktree`, which can be on a server.
            cmd.env("GIT_WORK_TREE", repo);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
            let output = run_with_timeout(&mut cmd, None, GIT_TIMEOUT, None).map_err(|detail| {
                WorkspaceError::Git {
                    command: "config".to_string(),
                    detail,
                }
            })?;
            let value = String::from_utf8_lossy(&output.stdout)
                .trim()
                .to_ascii_lowercase();
            if allowed.contains(&value.as_str()) {
                line_endings.push(format!("{key}={value}"));
            }
        }
        Ok(Self {
            line_endings,
            ..self.clone()
        })
    }

    /// Runs git in a repository of the user, returning `Ok(None)` if git exits
    /// with a non-zero status (used for read-only lookups such as `rev-parse`
    /// or `config --get`).
    pub(crate) fn run_in_repo_optional<I, S>(
        &self,
        cwd: &Path,
        args: I,
    ) -> Result<Option<Vec<u8>>, WorkspaceError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let args: Vec<OsString> = args.into_iter().map(|a| a.as_ref().into()).collect();
        let output = self.run_isolated_raw(cwd, &args, &BTreeMap::new(), None, None)?;
        if output.status.success() {
            Ok(Some(output.stdout))
        } else {
            Ok(None)
        }
    }

    /// Runs a command such as `cat-file` with input on stdin. It must start no repository
    /// programs, because none are overridden.
    pub(crate) fn run_in_repo_with_stdin<I, S>(
        &self,
        cwd: &Path,
        args: I,
        stdin: Vec<u8>,
    ) -> Result<Vec<u8>, WorkspaceError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let args: Vec<OsString> = args.into_iter().map(|a| a.as_ref().into()).collect();
        checked_stdout(
            &args,
            self.run_isolated_raw(cwd, &args, &BTreeMap::new(), None, Some(stdin))?,
        )
    }

    /// Like [`Self::run_in_repo`], but reads at most `max_stdout` bytes and then stops git.
    /// The flag tells whether the output was cut.
    pub(crate) fn run_in_repo_limited(
        &self,
        cwd: &Path,
        args: &[OsString],
        max_stdout: usize,
    ) -> Result<(Vec<u8>, bool), WorkspaceError> {
        let overrides = self.program_overrides(cwd)?;
        let output = self.run_isolated_raw(cwd, args, &overrides, Some(max_stdout), None)?;
        let cut = output.cut;
        Ok((checked_stdout(args, output)?, cut))
    }

    /// Like [`Self::run_in_repo`], for a command that also works in `other`, a worktree
    /// that can have settings of its own.
    pub(crate) fn run_in_repo_and<I, S>(
        &self,
        cwd: &Path,
        other: Option<&Path>,
        args: I,
    ) -> Result<Vec<u8>, WorkspaceError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let args: Vec<OsString> = args.into_iter().map(|a| a.as_ref().into()).collect();
        let can_run_programs = args
            .first()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                matches!(
                    name,
                    "branch"
                        | "diff"
                        | "diff-tree"
                        | "ls-files"
                        | "reset"
                        | "status"
                        | "switch"
                        | "worktree"
                )
            });
        let mut overrides = BTreeMap::new();
        if can_run_programs {
            for dir in std::iter::once(cwd).chain(other) {
                overrides.extend(self.program_overrides(dir)?);
            }
        }
        let lists_worktrees = args
            .first()
            .and_then(|name| name.to_str())
            .is_some_and(|name| matches!(name, "branch" | "switch" | "worktree"));
        let _lock =
            lists_worktrees.then(|| WORKTREE_LOCK.lock().unwrap_or_else(PoisonError::into_inner));
        self.run_isolated(cwd, &args, &overrides)
    }

    /// Settings that switch off the hooks and filters which the settings for `dir` name.
    fn program_overrides(
        &self,
        dir: &Path,
    ) -> Result<BTreeMap<String, &'static str>, WorkspaceError> {
        let args = ["config", "--list", "--show-scope", "--name-only", "-z"].map(OsString::from);
        let out = self.run_isolated(dir, &args, &BTreeMap::new())?;
        // A name that cannot be switched off exactly must not be overlooked.
        let text = String::from_utf8(out).map_err(|_| WorkspaceError::Git {
            command: "config".to_string(),
            detail: "the repository has a setting that is not valid UTF-8".to_string(),
        })?;
        Ok(overrides_for(&text))
    }

    fn run_isolated(
        &self,
        cwd: &Path,
        args: &[OsString],
        overrides: &BTreeMap<String, &str>,
    ) -> Result<Vec<u8>, WorkspaceError> {
        checked_stdout(
            args,
            self.run_isolated_raw(cwd, args, overrides, None, None)?,
        )
    }

    fn run_isolated_raw(
        &self,
        cwd: &Path,
        args: &[OsString],
        overrides: &BTreeMap<String, &str>,
        max_stdout: Option<usize>,
        stdin: Option<Vec<u8>>,
    ) -> Result<CmdOutput, WorkspaceError> {
        let name = args
            .first()
            .map(|a| a.to_string_lossy().into_owned())
            .unwrap_or_default();
        let fail = |detail: String| WorkspaceError::Git {
            command: name.clone(),
            detail,
        };

        let mut cmd = Command::new(&self.path);
        cmd.env_clear().envs(isolated_base_env());
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            // In a partial clone, git fetches missing objects from an address in the
            // settings, which can name a program. No protocol has the name "none".
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "none")
            // A path that starts with a colon would be a pattern otherwise.
            .env("GIT_LITERAL_PATHSPECS", "1")
            .env("LC_ALL", "C");
        if let Some(work_tree) = &self.work_tree {
            cmd.env("GIT_WORK_TREE", work_tree);
            // When the repository there is broken, git would go on with one further up.
            if let Some(parent) = work_tree.parent() {
                let ceiling =
                    std::env::join_paths([parent]).map_err(|err| fail(err.to_string()))?;
                cmd.env("GIT_CEILING_DIRECTORIES", ceiling);
            }
        }
        // Passed as variables because a name with `=` is ambiguous after `-c`.
        cmd.env("GIT_CONFIG_COUNT", overrides.len().to_string());
        for (index, (key, value)) in overrides.iter().enumerate() {
            cmd.env(format!("GIT_CONFIG_KEY_{index}"), key)
                .env(format!("GIT_CONFIG_VALUE_{index}"), value);
        }
        let hooks_null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        for setting in [
            "core.longpaths=true",
            "core.fsmonitor=false",
            "core.quotePath=false",
            "gc.auto=0",
            &format!("core.hooksPath={hooks_null}"),
        ] {
            cmd.arg("-c").arg(setting);
        }
        for setting in &self.line_endings {
            cmd.arg("-c").arg(setting);
        }
        cmd.args(args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        run_with_timeout(&mut cmd, stdin, GIT_TIMEOUT, max_stdout).map_err(fail)
    }
}

/// The output of a command that succeeded, or was stopped because its output was long enough.
fn checked_stdout(args: &[OsString], output: CmdOutput) -> Result<Vec<u8>, WorkspaceError> {
    if output.cut || output.status.success() {
        return Ok(output.stdout);
    }
    let text = format_git_stderr(&output.stderr);
    Err(WorkspaceError::Git {
        command: args
            .first()
            .map(|a| a.to_string_lossy().into_owned())
            .unwrap_or_default(),
        detail: format!("{}: {text}", output.status),
    })
}

/// Overrides for the output of `git config --list --show-scope --name-only -z`.
///
/// This includes those of the user: a filter such as Git LFS reads further settings from
/// the repository, which can name programs. Filtered files therefore appear as stored.
fn overrides_for(listing: &str) -> BTreeMap<String, &'static str> {
    let mut fields = listing.split('\0');
    let mut overrides = BTreeMap::new();
    while let (Some(_scope), Some(key)) = (fields.next(), fields.next()) {
        // `section.name.variable`; the name can contain dots.
        let Some((section, rest)) = key.split_once('.') else {
            continue;
        };
        let Some((name, _)) = rest.rsplit_once('.') else {
            continue;
        };
        let values: &[(&str, &'static str)] = match section {
            "hook" => &[("enabled", "false")],
            "filter" => &[
                ("clean", ""),
                ("smudge", ""),
                ("process", ""),
                ("required", "false"),
            ],
            "diff" => &[("textconv", ""), ("command", "")],
            _ => &[],
        };
        for (variable, value) in values {
            overrides.insert(format!("{section}.{name}.{variable}"), *value);
        }
    }
    overrides
}

/// Locates `git`, either at the absolute path `configured` or on `PATH`.
///
/// Relative `PATH` entries and executables inside `workspace_root` are ignored so
/// that a repository can never supply the binary Zeal runs.
pub fn find_git(
    configured: Option<&Path>,
    workspace_root: &Path,
) -> Result<GitBinary, WorkspaceError> {
    find_git_with_timeout(configured, workspace_root, GIT_TIMEOUT)
}

fn find_git_with_timeout(
    configured: Option<&Path>,
    workspace_root: &Path,
    timeout: Duration,
) -> Result<GitBinary, WorkspaceError> {
    let exe = if cfg!(windows) { "git.exe" } else { "git" };
    let candidates: Vec<PathBuf> = match configured {
        Some(path) if path.is_absolute() => vec![path.to_path_buf()],
        Some(path) => {
            return Err(WorkspaceError::GitUnavailable(format!(
                "configured git_binary '{}' is not an absolute path",
                path.display()
            )));
        }
        None => std::env::var_os("PATH")
            .map(|paths| {
                std::env::split_paths(&paths)
                    .filter(|dir| dir.is_absolute())
                    .map(|dir| dir.join(exe))
                    .collect()
            })
            .unwrap_or_default(),
    };

    let canonical_root = std::fs::canonicalize(workspace_root)
        .map_err(|err| WorkspaceError::io(workspace_root, err))?;
    let found = candidates.into_iter().find(|path| {
        path.is_file()
            && std::fs::canonicalize(path).is_ok_and(|real| !real.starts_with(&canonical_root))
    });
    let Some(path) = found else {
        return Err(WorkspaceError::GitUnavailable(
            "no git executable found outside the workspace".to_string(),
        ));
    };

    let mut cmd = Command::new(&path);
    cmd.arg("--version")
        .env_clear()
        .envs(isolated_base_env())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output =
        run_with_timeout(&mut cmd, None, timeout, None).map_err(WorkspaceError::GitUnavailable)?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    match parse_version(&text) {
        Some(version) if version >= MIN_GIT_VERSION => Ok(GitBinary {
            path,
            work_tree: None,
            line_endings: Vec::new(),
        }),
        Some((major, minor)) => Err(WorkspaceError::GitUnavailable(format!(
            "git {major}.{minor} is too old; {}.{} or newer is required",
            MIN_GIT_VERSION.0, MIN_GIT_VERSION.1
        ))),
        None => Err(WorkspaceError::GitUnavailable(format!(
            "unexpected `git --version` output: {}",
            text.trim()
        ))),
    }
}

struct CmdOutput {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    /// Whether output was left out because of the limit.
    cut: bool,
}

fn run_with_timeout(
    cmd: &mut Command,
    stdin: Option<Vec<u8>>,
    timeout: Duration,
    max_stdout: Option<usize>,
) -> Result<CmdOutput, String> {
    let mut child = cmd.spawn().map_err(|err| err.to_string())?;
    let (Some(mut child_in), Some(child_out), Some(mut child_err)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err("missing standard streams".to_string());
    };

    // The pipes are served by threads so a full pipe can never deadlock, and the
    // channel gives a timeout without polling.
    std::thread::spawn(move || {
        let _ = child_in.write_all(&stdin.unwrap_or_default());
    });
    let (err_tx, err_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = child_err.read_to_end(&mut buf);
        let _ = err_tx.send(buf);
    });
    let (out_tx, out_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        // One byte more than allowed shows that there is more.
        let limit = max_stdout.map_or(u64::MAX, |max| (max as u64).saturating_add(1));
        let result = child_out.take(limit).read_to_end(&mut buf).map(|_| buf);
        let _ = out_tx.send(result);
    });

    let mut stdout = match out_rx.recv_timeout(timeout) {
        Ok(result) => result.map_err(|err| err.to_string())?,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("timed out after {}s", timeout.as_secs()));
        }
    };
    let cut = max_stdout.is_some_and(|max| stdout.len() > max);
    if cut {
        stdout.truncate(max_stdout.unwrap_or_default());
        let _ = child.kill();
    }
    let status = child.wait().map_err(|err| err.to_string())?;
    let stderr = err_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or_default();
    Ok(CmdOutput {
        status,
        stdout,
        stderr,
        cut,
    })
}

fn parse_version(text: &str) -> Option<(u32, u32)> {
    let mut parts = text.split_whitespace().nth(2)?.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// The current environment without `GIT_*` and `ZEAL_*` variables.
fn isolated_base_env() -> Vec<(OsString, OsString)> {
    without_git_and_zeal_vars(std::env::vars_os())
}

fn without_git_and_zeal_vars(
    vars: impl Iterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    vars.filter(|(key, _)| {
        let upper = key.to_string_lossy().to_ascii_uppercase();
        !upper.starts_with("GIT_") && !upper.starts_with("ZEAL_")
    })
    .collect()
}

/// Runs git against one shadow repository with all user configuration disabled.
#[derive(Debug)]
pub(crate) struct ShadowGit {
    pub git: GitBinary,
    pub git_dir: PathBuf,
    pub work_tree: PathBuf,
    /// Empty file standing in for every user-level config, ignore, and attributes file.
    pub empty_file: PathBuf,
}

impl ShadowGit {
    /// Runs one command with `index` as `GIT_INDEX_FILE` and returns its stdout.
    pub fn run<I, S>(
        &self,
        index: &Path,
        args: I,
        stdin: Option<Vec<u8>>,
    ) -> Result<Vec<u8>, WorkspaceError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.run_configured(index, args, stdin, false)
    }

    /// Runs a command with `core.ignorecase=true` on Windows (for listing and
    /// ignore checks).
    pub fn run_ignore_case<I, S>(
        &self,
        index: &Path,
        args: I,
        stdin: Option<Vec<u8>>,
    ) -> Result<Vec<u8>, WorkspaceError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.run_configured(index, args, stdin, cfg!(windows))
    }

    /// Runs `git check-ignore --no-index -z --stdin` inside `work_tree` with
    /// `excludes_file` as `core.excludesFile`. Returns ignored paths (empty when
    /// exit status is 1).
    pub fn check_ignore(
        &self,
        index: &Path,
        work_tree: &Path,
        excludes_file: &Path,
        stdin: Vec<u8>,
    ) -> Result<Vec<u8>, WorkspaceError> {
        let mut cmd = self.base_command(index, work_tree, work_tree, excludes_file, cfg!(windows));
        cmd.args(["check-ignore", "--no-index", "-z", "--stdin"]);
        let output =
            run_with_timeout(&mut cmd, Some(stdin), GIT_TIMEOUT, None).map_err(|detail| {
                WorkspaceError::Git {
                    command: "check-ignore".to_string(),
                    detail,
                }
            })?;
        // Exit code 0 = at least one ignored; 1 = none ignored; anything else = error.
        if output.status.success() || output.status.code() == Some(1) {
            return Ok(output.stdout);
        }
        let text = format_git_stderr(&output.stderr);
        Err(WorkspaceError::Git {
            command: "check-ignore".to_string(),
            detail: format!("{}: {text}", output.status),
        })
    }

    fn run_configured<I, S>(
        &self,
        index: &Path,
        args: I,
        stdin: Option<Vec<u8>>,
        ignore_case: bool,
    ) -> Result<Vec<u8>, WorkspaceError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let args: Vec<OsString> = args.into_iter().map(|a| a.as_ref().into()).collect();
        let name = args
            .first()
            .map(|a| a.to_string_lossy().into_owned())
            .unwrap_or_default();
        let fail = |detail: String| WorkspaceError::Git {
            command: name.clone(),
            detail,
        };

        let mut cmd = self.base_command(
            index,
            &self.work_tree,
            &self.git_dir,
            &self.empty_file,
            ignore_case,
        );
        cmd.args(&args);

        let output = run_with_timeout(&mut cmd, stdin, GIT_TIMEOUT, None).map_err(fail)?;
        if !output.status.success() {
            let text = format_git_stderr(&output.stderr);
            return Err(fail(format!("{}: {text}", output.status)));
        }
        Ok(output.stdout)
    }

    fn base_command(
        &self,
        index: &Path,
        work_tree: &Path,
        current_dir: &Path,
        excludes_file: &Path,
        ignore_case: bool,
    ) -> Command {
        let mut cmd = Command::new(self.git.path());
        cmd.env_clear().envs(isolated_base_env());
        cmd.env("GIT_DIR", &self.git_dir)
            .env("GIT_WORK_TREE", work_tree)
            .env("GIT_INDEX_FILE", index)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &self.empty_file)
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("LC_ALL", "C");
        for role in ["AUTHOR", "COMMITTER"] {
            cmd.env(format!("GIT_{role}_NAME"), "zeal")
                .env(format!("GIT_{role}_EMAIL"), "zeal@localhost");
        }
        for (key, value) in [
            ("core.hooksPath", self.git_dir.join("no-hooks")),
            ("core.excludesFile", excludes_file.to_path_buf()),
            ("core.attributesFile", self.empty_file.clone()),
        ] {
            let mut setting = OsString::from(format!("{key}="));
            setting.push(value);
            cmd.arg("-c").arg(setting);
        }
        let ignore_case_cfg = if ignore_case {
            "core.ignorecase=true"
        } else {
            "core.ignorecase=false"
        };
        for setting in [
            "core.autocrlf=false",
            "core.safecrlf=false",
            "core.longpaths=true",
            "core.quotePath=false",
            ignore_case_cfg,
            "core.fsmonitor=false",
            "core.untrackedCache=false",
            "gc.auto=0",
        ] {
            cmd.arg("-c").arg(setting);
        }
        cmd.current_dir(current_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd
    }
}

/// Redacts secrets from git stderr before shortening it to 500 characters.
fn format_git_stderr(stderr: &[u8]) -> String {
    let raw = String::from_utf8_lossy(stderr);
    let redacted = redact_git_text(&raw);
    redacted.trim().chars().take(500).collect()
}

#[doc(hidden)]
#[must_use]
pub fn redact_git_text(input: &str) -> String {
    let mut out = redact_pem(input);
    out = redact_bearer(&out);
    for prefix in ["sk-ant-", "sk-", "ghp_", "AIza"] {
        out = redact_prefixed(&out, prefix, 12);
    }
    redact_hex64(&out)
}

fn redact_pem(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("-----BEGIN ") {
        result.push_str(&rest[..start]);
        let after_begin = &rest[start..];
        if let Some(end_marker) = after_begin.find("PRIVATE KEY-----") {
            let search_from = end_marker + "PRIVATE KEY-----".len();
            if let Some(close_idx) = after_begin[search_from..].find("-----END ") {
                let tail = &after_begin[search_from + close_idx..];
                if let Some(close_end) = tail.find("-----") {
                    let after_end_label = &tail[close_end + 5..];
                    if let Some(final_dashes) = after_end_label.find("-----") {
                        result.push_str("[REDACTED]");
                        rest = &after_end_label[final_dashes + 5..];
                        continue;
                    }
                }
            }
            result.push_str("[REDACTED]");
            rest = "";
        } else {
            result.push_str("-----BEGIN ");
            rest = &rest[start + "-----BEGIN ".len()..];
        }
    }
    result.push_str(rest);
    result
}

fn redact_bearer(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let needle = "bearer ";
    let mut out = String::with_capacity(input.len());
    let mut idx = 0;
    while idx < input.len() {
        if let Some(rel) = lower[idx..].find(needle) {
            let pos = idx + rel;
            out.push_str(&input[idx..pos + needle.len()]);
            let mut token_start = pos + needle.len();
            while let Some(ch) = input[token_start..].chars().next() {
                if ch == ' ' || ch == '\t' {
                    out.push(ch);
                    token_start += ch.len_utf8();
                } else {
                    break;
                }
            }
            let mut token_end = token_start;
            for (off, ch) in input[token_start..].char_indices() {
                if is_token_char(ch) {
                    token_end = token_start + off + ch.len_utf8();
                } else {
                    break;
                }
            }
            if token_end.saturating_sub(token_start) >= 8 {
                out.push_str("[REDACTED]");
            } else {
                out.push_str(&input[token_start..token_end]);
            }
            idx = token_end;
        } else {
            out.push_str(&input[idx..]);
            break;
        }
    }
    out
}

fn redact_prefixed(input: &str, prefix: &str, min_total_len: usize) -> String {
    let mut out = String::with_capacity(input.len());
    let mut idx = 0;
    while idx < input.len() {
        if let Some(rel) = input[idx..].find(prefix) {
            let pos = idx + rel;
            let prev_is_token = input[..pos]
                .chars()
                .next_back()
                .is_some_and(|ch| ch.is_ascii_alphanumeric());
            if prev_is_token {
                out.push_str(&input[idx..pos + prefix.len()]);
                idx = pos + prefix.len();
                continue;
            }
            out.push_str(&input[idx..pos]);
            let mut end = pos + prefix.len();
            for (off, ch) in input[end..].char_indices() {
                if is_token_char(ch) {
                    end = pos + prefix.len() + off + ch.len_utf8();
                } else {
                    break;
                }
            }
            if end.saturating_sub(pos) >= min_total_len {
                out.push_str("[REDACTED]");
            } else {
                out.push_str(&input[pos..end]);
            }
            idx = end;
        } else {
            out.push_str(&input[idx..]);
            break;
        }
    }
    out
}

fn redact_hex64(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.char_indices().peekable();
    let mut run_start: Option<usize> = None;
    let mut last_end = 0;
    while let Some((idx, ch)) = chars.next() {
        if ch.is_ascii_hexdigit() {
            if run_start.is_none() {
                run_start = Some(idx);
            }
            let next_is_hex = chars.peek().is_some_and(|(_, nc)| nc.is_ascii_hexdigit());
            if !next_is_hex && let Some(start) = run_start.take() {
                let end = idx + ch.len_utf8();
                out.push_str(&input[last_end..start]);
                if end - start >= 64 {
                    out.push_str("[REDACTED]");
                } else {
                    out.push_str(&input[start..end]);
                }
                last_end = end;
            }
        }
    }
    if last_end < input.len() {
        out.push_str(&input[last_end..]);
    }
    out
}

fn is_token_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '+' | '/' | '=')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_platform_version_strings() {
        assert_eq!(parse_version("git version 2.45.0.windows.1"), Some((2, 45)));
        assert_eq!(
            parse_version("git version 2.39.5 (Apple Git-154)"),
            Some((2, 39))
        );
        assert_eq!(parse_version("nonsense"), None);
    }

    #[test]
    fn hooks_and_filters_of_all_scopes_are_switched_off() {
        let listing = "global\0filter.lfs.process\0global\0hook.mine.command\0\
                       local\0filter.a.b=c.clean\0worktree\0hook.x.y.event\0\
                       local\0hook.jobs\0local\0core.bare\0";
        let overrides = overrides_for(listing);
        let keys: Vec<&str> = overrides.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "filter.a.b=c.clean",
                "filter.a.b=c.process",
                "filter.a.b=c.required",
                "filter.a.b=c.smudge",
                "filter.lfs.clean",
                "filter.lfs.process",
                "filter.lfs.required",
                "filter.lfs.smudge",
                "hook.mine.enabled",
                "hook.x.y.enabled",
            ]
        );
        assert_eq!(overrides["hook.x.y.enabled"], "false");
    }

    #[test]
    fn inherited_git_and_zeal_variables_are_dropped() {
        let vars = ["GIT_DIR", "git_config_parameters", "ZEAL_STATE_DIR", "PATH"]
            .map(|key| (OsString::from(key), OsString::from("v")));
        let kept = without_git_and_zeal_vars(vars.into_iter());
        assert_eq!(kept, [(OsString::from("PATH"), OsString::from("v"))]);
    }

    #[test]
    fn git_inside_the_workspace_is_never_used() {
        let ws = tempfile::TempDir::new().expect("tempdir");
        let planted = ws
            .path()
            .join(if cfg!(windows) { "git.exe" } else { "git" });
        std::fs::write(&planted, b"planted").expect("write");
        assert!(matches!(
            find_git(Some(&planted), ws.path()),
            Err(WorkspaceError::GitUnavailable(_))
        ));
        assert!(matches!(
            find_git(Some(Path::new("git")), ws.path()),
            Err(WorkspaceError::GitUnavailable(_))
        ));
    }

    #[test]
    fn git_version_check_times_out_if_binary_hangs() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).expect("ws");
        let fake_git = if cfg!(windows) {
            let p = dir.path().join("hang-git.cmd");
            std::fs::write(&p, "@echo off\r\nping -n 30 127.0.0.1 >nul\r\n").expect("write");
            p
        } else {
            let p = dir.path().join("hang-git.sh");
            // Another process writes it. A test that starts a child meanwhile would else
            // pass on the open file, and running it would fail with "Text file busy".
            let status = Command::new("sh")
                .args([
                    "-c",
                    "printf '#!/bin/sh\\nsleep 30\\n' >\"$0\" && chmod 755 \"$0\"",
                ])
                .arg(&p)
                .status()
                .expect("sh");
            assert!(status.success(), "could not write the script");
            p
        };
        let err = find_git_with_timeout(Some(&fake_git), &ws, Duration::from_millis(300))
            .expect_err("must time out");
        assert!(
            matches!(&err, WorkspaceError::GitUnavailable(msg) if msg.contains("timed out")),
            "expected timeout error, got {err:?}"
        );
    }

    #[test]
    fn git_stderr_redacts_secret_crossing_truncation_boundary() {
        let secret = format!("sk-ant-{}", "q8".repeat(12));
        let raw = format!("{} {secret} trailing", "e".repeat(490));
        let formatted = format_git_stderr(raw.as_bytes());
        assert!(
            !formatted.contains(&secret) && !formatted.contains("sk-ant-"),
            "secret leaked in git stderr: {formatted}"
        );
        assert!(formatted.chars().count() <= 500);
    }
}
