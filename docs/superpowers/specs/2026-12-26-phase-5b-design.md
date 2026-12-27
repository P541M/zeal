# Phase 5B Design — Network Allowlist, System Call Filter and AppContainer

**Date:** 2026-12-26
**Status:** Approved
**Architecture Spec:** `docs/ARCHITECTURE_SPEC.md` (§8.3, §12 Phase 5)
**Depends On:** Phase 4C (`zeal-sandbox` with Job Objects, Seatbelt and `bwrap`).

---

## 1. Intent & Exit Criteria

1. `[sandbox] network_allowlist` limits which hosts sandboxed processes can reach. It is **enforced by the operating system or refused**, on each system.
2. Linux sandboxes get a system call filter against kernel attack surface and sandbox escapes.
3. Windows gets an AppContainer as an explicit choice. It enforces network and write limits without administrator rights, with known incompatibilities.
4. `zeal health` and the settings show what is enforced, never what is only configured.
5. With no new setting, commands behave exactly as before, except for the Linux system call filter.

**Out of scope:** TLS inspection, limits for the daemon's own requests (model providers, HTTP MCP servers), `read_only` on Windows, limits by path or method.

---

## 2. Approaches Considered

### A. Allowlist
1. **Cut the network with the OS and leave one way out: Zeal's proxy — Selected.** The proxy decides by host name and checked address. A program that ignores the proxy variables has no connection at all.
2. Proxy variables alone — **Rejected as enforcement.** Any program can ignore them. They are set for convenience and never reported as a limit.
3. Firewall rules or WFP — Rejected: need administrator rights.

### B. Windows
1. Refuse as today — kept as the **default**.
2. **AppContainer as opt-in (`app_container = true`) — Selected in addition.** Spot check on Windows 10 (19045) without administrator rights: internet and host loopback blocked, loopback inside the container works, a named pipe with an entry for the container works, files readable and writable only where granted. But the `NUL` device cannot be opened, so `git` stops with `could not open '/dev/null'` and Git Bash does not start. That breaks usual agent work, hence no default.
3. Restricted token, low integrity — Rejected: does not limit the network.

### C. System call filter
1. **Own BPF generator (deny list, `EPERM`) — Selected.** Pure function, tested with a small interpreter on every OS.
2. `libseccomp` — Rejected: C dependency. 3. Allow list — Rejected: breaks toolchains with every kernel or libc release.

---

## 3. What is enforced

| | Linux with `bwrap` | macOS | Windows, default | Windows, `app_container` |
| :--- | :--- | :--- | :--- | :--- |
| `allow_network = false` | Yes (network namespace, no Unix sockets) | Direct connections (Seatbelt) | **Refused** | Yes (no network capability) |
| `network_allowlist` | Yes: only a Unix socket leads to the proxy | Direct connections: only `localhost:<proxy port>` and the bridge port | **Refused** | Yes: only a named pipe leads to the proxy |
| Write limit | Yes, as today | Yes, as today | No, as today | Yes, by file permissions |
| `read_only` | Yes | Yes | **Refused** | **Refused**, as today |
| System call filter | Yes (x86_64, aarch64) | – | – | – |

- **Refused** means that the process does not start and the message names the setting. Linux without `bwrap` behaves like "Windows, default".
- **Linux:** a network namespace does not hold back Unix sockets with a path, and a service behind one (D-Bus, Docker, `tmux`) would connect or start programs outside. So a limited network also needs the rule against Unix sockets of §4.4. Without the launcher or on another architecture it is refused.
- **macOS:** the profile allows system services by default. `open`, Apple events, `launchctl` and LaunchServices are blocked while the network is limited; other services may still connect for a program. Documented as such.
- `mode = "off"` together with a non-empty `network_allowlist` or `app_container = true` is a config error, since nothing would enforce it.
- `allow_network = false` wins over the list. An empty list means no host limit (behaviour of today). A Windows container has no way out of its own, so with an empty list it still uses the proxy, which then allows every public host, but no private address.
- **Not covered, and documented:** the proxy sees host names, not content. A CDN that serves several hosts can carry traffic for a host that is not listed (domain fronting). An allowed host can forward data. Name lookups are done by the proxy only for allowed names, so DNS is no side channel.

---

## 4. Component Design

