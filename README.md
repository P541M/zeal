# Zeal

[![CI](https://github.com/P541M/zeal/actions/workflows/ci.yml/badge.svg)](https://github.com/P541M/zeal/actions/workflows/ci.yml)
[![License: Apache-2.0 OR MIT](https://img.shields.io/badge/license-Apache--2.0%20OR%20MIT-blue.svg)](#license)

A fast, native Rust coding agent workspace (interactive `ratatui` TUI first, headless CLI, and `gpui` desktop app later) that treats its own native Rust agent engine and subscribed CLI agents (**Claude Code**, **Codex CLI**, **Gemini CLI**, **OpenCode**, and custom ACP agents) as equal, first-class peers.

> **Status:** Early development — **Phase 0 & Phase 1A complete**, next up **Phase 1B (Native Rust Agent + Codex CLI Adapter)**.

## Why Zeal?

- **Headless Daemon, Thin Clients:** All agent loops, tool execution, Git worktree management, permissions, and session persistence live in an auto-spawned local daemon (`zeal-daemon`). Multiple TUI / GUI / CLI clients attach to the exact same live session simultaneously (with `--no-daemon` in-process mode for debugging/testing).
- **Native + Subscribed CLIs as Equal Peers:** Run the native Rust agent (direct Anthropic / OpenAI / Gemini API keys) alongside bespoke Rust adapters for Claude Code (`stream-json`) and Codex (`app-server`) plus a generic ACP adapter—all behind one `AgentBackend` trait and one event log.
- **Authoritative Safety & Isolation:** Unified Permission Broker (`Plan` / `Supervised` / `Auto-Workspace` / `YOLO`), hash-pinned Workspace Trust, shadow Git checkpoints for 1-click rewind, automatic Git worktrees for parallel writers, and process-tree sandboxing.
- **Built-in Code Intelligence:** `tree-sitter` repo maps, live LSP diagnostics injected on edit, and in-process `ripgrep` search—shared with external agents via an Internal MCP Bridge.
- **Windows-First, Cross-Platform Rust:** Built and tested on Windows first (named pipes, ConPTY, Job Objects), with macOS and Linux support. Zero Electron/Node runtime.

## Documentation

- [Architecture & Feature Specification](docs/ARCHITECTURE_SPEC.md) — Full design, security model, protocol, and data schema.
- [Engineering Guidelines](AGENTS.md) — Crate boundaries, coding conventions, Windows-first rules, and testing standards.
- [Phase 0 Implementation Plan](docs/superpowers/plans/2026-12-23-phase-0-workspace-and-daemon-ipc.md) — Completed task-by-task plan for Phase 0.
- [Phase 1A Design](docs/superpowers/specs/2026-12-23-phase-1a-design.md) & [Phase 1A Implementation Plan](docs/superpowers/plans/2026-12-23-phase-1a-tui-broker-claude.md) — Completed design and task-by-task plan for Phase 1A.
- [Phase 1B Design](docs/superpowers/specs/2026-12-23-phase-1b-design.md) & [Phase 1B Implementation Plan](docs/superpowers/plans/2026-12-23-phase-1b-native-agent-and-codex.md) — Native Rust agent (`zeal-llm`, `zeal-tools`, native loop) and Codex CLI (`app-server`) adapter.

## Roadmap

| Phase | Focus | Status |
| :--- | :--- | :--- |
| **Phase 0** | Cargo workspace skeleton, local daemon IPC (authenticated named pipe / Unix socket), `--no-daemon`, SQLite event store | Complete |
| **Phase 1A** | Daily-driver `ratatui` TUI, authoritative Permission Broker, Claude Code adapter (`stream-json`), `zeal run` | Complete |
| **Phase 1B** | Native Rust agent (`zeal-llm` + `zeal-tools`), Codex CLI adapter (`app-server`) | Planning |
| **Phase 2** | Workspace Trust, shadow Git checkpoints & rewind, `tree-sitter` repo map, LSP-on-edit, hooks, Side Chat, MCP/Plugins & `@` mentions | Planned |
| **Phase 3** | Baseline OS `SandboxRunner`, smart Git worktrees & hunk review, delegation, background task queue, handoff, cross-agent review, ACP | Planned |
| **Phase 4** | Pure Rust `gpui` desktop app (3-pane Mission Control, Settings, Profile heatmap) with full TUI parity | Planned |
| **Phase 5** | CDP browser automation (`zeal-browser`), advanced sandbox network policies, packaging & release | Planned |

## Development

### Prerequisites

- **Rust** (stable toolchain via `rustup`, edition 2024)
- **Git**

### Common Commands

```bash
# Build all workspace crates
cargo build --workspace

# Run formatting, lints, and tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## License

Dual-licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or http://www.apache.org/licenses/LICENSE-2.0)
- MIT License ([LICENSE-MIT](LICENSE-MIT) or http://opensource.org/licenses/MIT)

at your option.
