//! Install and update plans for the Claude Code and Codex CLIs.
//!
//! Every command is built from the constants here and from the path of the CLI
//! that was found. Package managers and CLI self-updates can be run. Remote
//! install scripts are only shown, and a copy whose owner is unknown gets no
//! command at all.

use crate::login::{LoginContext, LoginOutcome, PidExitGuard, build_cli_command, quote_argument};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use tracing::info;
use zeal_process::{ManagedChild, apply_scrubbed_tool_env, search_path_outside_workspaces};
use zeal_protocol::{
    BackendKind, CliInstallState, CliSignIn, ProviderLoginAction, ProviderLoginFailure,
};

/// Longest time an installer or updater may run.
pub const SETUP_TIMEOUT: Duration = Duration::from_secs(10 * 60);

const CLAUDE_DOCS: &str = "https://code.claude.com/docs/en/setup";
const CODEX_DOCS: &str = "https://developers.openai.com/codex/cli";
/// The first Codex release with `codex update`.
const CODEX_SELF_UPDATE: semver::Version = semver::Version::new(0, 126, 0);

/// Platform whose install methods are proposed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Windows,
    MacOs,
    Linux,
}

impl Os {
    #[must_use]
    pub const fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Linux
        }
    }
}

/// User folders that native installers put CLIs in.
#[derive(Debug, Clone, Default)]
pub struct Places {
    pub home: Option<PathBuf>,
    pub codex_home: Option<PathBuf>,
    pub local_app_data: Option<PathBuf>,
}

impl Places {
    #[must_use]
    pub fn from_env() -> Self {
        let home = dirs::home_dir();
        let codex_home = std::env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| home.as_ref().map(|home| home.join(".codex")));
        Self {
            codex_home,
            local_app_data: std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
            home,
        }
    }
}

/// What to start when the user asks Zeal to run a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupProgram {
    /// `winget`, `npm` or `brew`, started without provider keys.
    Tool(PathBuf),
    /// The CLI's own updater, started in the CLI's environment.
    Cli(PathBuf),
}

/// The action Zeal proposes for one CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupPlan {
    pub backend: BackendKind,
    pub installed: bool,
    pub action: ProviderLoginAction,
    /// `Some` only if Zeal can run the action.
    pub program: Option<SetupProgram>,
    pub args: Vec<String>,
    /// The command to show and copy.
    pub command: Option<String>,
    pub docs_url: &'static str,
    /// Homebrew's `claude-code` cask follows the `stable` release channel.
    pub stable_channel: bool,
}

impl SetupPlan {
    #[must_use]
    pub fn runnable(&self) -> bool {
        self.program.is_some()
    }

    fn manual(mut self, command: impl Into<String>) -> Self {
        self.command = Some(command.into());
        self
    }

    /// Shows `tool args`, runnable if the tool was found.
    fn tool(mut self, name: &str, found: Option<PathBuf>, args: &[&str]) -> Self {
        let shown: Vec<String> = args.iter().map(|arg| shown_argument(arg)).collect();
        self.command = Some(format!("{name} {}", shown.join(" ")));
        self.args = args.iter().map(|arg| (*arg).to_string()).collect();
        self.program = found.map(SetupProgram::Tool);
        self
    }
}

fn shown_argument(arg: &str) -> String {
    let plain = !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./@".contains(c));
    if plain {
        arg.to_string()
    } else {
        quote_argument(arg)
    }
}