### 4.1 Rules (`zeal-sandbox::net_policy`, pure)
**Host pattern:** `host[:port]`, `*.host[:port]`, `ip[:port]`, `[ipv6][:port]`. Without a port: 80 and 443, for loopback every port. In a block list an entry without a port blocks every port. `*.example.com` does not match `example.com`. Names are compared in lower case without final dot; non-ASCII names must be written in punycode. `*` alone, schemes, paths and spaces are errors.

**Order:** `internal_deny` → `internal_allow` → `block` → `allow` → default (`Public` for the browser, `Deny` for the sandbox).

**Address check after the lookup, for every answer:**
| Address | Allowed when |
| :--- | :--- |
| Unspecified, multicast, broadcast, link-local, `169.254.169.254`, `fd00:ec2::254`, local-use NAT64 (`64:ff9b:1::/48`) | Never |
| Loopback | The pattern is `localhost` or a loopback address, or the local gate of the browser is open and the *requested name* is local |
| Private, CGNAT, ULA, site-local (`fec0::/10`) | The pattern names the exact host (no wildcard) |
| Other | The host is allowed |

IPv4 addresses inside IPv6 (`::ffff:`, `64:ff9b::/96`, `2002::/16`) are unpacked first. An answer that is an address of the block list is refused too, whatever name or spelling was requested. If any answer is refused, the request is refused; the connection goes to a checked address, never to a second lookup.

### 4.2 Proxy (`zeal-sandbox::proxy`)
HTTP/1.1 forward proxy on tokio, without new dependencies: `CONNECT host:port` and absolute-form requests (`GET http://…`). Head at most 16 KiB and 10 s; hop-by-hop headers removed, `Host` replaced by the checked authority, `Connection: close`, one request per connection. Nothing after the end of a body is forwarded, and a chunked body with irregular framing ends the connection. Both `Content-Length` and `Transfer-Encoding` in one request → 400. Refused → `403` with the text `Zeal network policy: <host:port> is not allowed`. At most 256 connections. It listens on `127.0.0.1:0`, on a Unix socket (`0600`), or on a named pipe with entries for the user and for the capability `zeal.net`, which every container of Zeal gets. Refusals are kept (last 50, host and port only) and logged at `info`.

One proxy per daemon serves all sandboxes, since the list is global. It starts at the first sandboxed process with a non-empty list or in a Windows container; a changed list applies at once to new connections. If it cannot start, network access counts as `false` (blocked or refused), never as open. The browsers of 5A have their own proxies.

### 4.3 Launcher `zeal sandbox-exec`
Hidden subcommand, handled in `main` before config and logging. The CLI registers its executable once (`zeal_sandbox::register_launcher(path)`). **Without a registered launcher the capabilities that need it are false**, so tests and other hosts of the library fail closed.

- **Linux:** `bwrap … --unshare-net --bind <socket> <socket> -- zeal sandbox-exec --spec <json> -- <program> <args…>`. The launcher listens inside the namespace on `127.0.0.1:<proxy port>` and on each pass-through port, relays both to the socket, sets the proxy variables, applies the filter in the child, starts the program with inherited stdio and exits with its code. A pass-through connection is sent as `CONNECT 127.0.0.1:<port>`.
- **macOS:** no launcher. The Seatbelt profile keeps `(deny network*)` and adds rules against helpers (`lsopen`, `appleevent-send`, `job-creation`, the LaunchServices names) and `(allow network-outbound (remote ip "localhost:<port>"))` for the proxy and pass-through ports only. The program starts through `/usr/bin/env` with the proxy variables. Development servers on other loopback ports are not reachable; documented.
- **Windows:** the outer launcher creates the container process, which is the launcher again (`--inner`). That one relays from loopback inside the container to the pipe and starts the program. Children inherit the container and the Job Object.

**Pass-through** is only the bridge port of Zeal: an agent has access to the bridge anyway, protected by its token. The proxy allows it through `internal_allow`. Variables: `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` and lower-case forms; `NO_PROXY=localhost,127.0.0.1,::1`.

