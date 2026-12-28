# Phase 5B — Network Allowlist, System Call Filter and AppContainer Implementation Plan

> **Status:** Done, except for the manual list in Task 6, for which no result is recorded.

Steps use checkboxes (`- [ ]`). Work task by task; each task ends with a commit that leaves the workspace green and the TUI usable.

**Goal:** Sandboxed processes reach only listed hosts, enforced by the operating system or refused, and get tighter limits where these really hold.

**Architecture:** `zeal-sandbox` gets pure rules, a forward proxy, a BPF generator and the launcher `zeal sandbox-exec`. The operating system cuts the network (namespace, Seatbelt, AppContainer) and leaves only the proxy. `zeal-core` builds the policies and runs one proxy per daemon.

**Tech Stack:** Rust 2024, tokio, `windows-sys` 0.59, `libc`. No new external crate.

**Spec:** `docs/superpowers/specs/2026-12-26-phase-5b-design.md`. Read it first; `§` refers to it.

## Global Constraints

- **Honesty:** a limit is enforced by the OS or the process does not start. Proxy variables never count as a limit, in code, text or `zeal health`.
- **No weaker behaviour:** with default settings, policies, arguments and errors equal those of today, except for the system call filter on Linux. The present tests in `zeal-sandbox` and `zeal-core/src/sandbox.rs` stay unchanged except for new struct fields.
- `SandboxCapabilities.fs_write_isolation` stays `false` on Windows. `read_only` stays refused there.
- **Crates:** `zeal-sandbox` depends only on `zeal-protocol`. `Cargo.lock` does not change. No protocol or database change.
- **Limits:** request head 16 KiB and 10 s; 256 connections; 50 kept refusals; connect 10 s.
- **Logs:** host and port only, never paths, queries or headers.
- **Errors:** `thiserror`; no `.unwrap()` / `.expect()` outside tests. Every `unsafe` block has a `// SAFETY:` line.
- **Tests:** timeouts on every wait, no sleeps, no internet, no administrator rights. Code for Unix is split into pure functions that compile and are tested on every OS.
- **Text:** no tool attribution. Sources use LF.

**Checks before every commit**, the last two at the same time:

```bash
cargo fmt --all -- --check
CARGO_TARGET_DIR=target/clippy cargo clippy --workspace --all-targets -j 3 -- -D warnings > target/clippy.log 2>&1 &
cargo test --workspace -j 3 > target/test.log 2>&1; wait
```

Expected: no format difference, no warning, `0 failed` in every `test result:` line. For Tasks 2 to 4 also run `cargo check -p zeal-sandbox --target x86_64-unknown-linux-gnu` if that target is installed (`rustup target list --installed`); do not install it, but say in the report whether it ran.

## Order and Parallel Work

The waves and the owners of shared files for all three plans are in the section "Cross-Plan Order" of `2026-12-26-phase-5a-browser.md`. This stream runs in order, one task per wave. **Task 1 blocks Task 5 of plan 5A**, so it goes first.

| Task | Wave | Needs | Files it owns |
| :--- | :--- | :--- | :--- |
| 1 Rules and proxy | 1 | A1 | `zeal-sandbox/src/{net_policy,proxy}.rs`, `lib.rs`, `tests/net_*.rs` |
| 2 System call filter | 2 | 1 | `zeal-sandbox/src/seccomp.rs`, `lib.rs`, `tests/seccomp.rs` |
| 3 Launcher, Linux, macOS | 3 | 1, 2 | `zeal-sandbox/src/{exec,relay,policy,unix,lib}.rs`, `zeal-cli/src/hidden.rs` |
| 4 AppContainer | 4 | 3 | `zeal-sandbox/src/{windows,appcontainer,exec,lib,policy}.rs`, `Cargo.toml` of the crate, `zeal-cli/src/main.rs` |
| 5 Core wiring | 5 | 4, A7 | `zeal-core/src/{config,sandbox,engine,extensions,queue,terminal}.rs`, `engine/{browser,settings}.rs` |
| 6 Health, settings, documents | 6 | 5 | `zeal-cli/src/main.rs`, `views/settings/permissions.rs`, `AGENTS.md`, `README.md`, `docs/ARCHITECTURE_SPEC.md` |

Tasks 2 and 1 are independent of each other apart from `lib.rs`; they may swap places only if plan 5A Task 5 can wait.

