# Build Options & Cargo Install Guide

`zeal-cli` supports two build configurations via the optional `gui` Cargo feature:

| Configuration | Features | Includes | Command |
| :--- | :--- | :--- | :--- |
| **Full desktop (default)** | `default = ["gui"]` | Desktop GUI (`zeal gui`), TUI (`zeal`), daemon (`zeal daemon`), headless CLI (`zeal run`), ACP server (`zeal acp-serve`), and all subcommands | `cargo build --release -p zeal-cli --locked` |
| **Lightweight CLI & TUI** | `--no-default-features` | TUI (`zeal`), daemon (`zeal daemon`), headless CLI (`zeal run`), JSON output (`--json`), ACP server (`zeal acp-serve`), and all non-GUI subcommands (no `zeal-gui`, no `gpui`) | `cargo build --release -p zeal-cli --no-default-features --locked` |

The `budgets` benchmark target in `crates/zeal-cli` depends on `zeal-gui::state` and requires the `gui` feature (`required-features = ["gui"]`).

## Behavior of `zeal gui` Without the `gui` Feature

The `gui` subcommand remains recognized by `clap` in lightweight builds so users get an actionable error instead of an unrecognized-subcommand failure. Running `zeal gui` exits non-zero, writes nothing to `stdout`, and prints to `stderr`:

- that the binary was built without desktop GUI support (Cargo feature `gui` is disabled),
- how to use the terminal UI (`zeal`) or headless CLI (`zeal run "<prompt>"`), and
- how to build or install with desktop support (`cargo build --release -p zeal-cli`, `cargo install --path crates/zeal-cli --features gui`, or a prebuilt release).

## Local `cargo install` Workflows

Install from a local checkout without compiling GPUI or desktop libraries:

```bash
cargo install --path crates/zeal-cli --no-default-features --locked
```

Install the full desktop build (default features):

```bash
cargo install --path crates/zeal-cli --locked
```

To install into a custom directory (for example, testing or isolated environments), pass `--root <dir>`. When building with `--no-default-features`, Cargo emits a harmless warning that the root `[patch.crates-io]` entry for `xattr v0.2.3` (`compat/xattr`) was unused in the crate graph, because that patch is only needed by `gpui`.

## Measured Comparison (Windows `x86_64-pc-windows-msvc`)

Measured on Windows with the repository release profile (`lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`), clean `target/release` directory per build, single workstation:

| Metric | Full Desktop (default) | Lightweight (`--no-default-features`) | Delta |
| :--- | ---: | ---: | ---: |
| Unique packages (`normal`, host) | 703 | 364 | -339 (-48.2%) |
| Unique packages (all kinds, host) | 731 | 376 | -355 (-48.6%) |
| `zeal-gui` / `gpui` / `xattr@0.2.3` (`--target all`) | Present | Absent (0) | Removed |
| Clean `cargo build --release` time | 451.49 s (7m 31s) | 339.70 s (5m 39s) | -111.79 s (-24.8%) |
| `cargo clippy --all-targets` time | 86.22 s | 39.22 s | -47.00 s (-54.5%) |
| Release binary size (`zeal.exe`) | 66,578,944 B (63.49 MiB) | 37,042,176 B (35.33 MiB) | -29,536,768 B (-28.17 MiB, -44.4%) |

Dependency exclusion verified with:

```powershell
cargo tree -p zeal-cli --no-default-features --target all -e normal --prefix none
```

This returned zero matches for `zeal-gui`, `gpui`, and `xattr` across all target platforms.

*Note:* Linux and macOS release builds were not timed locally in this Windows session; CI enforces dependency exclusion, Clippy, and tests on `windows-latest`, and existing CI jobs cover full builds on Ubuntu and macOS.

## crates.io Publishing Evaluation

The workspace is **not yet ready** to publish `zeal-cli` (or the full workspace) to crates.io. Findings from inspecting all manifests and running `cargo publish --dry-run`:

1. **Internal path dependencies lack `version` requirements:** All 15 internal workspace dependencies in root `Cargo.toml` (`[workspace.dependencies]`) specify `path = "crates/..."` without `version = "..."`. `cargo publish --dry-run -p zeal-cli --no-default-features --allow-dirty` fails with:
   > `all dependencies must have a version requirement specified when publishing. dependency zeal-agents does not specify a version`
2. **Missing crate metadata:** None of the 16 workspace crates define `description` (verified via `cargo publish --dry-run -p zeal-protocol --allow-dirty`, which packaged 10 files / 280.9 KiB / 52.4 KiB compressed and passed verification with `warning: manifest has no description`). Package `readme`, `keywords`, and `categories` are also unset.
3. **Topological publish chain:** Publishing `zeal-cli` requires first publishing its transitive internal crates in dependency order (14 internal crates for `--no-default-features`, or all 15 with `zeal-gui`).
4. **`[patch.crates-io]` (`xattr 0.2.3`) impact:** Root `Cargo.toml` patches `xattr` to `compat/xattr` (`publish = false`, outside `[workspace.members]`) because `zed-async-tar v0.5.0-zed` uses `xattr 0.2`, which references Linux `ENOATTR` removed in `libc 0.2.190`. Cargo ignores `[patch.crates-io]` for downstream `cargo install` / crates.io consumers.
   - `cargo tree -p zeal-cli --target all -e normal -i xattr@0.2.3` traces `xattr@0.2.3` exclusively to `zed-async-tar v0.5.0-zed -> gpui_http_client v0.2.2 -> gpui v0.2.2 -> zeal-gui`.
   - Therefore, a published `zeal-cli --no-default-features` build is **unaffected** by `xattr 0.2`, whereas publishing `zeal-gui` (or default `zeal-cli`) hits the `libc 0.2.190` Linux break until upstream `gpui` / `zed-async-tar` updates or constraints are resolved.
5. **Default feature choice for crates.io users:** With `default = ["gui"]`, `cargo install zeal-cli` would still pull in `gpui` unless users pass `--no-default-features` (or a future release changes packaging/naming).
6. **Name availability:** Crate name availability on crates.io was not queried during this evaluation and must be checked before any publish attempt.
