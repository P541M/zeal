//! System call filter for Linux: a classic BPF deny list against kernel attack surface and
//! sandbox escapes, and a rule against Unix sockets, which lead round a network limit. The
//! program is built by a pure function, on every system.

/// Architectures for which there is a filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterArch {
    X86_64,
    Aarch64,
}

/// What a filter refuses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FilterRules {
    /// The calls that attack the kernel or leave the sandbox.
    pub deny_list: bool,
    /// Sockets other than those of the internet. A network namespace does not hold back a
    /// Unix socket with a path, and a service behind one (D-Bus, Docker, `tmux`) would open
    /// a connection or start a program outside.
    pub no_unix_sockets: bool,
}

/// One classic BPF instruction, laid out like `struct sock_filter`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BpfInstruction {
    pub code: u16,
    pub jt: u8,
    pub jf: u8,
    pub k: u32,
}

// BPF_LD | BPF_W | BPF_ABS, BPF_JMP | BPF_{JEQ,JGE,JSET} | BPF_K, BPF_RET | BPF_K.
const LOAD: u16 = 0x20;
const JEQ: u16 = 0x15;
const JGE: u16 = 0x35;
const JSET: u16 = 0x45;
const RET: u16 = 0x06;

const RET_ALLOW: u32 = 0x7fff_0000;
const RET_KILL_PROCESS: u32 = 0x8000_0000;
/// `SECCOMP_RET_ERRNO` with `EPERM`.
const RET_EPERM: u32 = 0x0005_0000 | 1;
/// `SECCOMP_RET_ERRNO` with `ENOSYS`.
const RET_ENOSYS: u32 = 0x0005_0000 | 38;
/// `SECCOMP_RET_ERRNO` with `EAFNOSUPPORT`.
const RET_EAFNOSUPPORT: u32 = 0x0005_0000 | 97;

// Offsets in `struct seccomp_data`. Both architectures are little-endian, so the low 32 bits
// of an argument come first.
const NR: u32 = 0;
const ARCH: u32 = 4;
const ARG0: u32 = 16;
const ARG1: u32 = 24;

/// The `CLONE_NEW*` flags: time, mount, cgroup, UTS, IPC, user, PID and network namespace.
const NAMESPACE_FLAGS: u32 = 0x0000_0080
    | 0x0002_0000
    | 0x0200_0000
    | 0x0400_0000
    | 0x0800_0000
    | 0x1000_0000
    | 0x2000_0000
    | 0x4000_0000;

// `asm-generic/ioctls.h`, which both architectures use.
const TIOCSTI: u32 = 0x5412;
const TIOCLINUX: u32 = 0x541C;

const AF_INET: u32 = 2;
const AF_INET6: u32 = 10;
/// Lists the network interfaces of the own namespace.
const AF_NETLINK: u32 = 16;
/// Set in the types `SOCK_DGRAM` (2) and `SOCK_RAW` (3), and not in `SOCK_STREAM` (1) and
/// `SOCK_SEQPACKET` (5).
const DATAGRAM_BIT: u32 = 2;

/// `io_uring_setup`, `io_uring_enter` and `io_uring_register`, on both architectures. A ring
/// makes sockets that no filter sees.
const IO_URING: [u32; 3] = [425, 426, 427];

/// Set in the number of every call of the x32 ABI.
const X32_SYSCALL_BIT: u32 = 0x4000_0000;
/// The numbers of the entry points that only x32 has. Before Linux 5.4, x86_64 code could
/// call them without the bit.
const X32_ONLY_FIRST: u32 = 512;
const X32_ONLY_END: u32 = 548;

struct Table {
    /// `AUDIT_ARCH_*`: the ELF machine with the 64-bit and little-endian bits.
    audit: u32,
    clone: u32,
    clone3: u32,
    ioctl: u32,
    socket: u32,
    socketpair: u32,
    refused: [u32; 27],
}

/// Numbers of the kernel table `arch/x86/entry/syscalls/syscall_64.tbl`.
const X86_64: Table = Table {
    audit: 0xC000_003E,
    clone: 56,
    clone3: 435,
    ioctl: 16,
    socket: 41,
    socketpair: 53,
    refused: [
        101, // ptrace
        310, // process_vm_readv
        311, // process_vm_writev
        165, // mount
        166, // umount2
        155, // pivot_root
        429, // move_mount
        428, // open_tree
        430, // fsopen
        431, // fsconfig
        432, // fsmount
        442, // mount_setattr
        161, // chroot
        308, // setns
        272, // unshare
        250, // keyctl
        248, // add_key
        249, // request_key
        321, // bpf
        298, // perf_event_open
        323, // userfaultfd
        246, // kexec_load
        320, // kexec_file_load
        175, // init_module
        313, // finit_module
        176, // delete_module
        438, // pidfd_getfd, which takes descriptors as `ptrace` would
    ],
};

/// Numbers of the kernel table `include/uapi/asm-generic/unistd.h`.
const AARCH64: Table = Table {
    audit: 0xC000_00B7,
    clone: 220,
    clone3: 435,
    ioctl: 29,
    socket: 198,
    socketpair: 199,
    refused: [
        117, // ptrace
        270, // process_vm_readv
        271, // process_vm_writev
        40,  // mount
        39,  // umount2
        41,  // pivot_root
        429, // move_mount
        428, // open_tree
        430, // fsopen
        431, // fsconfig
        432, // fsmount
        442, // mount_setattr
        51,  // chroot
        268, // setns
        97,  // unshare
        219, // keyctl
        217, // add_key
        218, // request_key
        280, // bpf
        241, // perf_event_open
        282, // userfaultfd
        104, // kexec_load
        294, // kexec_file_load
        105, // init_module
        273, // finit_module
        106, // delete_module
        438, // pidfd_getfd, which takes descriptors as `ptrace` would
    ],
};