## Review Focus

1. **A program that ignores the proxy variables** connects directly, by IP, IPv6, UDP or a raw socket: no connection (Tasks 3 and 4).
2. **A listed name that resolves to `127.0.0.1`, `169.254.169.254` or `::ffff:10.0.0.1`,** or gives a different answer at the second lookup: refused (Task 1).
3. **Proxy requests that two parsers read differently** (two `Host` headers, `Content-Length` with `Transfer-Encoding`, authority with user name, second request on one connection): 400 or closed (Task 1).
4. **Launcher not registered, `bwrap` missing, proxy failed to start, or container not available** while strict settings are on: nothing starts, the message names the setting (Tasks 3, 4 and 5).
5. **Changing file permissions on Windows** when a root is a link, a drive, the user folder or the state directory, or when Zeal stops in the middle: refused, or recorded so that `zeal sandbox revoke` undoes it (Task 4).

---

### Task 1: Rules and forward proxy

**Files:** Create `crates/zeal-sandbox/src/{net_policy,proxy}.rs`, `crates/zeal-sandbox/tests/{net_policy,net_proxy}.rs`. Modify `crates/zeal-sandbox/src/lib.rs`.

**Interfaces — Produces:**

```rust
// net_policy.rs
#[derive(Clone, Debug, PartialEq, Eq)] pub struct HostPattern;      // FromStr<Err = PatternError>, Display (normalised text)
impl HostPattern { pub fn matches(&self, host: &str, port: u16) -> bool; pub fn is_wildcard(&self) -> bool; pub fn is_loopback(&self) -> bool; }
pub enum NetDefault { Public, Deny }
pub struct NetPolicy { pub default: NetDefault, pub allow: Vec<HostPattern>, pub block: Vec<HostPattern>, pub internal_allow: Vec<u16>, pub internal_deny: Vec<u16> } // loopback ports
pub enum HostVerdict { Allow(AddressRule), Deny }
pub struct AddressRule { pub loopback: bool, pub private: bool }
impl NetPolicy { pub fn check_host(&self, host: &str, port: u16, loopback_open: bool) -> HostVerdict; }
pub fn check_address(ip: IpAddr, rule: AddressRule) -> bool;
// proxy.rs
pub trait Dialer: Send + Sync {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send + 'a>>;
    fn connect<'a>(&'a self, addr: SocketAddr) -> Pin<Box<dyn Future<Output = io::Result<Box<dyn ProxyStream>>> + Send + 'a>>;
}
pub trait ProxyStream: AsyncRead + AsyncWrite + Send + Unpin {}      // blanket impl
pub struct SystemDialer;
pub struct NetProxy;                                                 // stops on drop
impl NetProxy {
    pub fn start(policy: NetPolicy) -> io::Result<Self>;             // needs a tokio runtime; binds 127.0.0.1:0
    pub fn start_with(policy: NetPolicy, dialer: Arc<dyn Dialer>) -> io::Result<Self>;
    pub fn port(&self) -> u16;
    pub fn set_policy(&self, policy: NetPolicy);
    pub fn set_loopback(&self, open: bool);                          // starts closed
    pub fn refusals(&self) -> Vec<String>;                           // "host:port", newest last
    #[cfg(unix)] pub fn listen_unix(&self, path: &Path) -> io::Result<()>;
}
pub async fn serve_connection<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(stream: S, shared: Arc<ProxyShared>);
```

- [x] **Step 1: Write the failing tests**
  - `patterns_that_parse`: `example.com`, `Example.COM.` → `example.com`, `*.example.com:8443`, `127.0.0.1:3000`, `[::1]:3000`, `localhost`. `patterns_that_do_not`: `*`, `*.`, `http://a`, `a/b`, `a b`, `a:0`, `a:70000`, `a.*.b`, `münchen.de`, empty.
  - `wildcards_do_not_match_the_domain_itself`; `ports_default_to_80_and_443` (22 refused); `loopback_patterns_match_every_port`.
  - `rules_apply_in_order`: a port in both internal lists is refused; `block` beats `allow`.
  - `addresses`: a table with every row of §4.1, including `::ffff:127.0.0.1`, `64:ff9b::7f00:1`, `2002:7f00:1::`, `100.64.0.1`, `0.0.0.0`, `fd00:ec2::254`.
  - `the_gate_opens_only_local_names`: gate open: `localhost:3000` passes, `rebind.example.com` → `127.0.0.1` does not.
  - Proxy with a fake dialer: `connect_tunnels_both_ways`; `plain_http_is_rewritten` (origin-form path, one `Host`, no `Proxy-*`, `Connection: close`); `one_bad_answer_refuses_the_request`; `the_checked_address_is_dialled` (dialer changes its answer at the second call; `resolve` called once); `refused_hosts_get_403_with_the_name`; `ambiguous_requests_get_400` (each case of Review Focus 3); `a_large_or_slow_head_is_closed` (paused time); `the_257th_connection_is_refused`; `a_new_policy_applies_to_new_connections`; `dropping_the_proxy_closes_the_port`.