/// Builds the plan for `backend`. `configured` is the program the settings name,
/// `resolved` the file it resolves to outside every workspace, if any.
#[must_use]
pub fn plan(
    backend: BackendKind,
    configured: &Path,
    resolved: Option<&Path>,
    version: Option<&str>,
    os: Os,
    places: &Places,
    find_tool: &dyn Fn(&str) -> Option<PathBuf>,
) -> SetupPlan {
    let claude = backend == BackendKind::Claude;
    let mut plan = SetupPlan {
        backend,
        installed: resolved.is_some(),
        action: if resolved.is_some() {
            ProviderLoginAction::Update
        } else {
            ProviderLoginAction::Install
        },
        program: None,
        args: Vec::new(),
        command: None,
        docs_url: if claude { CLAUDE_DOCS } else { CODEX_DOCS },
        stable_channel: false,
    };
    let package = if claude {
        "@anthropic-ai/claude-code"
    } else {
        "@openai/codex"
    };
    let latest = format!("{package}@latest");
    match resolved {
        None => {
            // Installing elsewhere would not fix a wrong `[claude]` or `[codex] binary`.
            let default = if claude { "claude" } else { "codex" };
            if !configured
                .to_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(default))
            {
                return plan;
            }
            install(plan, os, &latest, find_tool)
        }
        Some(resolved) => match owner(backend, resolved, os, places) {
            Owner::Native => {
                let self_update = claude
                    || version
                        .and_then(|v| semver::Version::parse(v).ok())
                        .is_some_and(|v| v >= CODEX_SELF_UPDATE);
                if !self_update {
                    return plan.manual(script(backend, os));
                }
                let quoted = quote_argument(&plain_path(resolved));
                plan.command = Some(if os == Os::Windows {
                    format!("& {quoted} update")
                } else {
                    format!("{quoted} update")
                });
                plan.args = vec!["update".to_string()];
                plan.program = Some(SetupProgram::Cli(resolved.to_path_buf()));
                plan
            }
            Owner::Npm(prefix) => {
                let args = ["install", "-g", "--prefix", &prefix, &latest];
                plan.tool("npm", find_tool("npm"), &args)
            }
            Owner::Homebrew(cask) => {
                plan.stable_channel = cask == "claude-code";
                plan.tool("brew", find_tool("brew"), &["upgrade", "--cask", cask])
            }
            Owner::Winget => {
                let id = if claude {
                    "Anthropic.ClaudeCode"
                } else {
                    "OpenAI.Codex"
                };
                let args = ["upgrade", "--id", id, "--exact", "--source", "winget"];
                // The Codex manifest depends on VCRedist, which may ask for elevation.
                let winget = find_tool("winget").filter(|_| claude);
                plan.tool("winget", winget, &args)
            }
            Owner::Unknown => plan,
        },
    }
}

fn install(
    mut plan: SetupPlan,
    os: Os,
    latest: &str,
    find_tool: &dyn Fn(&str) -> Option<PathBuf>,
) -> SetupPlan {
    let claude = plan.backend == BackendKind::Claude;
    if claude
        && os == Os::Windows
        && let Some(winget) = find_tool("winget")
    {
        let args = [
            "install",
            "--id",
            "Anthropic.ClaudeCode",
            "--exact",
            "--source",
            "winget",
        ];
        return plan.tool("winget", Some(winget), &args);
    }
    if os == Os::MacOs
        && let Some(brew) = find_tool("brew")
    {
        let cask = if claude { "claude-code" } else { "codex" };
        plan.stable_channel = claude;
        return plan.tool("brew", Some(brew), &["install", "--cask", cask]);
    }
    match find_tool("npm") {
        Some(npm) => plan.tool("npm", Some(npm), &["install", "-g", latest]),
        None => {
            let script = script(plan.backend, os);
            plan.manual(script)
        }
    }
}

/// The official install script. Shown for copying, never run by Zeal.
fn script(backend: BackendKind, os: Os) -> &'static str {
    match (backend == BackendKind::Claude, os == Os::Windows) {
        (true, true) => "irm https://claude.ai/install.ps1 | iex",
        (true, false) => "curl -fsSL https://claude.ai/install.sh | bash",
        (false, true) => {
            "powershell -ExecutionPolicy ByPass -c \"irm https://chatgpt.com/codex/install.ps1 | iex\""
        }
        (false, false) => "curl -fsSL https://chatgpt.com/codex/install.sh | sh",
    }
}

enum Owner {
    /// The CLI's own installer, which updates itself.
    Native,
    /// npm, with the prefix that holds the copy.
    Npm(String),
    Homebrew(&'static str),
    Winget,
    Unknown,
}

/// `path` without the `\\?\` prefix that resolving a path adds on Windows.
fn plain_path(path: &Path) -> String {
    let text = path.display().to_string();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => rest.to_string(),
        _ => text,
    }
}

fn real_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).map_or_else(
        |_| path.to_path_buf(),
        |real| PathBuf::from(plain_path(&real)),
    )
}

/// For matching only: one separator, one case.
fn normal(path: &Path) -> String {
    plain_path(path).replace('\\', "/").to_ascii_lowercase()
}