fn load(offset: u32) -> BpfInstruction {
    BpfInstruction {
        code: LOAD,
        jt: 0,
        jf: 0,
        k: offset,
    }
}

fn jump(code: u16, k: u32, jt: u8, jf: u8) -> BpfInstruction {
    BpfInstruction { code, jt, jf, k }
}

fn ret(value: u32) -> BpfInstruction {
    BpfInstruction {
        code: RET,
        jt: 0,
        jf: 0,
        k: value,
    }
}

/// The filter for `arch`. Another architecture and x32 calls kill the process. The refused
/// calls return `EPERM`, and `clone3` returns `ENOSYS`, so that the C library uses `clone`,
/// whose flags the filter can read. Refused address families return `EAFNOSUPPORT`, as on a
/// kernel without them.
#[must_use]
pub fn filter_program(arch: FilterArch, rules: FilterRules) -> Vec<BpfInstruction> {
    let table = match arch {
        FilterArch::X86_64 => &X86_64,
        FilterArch::Aarch64 => &AARCH64,
    };
    let mut program = vec![
        load(ARCH),
        jump(JEQ, table.audit, 1, 0),
        ret(RET_KILL_PROCESS),
        load(NR),
    ];
    if arch == FilterArch::X86_64 {
        program.extend([
            jump(JGE, X32_SYSCALL_BIT, 0, 1),
            ret(RET_KILL_PROCESS),
            jump(JGE, X32_ONLY_FIRST, 0, 2),
            jump(JGE, X32_ONLY_END, 1, 0),
            ret(RET_KILL_PROCESS),
        ]);
    }
    for nr in IO_URING {
        program.extend([jump(JEQ, nr, 0, 1), ret(RET_EPERM)]);
    }
    if rules.deny_list {
        program.extend([jump(JEQ, table.clone3, 0, 1), ret(RET_ENOSYS)]);
        for nr in table.refused {
            program.extend([jump(JEQ, nr, 0, 1), ret(RET_EPERM)]);
        }
    }
    // The blocks below replace the number in the accumulator, so each of them ends. The
    // kernel reads these arguments as 32 bits, except the flags of `clone`, whose high bits
    // mean nothing.
    if rules.deny_list {
        program.extend([
            jump(JEQ, table.clone, 0, 4),
            load(ARG0),
            jump(JSET, NAMESPACE_FLAGS, 0, 1),
            ret(RET_EPERM),
            ret(RET_ALLOW),
        ]);
        program.extend([
            jump(JEQ, table.ioctl, 0, 5),
            load(ARG1),
            jump(JEQ, TIOCSTI, 1, 0),
            jump(JEQ, TIOCLINUX, 0, 1),
            ret(RET_EPERM),
            ret(RET_ALLOW),
        ]);
    }
    if rules.no_unix_sockets {
        program.extend([
            jump(JEQ, table.socket, 0, 6),
            load(ARG0),
            jump(JEQ, AF_INET, 3, 0),
            jump(JEQ, AF_INET6, 2, 0),
            jump(JEQ, AF_NETLINK, 1, 0),
            ret(RET_EAFNOSUPPORT),
            ret(RET_ALLOW),
        ]);
        // Many programs talk to their children through a pair, which stays connected to
        // itself. Only a datagram socket can be connected again, to a path.
        program.extend([
            jump(JEQ, table.socketpair, 0, 4),
            load(ARG1),
            jump(JSET, DATAGRAM_BIT, 0, 1),
            ret(RET_EPERM),
            ret(RET_ALLOW),
        ]);
    }
    program.push(ret(RET_ALLOW));
    program
}

/// The architecture of this process, if it is a Linux one with a filter.
#[must_use]
pub fn native_arch() -> Option<FilterArch> {
    if cfg!(all(
        target_os = "linux",
        target_arch = "x86_64",
        target_pointer_width = "64"
    )) {
        Some(FilterArch::X86_64)
    } else if cfg!(all(
        target_os = "linux",
        target_arch = "aarch64",
        target_endian = "little"
    )) {
        Some(FilterArch::Aarch64)
    } else {
        None
    }
}

/// Puts `program` on the calling thread and all that it starts. It cannot be taken off.
///
/// Makes only system calls, so it may run in a child between `fork` and `exec`.
#[cfg(target_os = "linux")]
pub fn apply_to_current_thread(program: &[BpfInstruction]) -> std::io::Result<()> {
    use std::io;

    let Ok(len) = libc::c_ushort::try_from(program.len()) else {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    };
    let filter = libc::sock_fprog {
        len,
        filter: program.as_ptr().cast_mut().cast::<libc::sock_filter>(),
    };
    let (one, zero): (libc::c_ulong, libc::c_ulong) = (1, 0);
    // SAFETY: `PR_SET_NO_NEW_PRIVS` takes only numbers. Without it the kernel refuses a
    // filter from a process without privileges.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, one, zero, zero, zero) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mode = libc::c_ulong::from(libc::SECCOMP_MODE_FILTER);
    // SAFETY: `filter` points to `len` instructions of the layout of `sock_filter`, which
    // the kernel copies and does not write.
    if unsafe { libc::prctl(libc::PR_SET_SECCOMP, mode, std::ptr::from_ref(&filter)) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