- [x] **Step 2:** `cargo test -p zeal-sandbox --test net_policy --test net_proxy` → does not compile.
- [x] **Step 3: Implement** §4.1 and §4.2. The parser of request heads is one pure function: `fn parse_head(bytes: &[u8]) -> Result<ProxyRequest, HeadError>`.
- [x] **Step 4:** Targeted tests, then the checks. Expected: pass.
- [x] **Step 5:** `git commit -m "feat(sandbox): add host rules and a checking forward proxy"`

### Task 2: System call filter

**Files:** Create `crates/zeal-sandbox/src/seccomp.rs`, `crates/zeal-sandbox/tests/seccomp.rs`. Modify `lib.rs`.

**Interfaces — Produces:**

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum FilterArch { X86_64, Aarch64 }
#[repr(C)] #[derive(Clone, Copy, Debug, PartialEq, Eq)] pub struct BpfInstruction { pub code: u16, pub jt: u8, pub jf: u8, pub k: u32 }
pub fn filter_program(arch: FilterArch) -> Vec<BpfInstruction>;      // pure, every OS
pub fn native_arch() -> Option<FilterArch>;                          // None outside Linux
#[cfg(target_os = "linux")] pub fn apply_to_current_thread(program: &[BpfInstruction]) -> io::Result<()>; // async-signal-safe, for pre_exec
```

- [x] **Step 1: Write the failing tests** with an interpreter for the used opcodes (`LD|W|ABS`, `JEQ`, `JGE`, `JSET`, `RET`) over a `seccomp_data` value
  - `ordinary_calls_are_allowed`: read, write, openat, execve, socket, connect, mmap, futex, clone with thread flags, `ioctl(TCGETS)`, both architectures.
  - `listed_calls_return_eperm`: every name of §4.4 with its number per architecture. The table in the test is written out by hand, not taken from the code.
  - `clone3_returns_enosys`; `clone_with_a_namespace_flag_returns_eperm` (each `CLONE_NEW*`); `terminal_injection_returns_eperm` (`TIOCSTI`, `TIOCLINUX`, also with bits set above 32).
  - `another_architecture_and_x32_calls_are_killed`.
  - `the_program_is_valid`: at most 4 096 instructions, jumps inside the program, every path ends in `RET`.
  - Linux only: `a_filtered_child_cannot_unshare` (child process calls `unshare(CLONE_NEWUSER)` and gets `EPERM`).
- [x] **Step 2:** `cargo test -p zeal-sandbox --test seccomp` → does not compile.
- [x] **Step 3: Implement.** Numbers as constants per architecture, with the source (kernel table name) in a comment. `apply_to_current_thread` sets `PR_SET_NO_NEW_PRIVS`, then `PR_SET_SECCOMP`.
- [x] **Step 4:** Checks. **Step 5:** `git commit -m "feat(sandbox): add a system call filter for linux"`

### Task 3: Launcher, Linux and macOS

**Files:** Create `crates/zeal-sandbox/src/{exec,relay}.rs`, `crates/zeal-sandbox/tests/launcher.rs`. Modify `src/{policy,unix,lib}.rs`, `tests/sandbox_runner.rs`, `crates/zeal-cli/src/hidden.rs`, struct literals of `SandboxPolicy` (`zeal-core/src/{sandbox,hooks}.rs`, `zeal-mcp/tests/stdio_client.rs`) for new fields only.

**Interfaces**
- Consumes: Tasks 1 and 2.
- Produces:

```rust
// policy.rs, new fields; defaults None / None / false / empty
SandboxPolicy { pub proxy: Option<ProxyEndpoint>, pub syscall_filter: Option<bool>, pub app_container: bool, pub app_container_read_roots: Vec<PathBuf> }
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyEndpoint { pub port: u16, pub local: Option<PathBuf> /* Unix socket or pipe name */, pub passthrough: Vec<u16> }
SandboxCapabilities { pub network_block: bool, pub network_allowlist: bool, pub syscall_filter: bool, pub app_container: bool }
// exec.rs
pub const EXEC_SUBCOMMAND: &str = "sandbox-exec";
pub fn register_launcher(path: PathBuf);                             // first call wins
pub fn launcher() -> Option<&'static Path>;
#[derive(Serialize, Deserialize)] pub struct ExecSpec { pub proxy: Option<ProxyEndpoint>, pub syscall_filter: bool, pub container: Option<ContainerSpec> }
pub fn exec_argv(launcher: &Path, spec: &ExecSpec, program: &str, args: &[String]) -> Vec<String>;   // <launcher> sandbox-exec --spec <json> -- <program> <args…>
pub fn run_exec(args: impl Iterator<Item = OsString>) -> i32;
pub fn proxy_env(port: u16) -> Vec<(String, String)>;                // the seven variables of §4.3
// relay.rs
pub async fn relay<A, B>(inside: A, upstream: B, connect_to: Option<u16>) -> io::Result<()>;  // Some(port): sends CONNECT 127.0.0.1:port first
```

`ContainerSpec` is declared here as an empty struct for Task 4. Capabilities on Linux: `network_block` = `bwrap` found; `network_allowlist` = `network_block` and launcher registered; `syscall_filter` = the same and `native_arch().is_some()`. macOS: both network values = `sandbox-exec` found. Windows: all `false` until Task 4.

`check_enforceable`, new rules in this order, for modes other than `Off`: `read_only` as today; `!allow_network` needs `network_block`, or on Windows `app_container` (policy) and the capability; `proxy.is_some()` needs `network_allowlist`, or on Windows the same pair; `syscall_filter == Some(true)` needs its capability; `app_container` needs its capability. Messages: `sandbox setting '<name>' cannot be enforced on this system`.

- [x] **Step 1: Write the failing tests**
  - `default_policies_give_the_same_arguments_as_before`: `build_bwrap_args` and `build_seatbelt_profile` compared with text recorded from the present code before the change.
  - `bwrap_with_a_proxy_unshares_the_network_and_binds_only_the_socket`; the launcher follows `--`.
  - `seatbelt_with_a_proxy_opens_two_loopback_ports_only`: exact lines; `(deny network*)` stays; the order lets the allow rule win.
  - `strict_settings_without_support_are_refused`: a table of capabilities × settings with the exact message, every OS.
  - `without_a_launcher_the_capabilities_are_false` (own process, since registration is global).
  - `the_launcher_sets_proxy_variables_and_returns_the_exit_code`: test binary as launcher and program; exit code 7 arrives; stdio passes through.
  - `the_relay_connects_a_loopback_port_to_the_proxy` and `a_passthrough_port_sends_connect_first`: `duplex` streams.
  - `a_bad_spec_exits_2_and_starts_nothing`.
  - Linux only: `a_direct_connection_fails_and_the_proxy_works` with `bwrap`; skipped **with a printed reason** if `bwrap` is missing, and then `strict_settings…` covers the refusal.
- [x] **Step 2:** `cargo test -p zeal-sandbox --test launcher` → does not compile.
- [x] **Step 3: Implement** §4.3. `wrap_command_argv` puts the launcher inside the wrapper when a proxy or the filter is active. `hidden.rs` calls `register_launcher(current_exe)` first and handles `sandbox-exec`. On Linux the launcher is still visible when its folder is covered by a masked path: bind it read-only.
- [x] **Step 4:** Checks. Expected: pass.
- [x] **Step 5:** `git commit -m "feat(sandbox): enforce the network allowlist on linux and macos"`

### Task 4: AppContainer

**Files:** Create `crates/zeal-sandbox/src/appcontainer.rs`, `crates/zeal-sandbox/tests/appcontainer.rs`. Modify `src/{windows,exec,policy,lib,proxy}.rs`, `Cargo.toml` of the crate (features of `windows-sys` only: `Win32_Security_Isolation`, `Win32_Security_Authorization`, `Win32_Storage_FileSystem`, `Win32_System_Pipes`), `crates/zeal-cli/src/main.rs` (`zeal sandbox revoke`).

**Interfaces — Produces:**

```rust
pub struct ContainerSpec { pub name: String, pub capabilities: Vec<String>, pub inner: bool }
pub enum GrantRight { ReadWrite, ReadOnly }
pub fn capability_name(path: &Path, right: GrantRight) -> String;    // pure: zeal.fs.rw.<32 hex>; path in lower case without \\?\
pub fn plan_grants(policy: &SandboxPolicy, launcher: &Path, home: &Path, windir: &Path) -> Result<Vec<(PathBuf, GrantRight)>, SandboxError>; // pure rules of §4.5
pub struct GrantLedger;                                              // <dir>/acl_grants.json
impl GrantLedger { pub fn open(dir: &Path) -> Result<Self, SandboxError>; pub fn grant(&mut self, path: &Path, right: GrantRight) -> Result<(), SandboxError>;
    pub fn revoke_all(&mut self) -> Vec<(PathBuf, Result<(), String>)>; }
