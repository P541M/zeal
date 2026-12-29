# Contributing to Zeal

Thank you for contributing to Zeal. This guide covers local setup, repository conventions, verification commands, and pull request expectations.

## Privacy and Security

**Do not include secrets, credentials, or private project data in issues, discussions, or pull requests.** Never paste API keys, OAuth tokens, GitHub personal access tokens, daemon UI control tokens, Internal MCP Bridge bearer tokens, `.env` files, private repository source code, or unredacted files from `~/.local/state/zeal/` (`zeal.db`, audit logs, shadow Git repositories, or raw transcripts).

**Do not open a public issue or pull request for a suspected security vulnerability.** Report vulnerabilities privately following [`SECURITY.md`](SECURITY.md) via [GitHub Security Advisories](https://github.com/P541M/zeal/security/advisories/new).

## Setup and Prerequisites

- **Rust:** Stable toolchain via [rustup](https://rustup.rs/) (Edition 2024, minimum supported version `1.86`), with `rustfmt` and `clippy`:

  ```bash
  rustup component add rustfmt clippy
  ```

- **Git:** `2.32` or newer on `PATH` (used for shadow checkpoints and isolated worktrees).
- **Python:** `3.11` or newer (used only to regenerate and verify `CODEBASE.md` via `.github/scripts/codebase.py`).
- **Platform build dependencies** (matching CI in [`.github/workflows/ci.yml`](.github/workflows/ci.yml)):
  - **Windows:** MSVC toolchain (Visual Studio Build Tools with *Desktop development with C++*).
  - **Linux (Debian / Ubuntu):**

    ```bash
    sudo apt-get update
    sudo apt-get install -y bubblewrap libdbus-1-dev libasound2-dev libfontconfig1-dev libwayland-dev \
      libxkbcommon-x11-dev libxcb-xkb-dev libxcb-shape0-dev libxcb-xfixes0-dev libvulkan-dev
    ```

  - **macOS:** Xcode Command Line Tools and the Metal shader toolchain for GPUI:

    ```bash
    xcrun metal --version || xcodebuild -downloadComponent MetalToolchain
    ```

### Quick Local Run

```bash
cargo build -p zeal-cli
cargo run -p zeal-cli -- --no-daemon --backend echo
```

The `echo` backend lets you test TUI attach, streaming, and session flow locally without API keys or external CLI tools.

## Architecture and Required Reading

Before investigating or changing code, read:

1. [`AGENTS.md`](AGENTS.md) — Permanent engineering rules, crate boundaries, and testing policy.
2. [`CODEBASE.md`](CODEBASE.md#start) — Start with only the first 48 lines (the task index), then open the relevant sections by ID.
3. [`docs/ARCHITECTURE_SPEC.md`](docs/ARCHITECTURE_SPEC.md) — System architecture, protocol, and data schema.
4. [`docs/UI_STYLE.md`](docs/UI_STYLE.md) — Required before designing, changing, or reviewing any desktop (`zeal-gui`) or terminal (`zeal-tui`) UI.

### Core Principles and Invariants

- **Pure Rust, zero Node/Electron runtime:** Keep dependencies lean and avoid external C/C++ build chains where pure Rust or bundled crates exist.
- **Headless core, thin frontends:** Orchestration, permissions, persistence, and session state belong in `zeal-core` and `zeal-daemon`. Clients (`zeal-tui`, `zeal-gui`, `zeal-cli`) speak only `zeal-protocol`.
- **Strict one-way crate boundaries:** Respect the dependency graph documented in [`AGENTS.md`](AGENTS.md#2-crate-boundaries). For example, `zeal-protocol` has no dependency on `zeal-core`, `zeal-daemon`, `rusqlite`, or UI crates, and `zeal-core` never depends on `zeal-daemon`, `zeal-tui`, or `zeal-gui`.
- **Windows-first cross-platform design (D16):** Windows is the primary dev/test target; macOS and Linux are supported. Use `std::path::Path` / `PathBuf`, handle long paths (`\\?\`), and keep repository files LF-terminated.
- **TUI stays a daily driver (D2):** Never break interactive TUI attach or streaming.
- **Non-negotiable security invariants:**
  - **D6 — Authoritative permission broker:** External CLIs never run in bypass/YOLO mode by default, and adapters fail closed if permission interception cannot be verified.
  - **D18 — Authenticated control plane:** `zeal-daemon` requires the 256-bit UI control token in `Hello` and checks peer PID ancestry to reject privileged commands from spawned descendants; the Internal MCP Bridge uses scoped hashed bearer tokens.
  - **D19 — Explicit workspace trust:** Repo-local executable configs stay inert until hash-pinned user trust is granted, and project configs may only tighten global policy.
  - **D20 — OS process-tree sandboxing:** Spawned shells, external agents, and `stdio` MCP servers run inside `SandboxRunner` with `ZEAL_*` variables scrubbed; restrictions the OS cannot enforce are refused rather than silently skipped.
  - **Protected paths:** `.git/**`, `.zeal/**`, `.env*`, and `~/.local/state/zeal/**` are protected from silent agent reads/writes.

## Development and Verification Commands

Run these checks from the repository root before opening or updating a PR:

```powershell
# Formatting, lints, and full workspace tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

On Windows with PowerShell 7, you can also run the same grouped runner used by CI:

```powershell
./.github/scripts/test-workspace.ps1 -Group frontend   # zeal-gui, zeal-tui, zeal-cli
./.github/scripts/test-workspace.ps1 -Group engine     # slow zeal-core integration suites
./.github/scripts/test-workspace.ps1 -Group backend    # zeal-core (rest), zeal-daemon, zeal-protocol
./.github/scripts/test-workspace.ps1 -Group platform   # remaining workspace crates
./.github/scripts/test-workspace.ps1 -Group all
```

### Keeping `CODEBASE.md` Up to Date

Whenever you add, remove, or rename tracked paths, or change commands, events, configuration fields, SQL schema, or behavior:

1. Stage new, removed, or renamed paths (`git add` / `git rm`).
2. Update the relevant human-written sections above the generated marker in `CODEBASE.md` when behavior, routes, or decisions change.
3. Regenerate and verify the generated reference:

```powershell
python .github/scripts/codebase.py --write
python .github/scripts/codebase.py
```

Stage the updated `CODEBASE.md` alongside your changes.

### CI Pipeline

[`.github/workflows/ci.yml`](.github/workflows/ci.yml) runs:

- **`changes`** (`ubuntu-latest`): Runs `python3 .github/scripts/codebase.py` and checks whether a pull request only changes `README.md`, `AGENTS.md`, `CODEBASE.md`, `SECURITY.md`, or Markdown under `docs/`.
- **`lint`** (`windows-latest`): Runs `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D warnings`.
- **`check`** (`windows-latest`): Runs `./.github/scripts/test-workspace.ps1 -Group` across `frontend`, `engine`, `backend`, and `platform`.
- **`unix`** (`ubuntu-latest`, `macos-latest`): Installs platform dependencies (including `bubblewrap` on Ubuntu and Metal toolchain on macOS) and runs `cargo clippy --keep-going --workspace --all-targets -- -D warnings` and `cargo test --workspace --no-fail-fast`.
- **`summary`** (`ubuntu-latest`): Gates merges on all required jobs (docs-only PRs skip `lint`, `check`, and `unix`; every push to `main` runs the full pipeline).

### Testing Conventions

- **TDD:** Write a failing test first, implement the minimal fix, and verify.
- **Keep tests fast and targeted:** Add tests only for behavior that can realistically break (bug fixes, security invariants, public contracts, non-trivial logic). Check whether an existing test covers the case or can be extended, and reuse existing integration-test executables (for example, `cargo test -p zeal-core --test engine_turns`).
- **Isolate state for parallel runs:** Always use `tempfile::TempDir` for state/config directories and unique IPC pipe/socket names so parallel tests never collide on Windows file locks.
- **No flaky timing waits:** Prefer event or channel synchronization over `sleep` in async tests.
- **Deterministic adapter tests:** External CLI adapters use recorded-transcript contract fixtures under `tests/fixtures/` so CI runs without live API keys or subscriptions.

If Windows Defender quarantines a temporary `launcher.exe` during AppContainer tests, follow the guidance in [`README.md`](README.md#defender-alerts-during-appcontainer-tests) and do not add an antivirus exclusion.

## Contribution and Pull Request Expectations

- **Discuss large changes first:** Open an issue before starting large features, protocol changes, or architectural refactors so design and scope are aligned early.
- **Small, logical commits:** Keep commits focused and easy to review.
- **Clear PR descriptions:** Summarize what changed and why, note how you verified it, and link the issue with `Closes #<issue>`.
- **Errors and logging:** Use `thiserror` for typed library errors (`zeal-protocol`, `zeal-core`, `zeal-daemon`); reserve `anyhow` for `zeal-cli`. Never use `.unwrap()` or `.expect()` in library code outside tests. Log with `tracing` and never write diagnostics to `stdout` in TUI or `--json` modes (write to file or `stderr`).
- **Line endings:** Preserve existing line endings when editing user files and keep repository source files using LF.
- **UI changes:** Follow the [review checklist in `docs/UI_STYLE.md`](docs/UI_STYLE.md#review-checklist). In your PR description, report which states you inspected visually versus which you checked only in code or tests, and run the contrast checks when changing text roles.
- **Documentation and index:** Update `CODEBASE.md` and any affected documentation in the same PR.

## License

Zeal is dual-licensed under either of:

- Apache License, Version 2.0 ([`LICENSE-APACHE`](LICENSE-APACHE))
- MIT License ([`LICENSE-MIT`](LICENSE-MIT))

at your option. Contributions are submitted under the same dual license.