### 4.4 System call filter
Classic BPF. A wrong architecture and x32 calls are killed. `EPERM` for: `ptrace`, `process_vm_readv`, `process_vm_writev`, `mount`, `umount2`, `pivot_root`, `move_mount`, `open_tree`, `fsopen`, `fsconfig`, `fsmount`, `mount_setattr`, `chroot`, `setns`, `unshare`, `clone` with `CLONE_NEW*` flags, `keyctl`, `add_key`, `request_key`, `bpf`, `perf_event_open`, `userfaultfd`, `kexec_load`, `kexec_file_load`, `init_module`, `finit_module`, `delete_module`, `io_uring_setup`, `io_uring_enter`, `io_uring_register`, `ioctl` with `TIOCSTI` or `TIOCLINUX`. `clone3` returns `ENOSYS`, so that libc uses `clone`, whose flags can be checked.

**Unix sockets:** while the network is limited, `socket` allows only `AF_INET`, `AF_INET6` and `AF_NETLINK` and returns `EAFNOSUPPORT` otherwise. `socketpair` returns `EPERM` for datagram sockets, which could be connected again to a path. `io_uring` is refused, since it makes sockets without these calls. This rule belongs to the network limit and stays with `syscall_filter = false`. The launcher itself has no filter, so it can reach the proxy.

`[sandbox] syscall_filter`: absent = on where possible; `true` = refused where impossible; `false` = off (for debuggers, or browsers with their own sandbox as part of tests). It applies in `read_only` and `workspace_write`.

### 4.5 AppContainer
- **Settings:** `app_container = false`, `app_container_read_roots = []` (toolchains and agent programs that the container may read).
- **Identity:** one profile per run, `zeal.<16 hex>`, deleted when the run ends; leftovers from crashes are deleted at daemon start by prefix. **No capabilities** for network are given, only the custom ones named here.
- **File access:** one custom capability SID per path and right, `zeal.fs.<rw|ro>.<first 32 hex of SHA-256 of the path>`. The path gets one inherited entry for it (`rw`: modify, `ro`: read and execute), and the container gets the capability. Entries stay, so large folders are changed only once. `rw`: workspace, temp directory, `extra_writable_roots`, `always_writable_roots`. `ro`: `app_container_read_roots` and `zeal.exe` itself.
- Refused: a root that is a drive, the user folder or a parent of it, `%WINDIR%`, the state directory; a root that contains a denied path. Links are resolved first.
- Every change is recorded first in `<state_dir>/sandbox/acl_grants.json`. `zeal sandbox revoke` removes exactly these entries. A path that names another file or folder by then is not touched, reported once and dropped from the record. Entries of paths that are gone are dropped at the next change.
- If the program or a tool is outside the granted roots, the error names `app_container_read_roots`.
- `SandboxCapabilities.fs_write_isolation` **stays `false` on Windows**, because it also decides about `read_only` agents and reviewers.
- Terminals (ConPTY) use the same launcher. See open risks.

### 4.6 Wiring in `zeal-core`
All policies are built in `sandbox.rs`; they get the network plan there, so turn, terminal, queue, review, gate, sub-agent and `stdio` MCP server behave alike. Hooks and language servers run outside the sandbox today and stay so; README, settings and `zeal health` say that the list does not cover them. External agents need their provider's hosts in the list; the 403 text names the missing host. The browser of 5A uses the list as its default rule: with a non-empty list only listed hosts and local pages.

Project configuration cannot set any of these keys.

---

## 5. Testing (CI: `windows-latest`)
- Rules, BPF programs, `bwrap` arguments, Seatbelt profile and launcher specification are pure functions, tested on every OS. The BPF interpreter lives in the tests.
- Proxy: in-memory `Dialer` that answers lookups and connections; no internet.
- Relay: `duplex` streams, and loopback on every OS.
- AppContainer: real container on the CI runner, with the test binary as the program. If the system cannot create one, the same test asserts that the capability is `false` and that strict settings are refused. It never passes without an assertion.
- Tests that need `bwrap` or `sandbox-exec` compile on Unix only and are listed in the pull request as "not run in CI".

## 6. Open Risks
| Risk | Fallback |
| :--- | :--- |
| `NUL` in AppContainer on Windows 11 and Server not checked | Stays opt-in; `zeal health` runs a check and shows `NUL device: no` with the consequence for `git` |
| ConPTY child in a container may not attach to the console | Terminal refuses to start with `app_container = true` and says why; agents are not affected |
| Agents that ignore proxy variables have no network | Fails closed; documented per agent in the README |
| Unix paths of this phase are not run in CI | Pure tests; manual check list in plan 5B Task 6 |
| Changing file permissions of a very large workspace takes long | Only once per path; progress in the log |