pub fn remove_stale_profiles();                                      // prefix "zeal.", no living owner
pub struct ContainerCheck { pub available: bool, pub nul_device: bool }
pub fn check_container() -> ContainerCheck;                          // cached
pub const NET_CAPABILITY: &str = "zeal.net";
impl NetProxy { #[cfg(windows)] pub fn listen_pipe(&self, name: &str) -> io::Result<()>; }
```

- [x] **Step 1: Write the failing tests**
  - Pure, every OS: `capability_names_do_not_depend_on_case_or_prefix`; `grants_for_dangerous_roots_are_refused` (drive, user folder, its parent, `%WINDIR%`, state directory, a root above a denied path).
  - Windows, with a real container; each begins with `if !check_container().available` → assert that `capabilities().app_container` is `false` **and** that `app_container = true` is refused, then return:
    - `a_container_writes_only_to_granted_folders` (workspace yes; sibling folder, user folder no);
    - `a_container_has_no_direct_network`: a listener on host loopback gets no connection;
    - `a_container_reaches_a_listed_host_through_the_pipe`: fake dialer, request through `HTTP_PROXY`;
    - `another_container_cannot_open_the_pipe`: without `zeal.net`;
    - `the_profile_is_deleted_after_the_run`; `the_job_ends_everything_in_the_container`.
  - `the_ledger_is_written_before_the_change` (fails if the file cannot be written); `revoke_removes_only_recorded_entries`: other entries of the folder stay the same, compared as SDDL.
  - `default_windows_policies_are_not_wrapped`: `wrap_command_argv` returns `None` as today.
- [x] **Step 2:** `cargo test -p zeal-sandbox --test appcontainer` → does not compile.
- [x] **Step 3: Implement** §4.5. Without an AppContainer profile `CreateProcessW` fails with error 2, so create the profile first. The outer launcher passes stdio, waits, returns the code, and deletes the profile also when the start fails. The inner one starts the program with `std::process::Command`, which quotes `.cmd` files safely. If the start fails with access denied, the message names `app_container_read_roots`. Capability `app_container` = Windows, launcher registered, `check_container().available`.
- [x] **Step 4:** Checks, and by hand: `zeal sandbox revoke` on an empty ledger prints `No file permissions to remove.`
- [x] **Step 5:** `git commit -m "feat(sandbox): add an optional appcontainer on windows"`

### Task 5: Core wiring

**Files:** Modify `crates/zeal-core/src/{config,sandbox,engine,extensions,queue,terminal}.rs`, `engine/{browser,settings}.rs`. Create `crates/zeal-core/tests/network_policy.rs`.

**Interfaces — Produces:**

```rust
// config.rs, SandboxSettings, all with serde defaults
pub network_allowlist: Vec<String>, pub syscall_filter: Option<bool>, pub app_container: bool, pub app_container_read_roots: Vec<PathBuf>
// sandbox.rs
pub(crate) struct SandboxNetwork;                                    // one per engine, holds the NetProxy
impl SandboxNetwork { pub(crate) fn new(state_dir: PathBuf) -> Arc<Self>;
    pub(crate) fn apply(&self, settings: &SandboxSettings, bridge_port: Option<u16>, policy: &mut SandboxPolicy);
    pub(crate) fn settings_changed(&self, settings: &SandboxSettings); }
```

`apply`: empty list → unchanged, except in a Windows container, whose only way out is the proxy. List and `allow_network` → start the proxy if needed, set `policy.proxy`. Start fails → `policy.allow_network = false`, `warn!`, so the process is blocked or refused. Socket: `<state_dir>/sandbox/net.sock`, made readable for the sandbox by the bind only; pipe: `\\.\pipe\zeal-net-<random>`.

- [x] **Step 1: Write the failing tests**
  - `config`: `a_list_with_mode_off_is_an_error`, `app_container_with_mode_off_is_an_error`, `an_unreadable_entry_names_its_text`, `a_project_file_cannot_set_network_keys`, `old_files_load_unchanged`.
  - `every_policy_gets_the_network_plan`: turn, terminal, child, queue, review, gate and MCP server; none has `proxy: None` with a list.
  - `an_external_turn_is_refused_where_the_list_cannot_be_enforced`: with injected capabilities; the message reaches the user as the turn's error and names `network_allowlist`.
  - `a_proxy_that_cannot_start_closes_the_network`.
  - `the_bridge_port_is_passed_through_and_other_ports_are_not`.
  - `a_changed_list_applies_without_restart`.
  - `the_browser_follows_the_list`: `NetDefault::Deny` and `allow` = list + `allowed_origins` that the list contains; empty list → `Public`.
  - `defaults_are_unchanged`: a policy from default settings equals today's in every old field.
- [x] **Step 2:** `cargo test -p zeal-core --test network_policy` → does not compile.
- [x] **Step 3: Implement** §4.6. `restart_required` stays false for these keys. `remove_stale_profiles()` runs at engine start on Windows. If a terminal cannot attach in a container (spec §6), refuse terminals with `app_container = true`: "The terminal is not available with app_container".
- [x] **Step 4:** Checks. **Step 5:** `git commit -m "feat(core): apply the network allowlist to every sandboxed process"`

### Task 6: Health, settings, documents

**Files:** Modify `crates/zeal-cli/src/main.rs` (`run_health`), `crates/zeal-cli/tests/safety_net_cli.rs`, `crates/zeal-gui/src/views/settings/permissions.rs`, `crates/zeal-gui/tests/settings_and_profile.rs`, `AGENTS.md`, `README.md`, `docs/ARCHITECTURE_SPEC.md` (§8.3, §12 status of 5A to 5C).

- [x] **Step 1: Write the failing tests**
  - `health_json_lists_network_and_filter_capabilities`: keys `network_block`, `network_allowlist`, `syscall_filter`, `app_container`, `nul_device` (only Windows), each `true` or `false`.
  - `health_says_when_a_configured_limit_is_not_enforceable`: list set on default Windows → text contains `network_allowlist` and `cannot be enforced`; exit code as for other problems today.
  - GUI: `host_entries_are_checked_before_saving`; `the_section_shows_what_is_enforced`: a pure function `network_note(caps, settings) -> &'static str` with one text per column of the table in §3.
- [x] **Step 2:** Run → fail. **Step 3: Implement.** GUI rows: list of hosts (add, remove), system call filter (automatic, on, off; only shown on Linux), AppContainer with warning "Git and Git Bash do not work in it on Windows 10".
- [x] **Step 4: Documents.** README "Sandbox": the table of §3, an example with the hosts of the agent in use, "Not covered" (domain fronting, hooks, language servers, requests of Zeal itself), `zeal sandbox revoke`. Architecture §8.3: replace the known limits that no longer hold. `AGENTS.md` §2 line of `zeal-sandbox`: "… network rules, forward proxy, system call filter, AppContainer".
- [ ] **Step 5:** Checks. Then the manual list, results in the report, "not run" where the system is missing: Linux `bwrap` and macOS: `curl https://listed`, `curl https://other`, `curl --noproxy '*' https://listed`; Windows 11: `zeal health` value of `nul_device`.
- [x] **Step 6:** `git commit -m "docs(sandbox): show and explain what is enforced"`

---

## Spec Coverage

| Spec | Task | Spec | Task |
| :--- | :--- | :--- | :--- |
| §3 table | 3, 4, 5, 6 | §4.4 filter | 2, 3 |
| §4.1 rules | 1 | §4.5 AppContainer | 4 |
| §4.2 proxy | 1, 4, 5 | §4.6 wiring | 5 |
| §4.3 launcher | 3, 4 | §5 testing | all |
