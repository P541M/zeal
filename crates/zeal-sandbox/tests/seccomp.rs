//! The system call filter, run by a small interpreter of the classic BPF opcodes it uses,
//! so that it is tested on every system.

use zeal_sandbox::{BpfInstruction, FilterArch, FilterRules, filter_program};

const LD_W_ABS: u16 = 0x20;
const JEQ: u16 = 0x15;
const JGE: u16 = 0x35;
const JSET: u16 = 0x45;
const RET: u16 = 0x06;

const ALLOW: u32 = 0x7fff_0000;
const KILL_PROCESS: u32 = 0x8000_0000;
const EPERM: u32 = 0x0005_0000 | 1;
const ENOSYS: u32 = 0x0005_0000 | 38;
const EAFNOSUPPORT: u32 = 0x0005_0000 | 97;

const AUDIT_ARCH_X86_64: u32 = 0xC000_003E;
const AUDIT_ARCH_AARCH64: u32 = 0xC000_00B7;
const AUDIT_ARCH_I386: u32 = 0x4000_0003;
const AUDIT_ARCH_ARM: u32 = 0x4000_0028;

const TCGETS: u64 = 0x5401;
const TIOCSTI: u64 = 0x5412;
const TIOCLINUX: u64 = 0x541C;

const ARCHES: [FilterArch; 2] = [FilterArch::X86_64, FilterArch::Aarch64];

const DENY_LIST: FilterRules = FilterRules {
    deny_list: true,
    no_unix_sockets: false,
};
const NO_UNIX_SOCKETS: FilterRules = FilterRules {
    deny_list: false,
    no_unix_sockets: true,
};
const BOTH: FilterRules = FilterRules {
    deny_list: true,
    no_unix_sockets: true,
};

/// `(name, x86_64, aarch64)`, from `SYS_*` of the `libc` crate (`gnu/b64/x86_64/not_x32.rs`
/// and `gnu/b64/aarch64/mod.rs`).
const REFUSED: [(&str, u32, u32); 30] = [
    ("ptrace", 101, 117),
    ("process_vm_readv", 310, 270),
    ("process_vm_writev", 311, 271),
    ("mount", 165, 40),
    ("umount2", 166, 39),
    ("pivot_root", 155, 41),
    ("move_mount", 429, 429),
    ("open_tree", 428, 428),
    ("fsopen", 430, 430),
    ("fsconfig", 431, 431),
    ("fsmount", 432, 432),
    ("mount_setattr", 442, 442),
    ("chroot", 161, 51),
    ("setns", 308, 268),
    ("unshare", 272, 97),
    ("keyctl", 250, 219),
    ("add_key", 248, 217),
    ("request_key", 249, 218),
    ("bpf", 321, 280),
    ("perf_event_open", 298, 241),
    ("userfaultfd", 323, 282),
    ("kexec_load", 246, 104),
    ("kexec_file_load", 320, 294),
    ("init_module", 175, 105),
    ("finit_module", 313, 273),
    ("delete_module", 176, 106),
    ("io_uring_setup", 425, 425),
    ("io_uring_enter", 426, 426),
    ("io_uring_register", 427, 427),
    ("pidfd_getfd", 438, 438),
];

struct Numbers {
    audit: u32,
    read: u32,
    write: u32,
    openat: u32,
    execve: u32,
    socket: u32,
    socketpair: u32,
    connect: u32,
    mmap: u32,
    futex: u32,
    clone: u32,
    clone3: u32,
    ioctl: u32,
}

fn numbers(arch: FilterArch) -> Numbers {
    match arch {
        FilterArch::X86_64 => Numbers {
            audit: AUDIT_ARCH_X86_64,
            read: 0,
            write: 1,
            openat: 257,
            execve: 59,
            socket: 41,
            socketpair: 53,
            connect: 42,
            mmap: 9,
            futex: 202,
            clone: 56,
            clone3: 435,
            ioctl: 16,
        },
        FilterArch::Aarch64 => Numbers {
            audit: AUDIT_ARCH_AARCH64,
            read: 63,
            write: 64,
            openat: 56,
            execve: 221,
            socket: 198,
            socketpair: 199,
            connect: 203,
            mmap: 222,
            futex: 98,
            clone: 220,
            clone3: 435,
            ioctl: 29,
        },
    }
}

