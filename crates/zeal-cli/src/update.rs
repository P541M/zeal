//! `zeal update` and `zeal daemon stop`.

use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
use zeal_core::ZealPaths;
use zeal_daemon::{DaemonClient, DaemonError, StopOutcome};
use zeal_tui::escape_untrusted;
use zeal_update::{ReleaseKey, ReleaseSource, UpdateError, UpdateLock, Version};

/// Longest wait for a daemon to end its work and its process.
const STOP_WAIT: Duration = Duration::from_secs(15);
/// Exit code when running work keeps the daemon from stopping.
const EXIT_BUSY: i32 = 3;
/// Longest text from a server or a manifest that is printed.
const MAX_TEXT_CHARS: usize = 300;
/// Marker file placed beside `zeal.exe` / `zeal` by installers or package managers.
const INSTALL_SOURCE_FILE: &str = ".install-source";
/// Maximum bytes read from `.install-source`.
const MAX_INSTALL_SOURCE_BYTES: u64 = 64;

/// Built without the desktop app for macOS or Linux, which is what the `-cli` tarballs hold.
/// Releases publish only the full program, so replacing such a build would add the desktop app.
const HEADLESS: bool = cfg!(all(not(windows), not(feature = "gui")));

/// How an install that must not replace itself got here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallSource {
    Winget,
    Scoop,
    Homebrew,
    /// A signed `Zeal.app`, whose signature a replaced program would break.
    MacApp,
    CliTarball,
}

impl InstallSource {
    pub fn name(self) -> &'static str {
        match self {
            Self::Winget => "winget",
            Self::Scoop => "scoop",
            Self::Homebrew => "Homebrew",
            Self::MacApp => "the macOS .dmg",
            Self::CliTarball => "the -cli tarball",
        }
    }

    /// What the user does to install a newer version.
    pub fn upgrade_step(self) -> &'static str {
        match self {
            Self::Winget => "Run `winget upgrade P541M.Zeal`",
            Self::Scoop => "Run `scoop update zeal`",
            Self::Homebrew => "Run `brew upgrade --cask zeal`",
            Self::MacApp => "Download the new .dmg and replace Zeal.app",
            Self::CliTarball => "Reinstall from the newer -cli tarball",
        }
    }

    fn from_marker(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "winget" => Some(Self::Winget),
            "scoop" => Some(Self::Scoop),
            "homebrew" | "brew" => Some(Self::Homebrew),
            _ => None,
        }
    }
}

/// Returns why `exe` must not replace itself, or `None` for portable and direct installs.
///
/// An `.install-source` marker beside the program wins (winget, scoop). A program in a macOS
/// `.app` bundle never replaces itself; Homebrew marks it in `state_dir`, because writing
/// inside the signed bundle is avoided. `headless` is true for a `-cli` tarball build.
pub fn detect_install_source(
    exe: &Path,
    state_dir: Option<&Path>,
    headless: bool,
) -> Option<InstallSource> {
    if let Some(source) = exe.parent().and_then(read_install_source_file) {
        return Some(source);
    }
    // macOS reports the path of the symlink that `zeal` was started through.
    let real = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    if is_macos_app_bundle(&real) {
        return match state_dir.and_then(read_install_source_file) {
            Some(InstallSource::Homebrew) => Some(InstallSource::Homebrew),
            _ => Some(InstallSource::MacApp),
        };
    }
    headless.then_some(InstallSource::CliTarball)
}

/// [`detect_install_source`] for this build.
pub fn install_source(exe: &Path, state_dir: &Path) -> Option<InstallSource> {
    detect_install_source(exe, Some(state_dir), HEADLESS)
}

fn read_install_source_file(dir: &Path) -> Option<InstallSource> {
    use std::io::Read;

    let path = dir.join(INSTALL_SOURCE_FILE);
    let file = std::fs::File::open(path).ok()?;
    let mut raw = String::new();
    file.take(MAX_INSTALL_SOURCE_BYTES)
        .read_to_string(&mut raw)
        .ok()?;
    InstallSource::from_marker(&raw)
}