fn owner(backend: BackendKind, resolved: &Path, os: Os, places: &Places) -> Owner {
    let claude = backend == BackendKind::Claude;
    let real = real_path(resolved);
    let paths = [normal(resolved), normal(&real)];
    let has = |marker: &str| paths.iter().any(|path| path.contains(marker));
    let under = |dir: PathBuf| paths[1].starts_with(&format!("{}/", normal(&real_path(&dir))));

    if os == Os::Windows {
        let id = if claude {
            "anthropic.claudecode"
        } else {
            "openai.codex"
        };
        if has("/microsoft/winget/links/") || has(&format!("/microsoft/winget/packages/{id}_")) {
            return Owner::Winget;
        }
    }
    let casks: &[&'static str] = if claude {
        &["claude-code", "claude-code@latest"]
    } else {
        &["codex"]
    };
    if let Some(cask) = casks.iter().find(|cask| has(&format!("/caskroom/{cask}/"))) {
        return Owner::Homebrew(cask);
    }
    if let Some(home) = &places.home {
        if claude && under(home.join(".local/share/claude/versions")) {
            return Owner::Native;
        }
        if claude && os == Os::Windows && paths[0] == normal(&home.join(".local/bin/claude.exe")) {
            return Owner::Native;
        }
    }
    if !claude {
        let standalone = places
            .codex_home
            .as_ref()
            .is_some_and(|dir| under(dir.join("packages/standalone")))
            || (os == Os::Windows
                && places
                    .local_app_data
                    .as_ref()
                    .is_some_and(|dir| under(dir.join("Programs/OpenAI/Codex/bin"))));
        if standalone {
            return Owner::Native;
        }
    }
    // Other tools keep npm-like layouts that npm must not write into.
    if ["/.volta/", "/volta/", "/pnpm/", "/.bun/", "/cellar/"]
        .iter()
        .any(|marker| has(marker))
    {
        return Owner::Unknown;
    }
    let package = if claude {
        Path::new("@anthropic-ai").join("claude-code")
    } else {
        Path::new("@openai").join("codex")
    };
    let prefix = if os == Os::Windows {
        let shim = resolved
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd"));
        resolved
            .parent()
            .filter(|dir| shim && dir.join("node_modules").join(&package).is_dir())
    } else {
        let installed = Path::new("lib/node_modules").join(&package);
        real.ancestors()
            .find(|dir| dir.ends_with(&installed))
            .and_then(|dir| dir.ancestors().nth(4))
    };
    prefix.map_or(Owner::Unknown, |dir| Owner::Npm(plain_path(dir)))
}

/// Compares what was probed with what the registry last reported.
#[must_use]
pub fn install_state(
    installed: bool,
    incompatible: bool,
    version: Option<&str>,
    latest: Option<&str>,
) -> CliInstallState {
    if !installed {
        return CliInstallState::Missing;
    }
    if incompatible {
        return CliInstallState::Incompatible;
    }
    let parse = |text: Option<&str>| text.and_then(|v| semver::Version::parse(v).ok());
    match (parse(version), parse(latest)) {
        (Some(version), Some(latest)) if latest > version => CliInstallState::UpdateAvailable,
        (Some(_), Some(_)) => CliInstallState::Current,
        _ => CliInstallState::Unknown,
    }
}