/// Runs `program` over a `seccomp_data` value.
fn run(program: &[BpfInstruction], nr: u32, audit: u32, args: [u64; 6]) -> u32 {
    let mut data = Vec::with_capacity(64);
    data.extend(nr.to_le_bytes());
    data.extend(audit.to_le_bytes());
    data.extend(0u64.to_le_bytes());
    for arg in args {
        data.extend(arg.to_le_bytes());
    }

    let (mut at, mut accumulator) = (0usize, 0u32);
    loop {
        let step = program[at];
        at += 1;
        let taken = match step.code {
            LD_W_ABS => {
                let from = step.k as usize;
                accumulator = u32::from_le_bytes(data[from..from + 4].try_into().expect("word"));
                continue;
            }
            RET => return step.k,
            JEQ => accumulator == step.k,
            JGE => accumulator >= step.k,
            JSET => accumulator & step.k != 0,
            other => panic!("unknown opcode {other:#x}"),
        };
        at += usize::from(if taken { step.jt } else { step.jf });
    }
}

fn verdict(arch: FilterArch, nr: u32, args: [u64; 6]) -> u32 {
    verdict_of(DENY_LIST, arch, nr, args)
}

fn verdict_of(rules: FilterRules, arch: FilterArch, nr: u32, args: [u64; 6]) -> u32 {
    run(&filter_program(arch, rules), nr, numbers(arch).audit, args)
}

fn every_filter() -> impl Iterator<Item = (FilterArch, FilterRules)> {
    ARCHES.into_iter().flat_map(|arch| {
        [DENY_LIST, NO_UNIX_SOCKETS, BOTH]
            .into_iter()
            .map(move |rules| (arch, rules))
    })
}

/// A service of the user, such as D-Bus or Docker, would open a connection for the program.
#[test]
fn without_unix_sockets_only_internet_sockets_are_left() {
    const AF_UNIX: u64 = 1;
    const AF_VSOCK: u64 = 40;
    for arch in ARCHES {
        let n = numbers(arch);
        for rules in [NO_UNIX_SOCKETS, BOTH] {
            let socket = |family| verdict_of(rules, arch, n.socket, [family, 1, 0, 0, 0, 0]);
            // AF_INET, AF_INET6 and AF_NETLINK, which lists the interfaces.
            for family in [2, 10, 16] {
                assert_eq!(socket(family), ALLOW, "{arch:?} {family}");
            }
            // The kernel reads the family as 32 bits.
            for family in [0, AF_UNIX, AF_VSOCK, 17, 38, 1 << 32 | AF_UNIX] {
                assert_eq!(socket(family), EAFNOSUPPORT, "{arch:?} {family}");
            }

            // A pair is connected for good, except one of datagram sockets (2), which are
            // also what an AF_UNIX socket of type SOCK_RAW (3) is.
            let pair = |kind| verdict_of(rules, arch, n.socketpair, [AF_UNIX, kind, 0, 0, 0, 0]);
            // SOCK_CLOEXEC | SOCK_NONBLOCK
            for flags in [0, 0o2_000_000 | 0o4000] {
                for kind in [1, 5] {
                    assert_eq!(pair(kind | flags), ALLOW, "{arch:?} {kind}");
                }
                for kind in [2, 3] {
                    assert_eq!(pair(kind | flags), EPERM, "{arch:?} {kind}");
                }
            }
            // A ring opens and connects sockets without the calls above.
            for nr in [425, 426, 427] {
                assert_eq!(verdict_of(rules, arch, nr, [0; 6]), EPERM, "{arch:?} {nr}");
            }
            for nr in [n.read, n.openat, n.execve, n.connect] {
                assert_eq!(verdict_of(rules, arch, nr, [0; 6]), ALLOW, "{arch:?} {nr}");
            }
        }
        // The rest of the deny list is only there if it is asked for.
        assert_eq!(
            verdict_of(NO_UNIX_SOCKETS, arch, n.clone3, [0; 6]),
            ALLOW,
            "{arch:?}"
        );
        assert_eq!(verdict_of(BOTH, arch, n.clone3, [0; 6]), ENOSYS);
        assert_eq!(verdict(arch, n.socket, [AF_UNIX, 1, 0, 0, 0, 0]), ALLOW);
        assert_eq!(verdict(arch, n.socketpair, [AF_UNIX, 2, 0, 0, 0, 0]), ALLOW);
    }
}