fn is_macos_app_bundle(exe: &Path) -> bool {
    let Some(macos_dir) = exe.parent() else {
        return false;
    };
    let Some(contents_dir) = macos_dir.parent() else {
        return false;
    };
    let Some(app_dir) = contents_dir.parent() else {
        return false;
    };
    let name_eq = |p: &Path, expected: &str| {
        p.file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case(expected))
    };
    name_eq(macos_dir, "MacOS")
        && name_eq(contents_dir, "Contents")
        && app_dir
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.to_ascii_lowercase().ends_with(".app"))
}

/// What `zeal update` works on.
pub struct Update<'a> {
    pub source: &'a dyn ReleaseSource,
    /// The program to replace.
    pub exe: &'a Path,
    /// Zeal state directory, consulted for macOS `.app` bundle Homebrew markers.
    pub state_dir: Option<&'a Path>,
    /// The program is a `-cli` tarball build.
    pub headless: bool,
    pub current: &'a Version,
    pub check_only: bool,
    pub force: bool,
}

/// Where messages go.
pub struct Console<'a> {
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
}

impl Console<'_> {
    // A closed pipe must not end an installation half way, so write errors are ignored.
    fn say(&mut self, text: &str) {
        let _ = writeln!(self.out, "{}", shown(text));
    }

    fn fail(&mut self, text: &str) -> i32 {
        let _ = writeln!(self.err, "{}", shown(text));
        1
    }
}

/// Text that may hold what a server or a file said, made safe for the terminal.
fn shown(text: &str) -> String {
    let short: String = text.chars().take(MAX_TEXT_CHARS).collect();
    escape_untrusted(&short)
}

/// Removes the downloaded file unless it became the program.
struct Download(PathBuf);