/// Runs a plan's program with its fixed arguments. All output is discarded,
/// because an installer can print registry tokens. `Succeeded` only says the
/// program exited with 0; the caller has to look for the CLI.
///
/// `tool_args` go before the arguments of a package manager, for test programs.
pub async fn run_setup(
    plan: &SetupPlan,
    tool_args: &[String],
    ctx: &LoginContext,
    cancel: CancellationToken,
) -> LoginOutcome {
    let failed = LoginOutcome::Failed(ProviderLoginFailure::CliFailed);
    let mut cmd = match &plan.program {
        Some(SetupProgram::Tool(tool)) => {
            let mut cmd = Command::new(tool);
            cmd.args(tool_args)
                .args(&plan.args)
                .current_dir(&ctx.working_dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            apply_scrubbed_tool_env(&mut cmd);
            cmd
        }
        Some(SetupProgram::Cli(cli)) => build_cli_command(
            plan.backend,
            cli,
            &plan.args,
            ctx,
            Stdio::null(),
            Stdio::null(),
            Stdio::null(),
        ),
        None => return failed,
    };
    // npm's files look up `node` themselves, which no repository may supply.
    cmd.env("PATH", search_path_outside_workspaces(&ctx.excluded_roots));
    let Ok(mut child) = ManagedChild::spawn(&mut cmd) else {
        return failed;
    };
    let pid = child.id();
    if let (Some(on_spawn), Some(pid)) = (&ctx.on_spawn, pid) {
        on_spawn(pid);
    }
    let _guard = PidExitGuard::new(pid, ctx.on_exit.clone());
    let exited = tokio::select! {
        () = cancel.cancelled() => None,
        exited = tokio::time::timeout(SETUP_TIMEOUT, child.wait()) => Some(exited),
    };
    let outcome = match exited {
        Some(Ok(Ok(status))) if status.success() => LoginOutcome::Succeeded(CliSignIn::Unknown),
        Some(Ok(_)) => failed,
        Some(Err(_)) => LoginOutcome::Failed(ProviderLoginFailure::TimedOut),
        None => LoginOutcome::Cancelled,
    };
    child.kill_tree();
    let _ = child.wait().await;
    info!(
        backend = plan.backend.as_str(),
        success = matches!(outcome, LoginOutcome::Succeeded(_)),
        "provider CLI setup finished"
    );
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_owner_gets_its_own_command_and_unknown_copies_are_never_run() {
        let root = tempfile::tempdir().expect("temp dir");
        let base = real_path(root.path());
        let file = |rel: &str| {
            let path = base.join(rel);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
            std::fs::write(&path, "").expect("file");
            path
        };
        let places = Places {
            home: Some(base.join("home")),
            codex_home: Some(base.join("home/.codex")),
            local_app_data: Some(base.join("local")),
        };
        let all_tools = |name: &str| Some(PathBuf::from(name));
        let build = |backend, path: Option<&Path>, version, os, configured: &str| {
            plan(
                backend,
                Path::new(configured),
                path,
                version,
                os,
                &places,
                &all_tools,
            )
        };
        let claude = |path: &Path, os| build(BackendKind::Claude, Some(path), None, os, "claude");
        let codex =
            |path: &Path, version, os| build(BackendKind::Codex, Some(path), version, os, "codex");
        let shown = |plan: &SetupPlan| (plan.command.clone().unwrap_or_default(), plan.runnable());

        // npm: beside the shim on Windows, under lib/node_modules elsewhere. The
        // prefix stays one argument and is quoted for display.
        let shim = file("npm prefix/codex.cmd");
        file("npm prefix/node_modules/@openai/codex/package.json");
        let npm = codex(&shim, Some("0.1.0"), Os::Windows);
        let prefix = plain_path(&base.join("npm prefix"));
        assert_eq!(npm.args[3], prefix);
        assert_eq!(
            npm.command,
            Some(format!(
                "npm install -g --prefix {} @openai/codex@latest",
                quote_argument(&prefix)
            ))
        );
        assert!(npm.runnable());
        let unix = file("usr/lib/node_modules/@anthropic-ai/claude-code/cli.js");
        let npm = claude(&unix, Os::Linux);
        assert_eq!(npm.args[3], plain_path(&base.join("usr")));

        // Self-updates.
        let native = file("home/.local/bin/claude.exe");
        let plan_native = claude(&native, Os::Windows);
        assert_eq!(plan_native.program, Some(SetupProgram::Cli(native.clone())));
        assert_eq!(plan_native.args, ["update"]);
        let standalone = file("local/Programs/OpenAI/Codex/bin/codex.exe");
        assert!(codex(&standalone, Some("0.126.0"), Os::Windows).runnable());
        let old = codex(&standalone, Some("0.125.0"), Os::Windows);
        assert!(!old.runnable());
        assert!(shown(&old).0.contains("install.ps1"));

        let cask = file("brew/Caskroom/claude-code/1.0/claude");
        let brew = claude(&cask, Os::MacOs);
        assert_eq!(
            shown(&brew),
            ("brew upgrade --cask claude-code".to_string(), true)
        );
        assert!(brew.stable_channel);

        let linked = file("AppData/Local/Microsoft/WinGet/Links/claude.exe");
        assert!(claude(&linked, Os::Windows).runnable());
        let linked = file("AppData/Local/Microsoft/WinGet/Links/codex.exe");
        let winget = codex(&linked, None, Os::Windows);
        assert!(!winget.runnable());
        assert!(
            shown(&winget)
                .0
                .starts_with("winget upgrade --id OpenAI.Codex")
        );

        // Anything else gets no command at all.
        for path in [
            "scoop/shims/claude.exe",
            "data/pnpm/claude.cmd",
            "home/.volta/tools/lib/node_modules/@anthropic-ai/claude-code/cli.js",
        ] {
            let path = file(path);
            for os in [Os::Windows, Os::Linux] {
                assert_eq!(
                    shown(&claude(&path, os)),
                    (String::new(), false),
                    "{path:?}"
                );
            }
        }

        // Missing: package managers run, scripts are only shown, and a wrong
        // custom path gets no install.
        let missing = build(BackendKind::Claude, None, None, Os::Windows, "claude");
        assert!(missing.runnable());
        assert_eq!(missing.action, ProviderLoginAction::Install);
        assert!(
            shown(&missing)
                .0
                .starts_with("winget install --id Anthropic.ClaudeCode")
        );
        let no_tools = plan(
            BackendKind::Codex,
            Path::new("codex"),
            None,
            None,
            Os::Linux,
            &places,
            &|_| None,
        );
        assert_eq!(
            shown(&no_tools),
            (
                "curl -fsSL https://chatgpt.com/codex/install.sh | sh".to_string(),
                false
            )
        );
        let custom = build(
            BackendKind::Codex,
            None,
            None,
            Os::Windows,
            r"C:\x\codex.exe",
        );
        assert_eq!(shown(&custom), (String::new(), false));
    }
}