#[test]
fn ordinary_calls_are_allowed() {
    // CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD | CLONE_SYSVSEM
    // | CLONE_SETTLS | CLONE_PARENT_SETTID | CLONE_CHILD_CLEARTID, as for a new thread.
    let thread = 0x003d_0f00;
    // `fork` through `clone`: only the signal for the parent.
    let fork = 17 | 0x0100_0000 | 0x0020_0000;
    for arch in ARCHES {
        let n = numbers(arch);
        for nr in [
            n.read, n.write, n.openat, n.execve, n.socket, n.connect, n.mmap, n.futex,
        ] {
            assert_eq!(verdict(arch, nr, [0; 6]), ALLOW, "{arch:?} {nr}");
            // Arguments that are refused for `clone` and `ioctl` mean nothing elsewhere.
            let args = [0x1000_0000, TIOCSTI, 0, 0, 0, 0];
            assert_eq!(verdict(arch, nr, args), ALLOW, "{arch:?} {nr}");
        }
        for flags in [thread, fork] {
            assert_eq!(verdict(arch, n.clone, [flags, 0, 0, 0, 0, 0]), ALLOW);
        }
        assert_eq!(verdict(arch, n.ioctl, [0, TCGETS, 0, 0, 0, 0]), ALLOW);
        // Only the request counts, not the descriptor.
        assert_eq!(verdict(arch, n.ioctl, [TIOCSTI, TCGETS, 0, 0, 0, 0]), ALLOW);
    }
}

#[test]
fn listed_calls_return_eperm() {
    for (name, x86_64, aarch64) in REFUSED {
        assert_eq!(verdict(FilterArch::X86_64, x86_64, [0; 6]), EPERM, "{name}");
        assert_eq!(
            verdict(FilterArch::Aarch64, aarch64, [0; 6]),
            EPERM,
            "{name}"
        );
    }
}

#[test]
fn clone3_returns_enosys() {
    for arch in ARCHES {
        assert_eq!(verdict(arch, numbers(arch).clone3, [0; 6]), ENOSYS);
    }
}

#[test]
fn clone_with_a_namespace_flag_returns_eperm() {
    // CLONE_NEWTIME, NEWNS, NEWCGROUP, NEWUTS, NEWIPC, NEWUSER, NEWPID, NEWNET.
    let flags = [
        0x0000_0080u64,
        0x0002_0000,
        0x0200_0000,
        0x0400_0000,
        0x0800_0000,
        0x1000_0000,
        0x2000_0000,
        0x4000_0000,
    ];
    for arch in ARCHES {
        let clone = numbers(arch).clone;
        for flag in flags {
            for value in [flag, flag | 17, flag | 0xffff_ffff_0000_0000] {
                let args = [value, 0, 0, 0, 0, 0];
                assert_eq!(verdict(arch, clone, args), EPERM, "{arch:?} {value:#x}");
            }
        }
    }
}

#[test]
fn terminal_injection_returns_eperm() {
    for arch in ARCHES {
        let ioctl = numbers(arch).ioctl;
        for request in [TIOCSTI, TIOCLINUX] {
            // The kernel reads the request as 32 bits, so high bits change nothing.
            for value in [request, request | 1 << 32, request | 0xdead_beef_0000_0000] {
                let args = [0, value, 0, 0, 0, 0];
                assert_eq!(verdict(arch, ioctl, args), EPERM, "{arch:?} {value:#x}");
            }
        }
    }
}