impl Drop for Download {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Checks, downloads, verifies, stops the daemon and replaces the program, in this order.
/// Returns the exit code.
pub async fn run_update<Verify, VerifyDone, Stop, StopDone>(
    update: Update<'_>,
    key: Result<ReleaseKey, UpdateError>,
    verify: Verify,
    stop: Stop,
    console: &mut Console<'_>,
) -> i32
where
    Verify: FnOnce(PathBuf, Version) -> VerifyDone,
    VerifyDone: Future<Output = Result<(), UpdateError>>,
    Stop: FnOnce(bool) -> StopDone,
    StopDone: Future<Output = Result<StopOutcome, DaemonError>>,
{
    let managed = detect_install_source(update.exe, update.state_dir, update.headless);
    if !update.check_only
        && let Some(source) = managed
    {
        return console.fail(&format!(
            "Zeal was installed with {}; built-in self-update is disabled for this install. {} to upgrade.",
            source.name(),
            source.upgrade_step()
        ));
    }

    // Before any request: without a key nothing could be trusted.
    let key = match key {
        Ok(key) => key,
        Err(err) => return console.fail(&err.to_string()),
    };
    let (version, artifact) = match zeal_update::check(update.source, &key, update.current).await {
        Ok(Some(newer)) => newer,
        Ok(None) => {
            if let Some(source) = managed {
                console.say(&format!(
                    "Zeal {} is up to date. To upgrade later: {}.",
                    update.current,
                    source.upgrade_step()
                ));
            } else {
                console.say(&format!("Zeal {} is up to date.", update.current));
            }
            return 0;
        }
        Err(err @ UpdateError::NoRelease) => {
            console.say(&err.to_string());
            return 0;
        }
        Err(err) => return console.fail(&err.to_string()),
    };
    if update.check_only {
        if let Some(source) = managed {
            console.say(&format!(
                "Zeal {version} is available. Installed with {}. {}.",
                source.name(),
                source.upgrade_step()
            ));
        } else {
            console.say(&format!("Zeal {version} is available. Run `zeal update`."));
        }
        return 0;
    }

    let Some(dir) = update.exe.parent() else {
        return console.fail("the program has no directory");
    };
    let _lock = match UpdateLock::acquire(dir) {
        Ok(lock) => lock,
        Err(err) => return console.fail(&err.to_string()),
    };
    console.say(&format!("Downloading Zeal {version}..."));
    let new = match zeal_update::download(update.source, &version, &artifact, dir).await {
        Ok(path) => Download(path),
        Err(err) => return console.fail(&err.to_string()),
    };
    if let Err(err) = verify(new.0.clone(), version.clone()).await {
        return console.fail(&err.to_string());
    }
    match stop(update.force).await {
        Ok(StopOutcome::NotRunning | StopOutcome::Stopped) => {}
        Ok(StopOutcome::Busy(work)) => {
            console.say(&work);
            console.say("Nothing was changed. Run `zeal update --force` to interrupt the work.");
            return EXIT_BUSY;
        }
        Err(err) => {
            return console.fail(&format!(
                "Zeal could not be stopped, nothing was changed: {err}"
            ));
        }
    }
    if let Err(err) = zeal_update::replace_program(&new.0, update.exe) {
        return console.fail(&err.to_string());
    }
    console.say(&format!(
        "Zeal {version} is installed. Open windows keep the old version until you close them."
    ));
    0
}

/// Updates the running program from the published releases.
pub async fn update(paths: &ZealPaths, check_only: bool, force: bool) -> anyhow::Result<i32> {
    let exe = std::env::current_exe()?;
    let current = Version::parse(env!("CARGO_PKG_VERSION"))?;
    let mut console = Console {
        out: &mut std::io::stdout(),
        err: &mut std::io::stderr(),
    };
    Ok(run_update(
        Update {
            source: &zeal_update::GithubReleases,
            exe: &exe,
            state_dir: Some(&paths.state_dir),
            headless: HEADLESS,
            current: &current,
            check_only,
            force,
        },
        ReleaseKey::embedded(),
        |new, version| async move { zeal_update::verify_program(&new, &version).await },
        |force| DaemonClient::stop_daemon(paths, force, STOP_WAIT),
        &mut console,
    )
    .await)
}

/// `zeal daemon stop`. Returns the exit code.
pub async fn stop_daemon(paths: &ZealPaths, force: bool) -> i32 {
    let mut console = Console {
        out: &mut std::io::stdout(),
        err: &mut std::io::stderr(),
    };
    match DaemonClient::stop_daemon(paths, force, STOP_WAIT).await {
        Ok(StopOutcome::NotRunning) => console.say("Zeal is not running."),
        Ok(StopOutcome::Stopped) => console.say("Zeal stopped."),
        Ok(StopOutcome::Busy(work)) => {
            console.say(&work);
            console.say("Run `zeal daemon stop --force` to interrupt the work.");
            return EXIT_BUSY;
        }
        Err(err) => return console.fail(&err.to_string()),
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;
    use zeal_update::{BoxFuture, ByteStream, TARGET};

    const NEW: &[u8] = b"the new program";
    const OLD: &[u8] = b"the old program";

    type Log = Arc<Mutex<Vec<&'static str>>>;

    fn note(log: &Log, step: &'static str) {
        log.lock().expect("log").push(step);
    }

    struct Fake {
        /// `None` when nothing is published.
        manifest: Option<(Vec<u8>, String)>,
        log: Log,
    }

    impl ReleaseSource for Fake {
        fn manifest<'a>(&'a self) -> BoxFuture<'a, Result<(Vec<u8>, String), UpdateError>> {
            note(&self.log, "manifest");
            Box::pin(async move { self.manifest.clone().ok_or(UpdateError::NoRelease) })
        }

        fn artifact<'a>(
            &'a self,
            _version: &'a Version,
            _file: &'a str,
        ) -> BoxFuture<'a, Result<ByteStream, UpdateError>> {
            note(&self.log, "download");
            Box::pin(async { Ok(Box::pin(std::io::Cursor::new(NEW)) as ByteStream) })
        }
    }

    struct Release {
        dir: TempDir,
        exe: PathBuf,
        key: String,
        fake: Fake,
        log: Log,
    }

    fn tool(args: &[&str], signing_key: Option<&str>) -> String {
        let args: Vec<String> = args.iter().map(ToString::to_string).collect();
        let mut out = Vec::new();
        zeal_update::tool::run(&args, signing_key, &mut out).expect("release tool");
        String::from_utf8(out).expect("text")
    }

    /// An installed program and a signed release of `version`.
    fn release(version: &str) -> Release {
        let dir = TempDir::new().expect("tempdir");
        let path = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        let key = tool(&["keygen", &path("private")], None).trim().to_string();
        let suffix = if TARGET.contains("windows") {
            ".exe"
        } else {
            ""
        };
        let file = path(&format!("zeal-{version}-{TARGET}{suffix}"));
        std::fs::write(&file, NEW).expect("artifact");
        let manifest = tool(&["manifest", version, "2027-01-15", &file], None);
        std::fs::write(path("release.json"), &manifest).expect("manifest");
        let private = std::fs::read_to_string(path("private")).expect("private key");
        let signature = tool(&["sign", &path("release.json")], Some(&private));

        let install = dir.path().join("install");
        std::fs::create_dir(&install).expect("install directory");
        let exe = install.join("zeal.exe");
        std::fs::write(&exe, OLD).expect("program");
        let log = Log::default();
        Release {
            exe,
            key,
            fake: Fake {
                manifest: Some((manifest.into_bytes(), signature)),
                log: Arc::clone(&log),
            },
            log,
            dir,
        }
    }

    struct Ran {
        code: i32,
        out: String,
        err: String,
        forced: Option<bool>,
    }

    async fn run(
        release: &Release,
        check_only: bool,
        force: bool,
        stopped: Result<StopOutcome, DaemonError>,
        verified: Result<(), UpdateError>,
    ) -> Ran {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut forced = None;
        let current = Version::parse("0.1.0").expect("version");
        let code = tokio::time::timeout(
            Duration::from_secs(30),
            run_update(
                Update {
                    source: &release.fake,
                    exe: &release.exe,
                    state_dir: None,
                    headless: false,
                    current: &current,
                    check_only,
                    force,
                },
                ReleaseKey::from_base64(&release.key),
                |new, _| {
                    note(&release.log, "verify");
                    assert_eq!(std::fs::read(new).expect("downloaded"), NEW);
                    async move { verified }
                },
                |force| {
                    note(&release.log, "stop");
                    forced = Some(force);
                    assert_eq!(std::fs::read(&release.exe).expect("program"), OLD);
                    async move { stopped }
                },
                &mut Console {
                    out: &mut out,
                    err: &mut err,
                },
            ),
        )
        .await
        .expect("in time");
        Ran {
            code,
            out: String::from_utf8(out).expect("text"),
            err: String::from_utf8(err).expect("text"),
            forced,
        }
    }

    fn steps(release: &Release) -> Vec<&'static str> {
        release.log.lock().expect("log").clone()
    }

    fn files_beside_the_program(release: &Release) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(release.dir.path().join("install"))
            .expect("read")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .filter(|name| !name.starts_with("zeal.exe.old-"))
            .collect();
        names.sort();
        names
    }

    fn unchanged(release: &Release) {
        assert_eq!(std::fs::read(&release.exe).expect("program"), OLD);
        assert_eq!(files_beside_the_program(release), ["zeal.exe"]);
    }

    #[tokio::test]
    async fn the_program_is_replaced_after_download_verification_and_stop() {
        let release = release("0.2.0");
        let ran = run(&release, false, true, Ok(StopOutcome::Stopped), Ok(())).await;
        assert_eq!(ran.code, 0, "{}", ran.err);
        assert_eq!(steps(&release), ["manifest", "download", "verify", "stop"]);
        assert_eq!(ran.forced, Some(true));
        assert_eq!(std::fs::read(&release.exe).expect("program"), NEW);
        assert_eq!(files_beside_the_program(&release), ["zeal.exe"]);
        assert!(ran.out.contains("Zeal 0.2.0 is installed."), "{}", ran.out);
    }

    #[tokio::test]
    async fn a_busy_daemon_leaves_the_program_as_it_is() {
        let release = release("0.2.0");
        let busy = StopOutcome::Busy("Zeal is busy: 1 running turn.".to_string());
        let ran = run(&release, false, false, Ok(busy), Ok(())).await;
        assert_eq!(ran.code, EXIT_BUSY);
        assert_eq!(ran.forced, Some(false));
        assert!(ran.out.contains("1 running turn"), "{}", ran.out);
        assert!(ran.out.contains("zeal update --force"), "{}", ran.out);
        unchanged(&release);
    }

    #[tokio::test]
    async fn a_failed_stop_or_verification_changes_nothing() {
        let first = release("0.2.0");
        let ran = run(&first, false, false, Err(DaemonError::StopTimeout), Ok(())).await;
        assert_eq!(ran.code, 1);
        assert!(ran.err.contains("did not stop in time"), "{}", ran.err);
        unchanged(&first);

        let second = release("0.2.0");
        let failed = Err(UpdateError::Install("wrong version".to_string()));
        let ran = run(&second, false, false, Ok(StopOutcome::Stopped), failed).await;
        assert_eq!(ran.code, 1);
        assert_eq!(steps(&second), ["manifest", "download", "verify"]);
        unchanged(&second);
    }

    #[tokio::test]
    async fn no_release_and_no_newer_version_are_not_errors() {
        let mut nothing = release("0.2.0");
        nothing.fake.manifest = None;
        let ran = run(&nothing, false, false, Ok(StopOutcome::NotRunning), Ok(())).await;
        assert_eq!(ran.code, 0);
        assert_eq!(ran.out.trim(), "No release has been published yet.");
        unchanged(&nothing);

        let same = release("0.1.0");
        let ran = run(&same, false, false, Ok(StopOutcome::NotRunning), Ok(())).await;
        assert_eq!(ran.code, 0);
        assert_eq!(ran.out.trim(), "Zeal 0.1.0 is up to date.");
        assert_eq!(steps(&same), ["manifest"]);
    }

    #[tokio::test]
    async fn check_only_downloads_nothing() {
        let release = release("0.2.0");
        let ran = run(&release, true, false, Ok(StopOutcome::Stopped), Ok(())).await;
        assert_eq!(ran.code, 0);
        assert_eq!(
            ran.out.trim(),
            "Zeal 0.2.0 is available. Run `zeal update`."
        );
        assert_eq!(steps(&release), ["manifest"]);
        unchanged(&release);
    }

    #[tokio::test]
    async fn without_a_key_nothing_is_asked() {
        let mut release = release("0.2.0");
        release.key = String::new();
        let ran = run(&release, false, false, Ok(StopOutcome::Stopped), Ok(())).await;
        assert_eq!(ran.code, 1);
        assert!(steps(&release).is_empty());
        unchanged(&release);
    }

    #[test]
    fn printed_text_cannot_control_the_terminal() {
        let text = shown(&format!("a\u{1b}[2J\u{202e}{}", "x".repeat(1000)));
        assert!(
            !text.contains('\u{1b}') && !text.contains('\u{202e}'),
            "{text}"
        );
        assert!(text.len() < MAX_TEXT_CHARS + 32);
    }

    fn write_install_source(release: &Release, value: &str) {
        std::fs::write(
            release.dir.path().join("install").join(INSTALL_SOURCE_FILE),
            value,
        )
        .expect("install source marker");
    }

    #[tokio::test]
    async fn managed_installs_block_self_update_and_guide_check_mode() {
        for (marker, expected_name, expected_cmd) in [
            ("winget\n", "winget", "winget upgrade P541M.Zeal"),
            ("scoop", "scoop", "scoop update zeal"),
            ("HOMEBREW\r\n", "Homebrew", "brew upgrade --cask zeal"),
        ] {
            let release = release("0.2.0");
            write_install_source(&release, marker);

            // Even with --force, self-update refuses before any network or lock call.
            let ran = run(&release, false, true, Ok(StopOutcome::Stopped), Ok(())).await;
            assert_eq!(ran.code, 1, "marker={marker:?}");
            assert!(
                ran.err.contains(expected_name) && ran.err.contains(expected_cmd),
                "marker={marker:?} err={}",
                ran.err
            );
            assert!(steps(&release).is_empty(), "marker={marker:?}");
            assert_eq!(std::fs::read(&release.exe).expect("program"), OLD);

            // --check still reports the update and points to the package manager.
            let checked = run(&release, true, false, Ok(StopOutcome::Stopped), Ok(())).await;
            assert_eq!(checked.code, 0, "marker={marker:?} err={}", checked.err);
            assert!(
                checked.out.contains("Zeal 0.2.0 is available.")
                    && checked.out.contains(expected_name)
                    && checked.out.contains(expected_cmd),
                "marker={marker:?} out={}",
                checked.out
            );
            assert_eq!(steps(&release), ["manifest"]);
        }

        // Up-to-date --check still notes package-manager ownership.
        let same = release("0.1.0");
        write_install_source(&same, "winget\n");
        let checked = run(&same, true, false, Ok(StopOutcome::NotRunning), Ok(())).await;
        assert_eq!(checked.code, 0, "{}", checked.err);
        assert!(
            checked.out.contains("Zeal 0.1.0 is up to date.")
                && checked.out.contains("winget upgrade P541M.Zeal"),
            "{}",
            checked.out
        );
    }

    #[tokio::test]
    async fn manual_and_unmarked_installs_allow_normal_update() {
        for marker in [None, Some("manual\n"), Some("unknown\n")] {
            let release = release("0.2.0");
            if let Some(value) = marker {
                write_install_source(&release, value);
            }
            assert_eq!(detect_install_source(&release.exe, None, false), None);
            let ran = run(&release, false, true, Ok(StopOutcome::Stopped), Ok(())).await;
            assert_eq!(ran.code, 0, "marker={marker:?} err={}", ran.err);
            assert_eq!(std::fs::read(&release.exe).expect("program"), NEW);
        }
    }

    #[test]
    fn app_bundles_and_cli_tarballs_do_not_replace_themselves() {
        let state = TempDir::new().expect("state dir");
        let marker = state.path().join(INSTALL_SOURCE_FILE);
        let app = Path::new("/Applications/Zeal.app/Contents/MacOS/zeal");
        let standalone = Path::new("/usr/local/bin/zeal");
        let detect = |exe, headless| detect_install_source(exe, Some(state.path()), headless);

        // Only a Homebrew marker in the state directory changes who upgrades the bundle.
        assert_eq!(detect(app, false), Some(InstallSource::MacApp));
        std::fs::write(&marker, "winget\n").expect("marker");
        assert_eq!(detect(app, false), Some(InstallSource::MacApp));
        std::fs::write(&marker, "homebrew\n").expect("marker");
        assert_eq!(detect(app, false), Some(InstallSource::Homebrew));

        assert_eq!(detect(standalone, false), None);
        assert_eq!(detect(standalone, true), Some(InstallSource::CliTarball));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_into_an_app_bundle_does_not_replace_itself() {
        let dir = TempDir::new().expect("tempdir");
        let bundle = dir.path().join("Zeal.app/Contents/MacOS");
        std::fs::create_dir_all(&bundle).expect("bundle");
        std::fs::write(bundle.join("zeal"), OLD).expect("program");
        let link = dir.path().join("zeal");
        std::os::unix::fs::symlink(bundle.join("zeal"), &link).expect("symlink");
        assert_eq!(
            detect_install_source(&link, None, false),
            Some(InstallSource::MacApp)
        );
    }
}
