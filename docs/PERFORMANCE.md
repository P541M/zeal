# Performance

The time budgets come from §9.2 of the [architecture spec](ARCHITECTURE_SPEC.md).

## Measuring

```powershell
cargo bench -p zeal-cli --bench budgets
cargo bench -p zeal-cli --bench budgets -- --enforce   # exit 1 if a budget is missed
cargo bench -p zeal-cli --bench budgets -- --json
```

The bench needs no network, window, GPU or installed agent. It takes about ten seconds once it is compiled. Run it on an idle computer: other work, such as a compilation, raises the numbers several times. CI only compiles it, because timing on shared runners is not reliable.

| Name | What is timed | Samples | Budget (p95) |
| :--- | :--- | ---: | ---: |
| `attach` | Connect to a running daemon, `Hello`, list of 50 sessions | 50 | 100 ms |
| `attach_large_session` | Connect and replay a session of 2 000 events, until `ReplayComplete` | 10 | 250 ms |
| `tui_frame` | A key press and the finished frame of a 500-message conversation, 120×40 | 50 | 16 ms |
| `gui_deltas` | Apply 1 000 `TokenDelta` events to the GUI state that holds 500 messages | 50 | 16 ms |

One more sample is taken first and dropped. Both attach measurements use the real daemon server and client over a named pipe (a socket on Unix) with a database on disk. The TUI draws into an in-memory screen, so the time the terminal program needs to show the frame is not part of `tui_frame`.

## Results

2026-12-27, Windows x86_64, desktop processor with 4 cores and 8 threads (2015 generation), 32 GB of memory. Five runs with nothing else to do, all within the budgets. The table shows the lowest and the highest value of the five runs.

| Name | Median | p95 | Budget |
| :--- | ---: | ---: | ---: |
| `attach` | 0.88–2.3 ms | 1.1–8.5 ms | 100 ms |
| `attach_large_session` | 35–41 ms | 38–43 ms | 250 ms |
| `tui_frame` | 3.2–3.8 ms | 3.6–4.2 ms | 16 ms |
| `gui_deltas` | 0.08–0.11 ms | 0.10–0.17 ms | 16 ms |

While other compilations were running, `tui_frame` reached 23 ms in one run of eight.

### Known cost: the TUI transcript

Every frame builds the whole transcript again, also when only the input line changed. With the conversation of the bench that is a Markdown pass over each of the 250 answers and about 3 000 lines, which are then wrapped to find the scroll position, for 34 visible rows. The cost grows with the length of the conversation. If much longer conversations miss the budget, keep the built lines until the transcript changes and draw only the visible ones.

## Release build

`[profile.release]` uses `lto = "thin"`, `codegen-units = 1` and `strip = "symbols"`. Unwinding stays on, so that a panic in one task does not end the daemon.

`cargo build --release -p zeal-cli -j 3`, both under load:

| Profile | Size of `zeal.exe` | Build time |
| :--- | ---: | ---: |
| Cargo's default | 56 141 312 bytes | 20 min 47 s (486 crates) |
| Current | 47 400 448 bytes | 20 min 41 s (572 crates) |

The times are only a rough guide: the first build found 86 of the 572 crates already compiled and the second built all of them, and the load differed. The files of a release are built by `packaging/windows/build.ps1` with the same profile.

## Wait for the first text

Two `info` log lines split a slow reply. Both hold only numbers and fixed words.

- `turn timing`, from the engine, counts milliseconds from when it received the prompt: `started_ms` (queueing), `checkpointed_ms`, `backend_started_ms`, `first_event_ms`, `first_text_ms` and `complete_ms`.
- `chat timing`, from the desktop window, counts from when it sent the prompt: `first_text_ms`, `painted_ms` and `completed_ms`.

`zeal gui` starts the daemon without a log, which drops `turn timing`. To see both, start `zeal gui --no-daemon` and read `gui.log` in the state folder, or run `zeal daemon` in a terminal first. Compare the first turn after a start, a second turn in the same chat and a turn in a long chat, all on one model.

## GPUI frame time, by hand

`gui_deltas` only covers the state of the GUI; drawing needs a window and a GPU. To check it on Windows:

1. Build with `cargo build --release -p zeal-cli` and start `target\release\zeal.exe gui`.
2. Open a long conversation, about 500 messages. Only the rows near the view are drawn, so the slow frame is the first one after opening it, resizing the window, or opening or closing a row.
3. Record the frames with [PresentMon](https://github.com/GameTechDev/PresentMon), limited to the process `zeal.exe`.
4. While recording, type into the composer, scroll the conversation and let a long answer stream.
5. Look at the CPU busy time per frame. Its 95th percentile should stay below 16 ms. The time between two frames says nothing here, because the window only draws when something changed.