#[test]
fn another_architecture_and_x32_calls_are_killed() {
    for (arch, rules) in every_filter() {
        let program = filter_program(arch, rules);
        let own = numbers(arch).audit;
        for audit in [
            AUDIT_ARCH_X86_64,
            AUDIT_ARCH_AARCH64,
            AUDIT_ARCH_I386,
            AUDIT_ARCH_ARM,
            0,
        ] {
            if audit != own {
                assert_eq!(run(&program, 0, audit, [0; 6]), KILL_PROCESS, "{arch:?}");
            }
        }
    }
    // The x32 numbers are those of x86_64 with bit 30 set.
    for rules in [DENY_LIST, NO_UNIX_SOCKETS, BOTH] {
        for nr in [0u32, 1, 41, 101, 520] {
            assert_eq!(
                verdict_of(rules, FilterArch::X86_64, nr | 0x4000_0000, [0; 6]),
                KILL_PROCESS
            );
        }
    }
}

/// Before Linux 5.4, x86_64 code could reach the entry points of x32 by their numbers alone,
/// among them `ptrace` (521) and `process_vm_writev` (540).
#[test]
fn x32_entry_points_without_the_x32_bit_are_killed() {
    for nr in 512..=547 {
        assert_eq!(
            verdict(FilterArch::X86_64, nr, [0; 6]),
            KILL_PROCESS,
            "{nr}"
        );
    }
    for nr in [511, 548] {
        assert_eq!(verdict(FilterArch::X86_64, nr, [0; 6]), ALLOW, "{nr}");
    }
}

#[test]
fn the_program_is_valid() {
    for (arch, rules) in every_filter() {
        let program = filter_program(arch, rules);
        assert!(program.len() <= 4096);
        // Jumps only go forward, so a program whose every way on stays inside it ends in
        // a `RET`.
        for (at, step) in program.iter().enumerate() {
            let next = at + 1;
            match step.code {
                RET => {}
                LD_W_ABS => assert!(next < program.len(), "{arch:?} {at}"),
                JEQ | JGE | JSET => {
                    assert!(next + usize::from(step.jt) < program.len(), "{arch:?} {at}");
                    assert!(next + usize::from(step.jf) < program.len(), "{arch:?} {at}");
                }
                other => panic!("unknown opcode {other:#x} at {at}"),
            }
        }
        assert_eq!(program.last().map(|step| step.code), Some(RET));
    }
}

#[test]
fn the_native_architecture_is_only_known_on_linux() {
    let native = zeal_sandbox::native_arch();
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        assert_eq!(native, Some(FilterArch::X86_64));
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        assert_eq!(native, Some(FilterArch::Aarch64));
    } else {
        assert_eq!(native, None);
    }
}

/// The test runs itself again in a child that has the filter.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_filtered_child_cannot_unshare_or_open_unix_sockets() {
    const CHILD: &str = "SBX_SECCOMP_CHILD";
    if std::env::var_os(CHILD).is_some() {
        // SAFETY: `unshare` takes only flags.
        let result = unsafe { libc::unshare(libc::CLONE_NEWUSER) };
        let error = std::io::Error::last_os_error();
        assert_eq!((result, error.raw_os_error()), (-1, Some(libc::EPERM)));
        // SAFETY: `socket` takes only numbers.
        let result = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
        let error = std::io::Error::last_os_error();
        let refused = (-1, Some(libc::EAFNOSUPPORT));
        assert_eq!((result, error.raw_os_error()), refused);
        std::net::TcpListener::bind("127.0.0.1:0").expect("internet sockets are left");
        return;
    }
    let Some(arch) = zeal_sandbox::native_arch() else {
        eprintln!("skipped: no system call filter for this architecture");
        return;
    };
    let program = filter_program(arch, BOTH);
    let mut command = tokio::process::Command::new(std::env::current_exe().expect("test binary"));
    command
        .args([
            "--exact",
            "a_filtered_child_cannot_unshare_or_open_unix_sockets",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .kill_on_drop(true);
    // SAFETY: the filter is applied with system calls only, and the program was built
    // before the fork.
    unsafe {
        command.pre_exec(move || zeal_sandbox::apply_to_current_thread(&program));
    }
    let output = tokio::time::timeout(std::time::Duration::from_secs(60), command.output())
        .await
        .expect("child in time")
        .expect("child");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("1 passed"), "{stdout}");
}
