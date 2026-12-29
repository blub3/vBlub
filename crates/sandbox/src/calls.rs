//! What Landlock leaves open, closed by a filter for the calls to Linux:
//! <https://docs.kernel.org/userspace-api/seccomp_filter.html>
//!
//! Landlock watches how files are opened, and little else. Without this list, a
//! process inside could talk to every program of the user that waits at a socket
//! with a name in a folder. The one that starts programs for the desktop is among
//! them, and so there would be no sandbox at all.
//!
//! The filter sees numbers, but not what a pointer leads to. So it cannot tell one
//! path or address from another, only kinds of calls. The list names what is
//! refused, because each driver of a graphics card needs other calls; only for new
//! sockets, it names what is possible.

use crate::Needs;
use libc::{BPF_ABS, BPF_ALU, BPF_AND, BPF_JEQ, BPF_JGE, BPF_JMP, BPF_K, BPF_LD, BPF_RET, BPF_W};
use libc::{c_int, c_long, sock_filter, sock_fprog};
use std::{io, process};

#[cfg(target_arch = "x86_64")]
const PROCESSOR: u32 = 0xc000_003e;
#[cfg(target_arch = "aarch64")]
const PROCESSOR: u32 = 0xc000_00b7;

/// The first call that this list does not know. They are treated as on an older
/// Linux, where they do not exist, and programs are prepared for that.
const UNKNOWN: u32 = 463;

/// Never needed, whatever the machine has
const NEVER: &[c_long] = &[
    // Other programs. Landlock watches files, but this can come from memory.
    libc::SYS_execve,
    libc::SYS_execveat,
    libc::SYS_ptrace,
    libc::SYS_process_vm_readv,
    libc::SYS_process_vm_writev,
    libc::SYS_process_madvise,
    libc::SYS_kcmp,
    libc::SYS_pidfd_open,
    libc::SYS_pidfd_getfd,
    libc::SYS_pidfd_send_signal,
    libc::SYS_tkill,
    // Memory and messages that programs of the user share by a number
    libc::SYS_mq_open,
    libc::SYS_mq_unlink,
    libc::SYS_msgget,
    libc::SYS_msgsnd,
    libc::SYS_msgrcv,
    libc::SYS_msgctl,
    // Passwords that the system keeps for the user
    libc::SYS_add_key,
    libc::SYS_request_key,
    libc::SYS_keyctl,
    // What a path is enough for: rights, owner, attributes, and the news of a folder
    libc::SYS_fchmodat,
    libc::SYS_fchmodat2,
    libc::SYS_fchownat,
    libc::SYS_setxattr,
    libc::SYS_lsetxattr,
    libc::SYS_removexattr,
    libc::SYS_lremovexattr,
    libc::SYS_inotify_add_watch,
    libc::SYS_fanotify_mark,
    // Would do all of this without being asked here
    libc::SYS_io_uring_setup,
    libc::SYS_io_uring_enter,
    libc::SYS_io_uring_register,
    // Large parts of the system that had many faults
    libc::SYS_unshare,
    libc::SYS_setns,
    libc::SYS_bpf,
    libc::SYS_perf_event_open,
    libc::SYS_userfaultfd,
    // Memory and locks with a number, also those of other programs
    libc::SYS_shmget,
    libc::SYS_shmat,
    libc::SYS_shmctl,
    libc::SYS_semget,
    libc::SYS_semop,
    libc::SYS_semtimedop,
    libc::SYS_semctl,
    // One of a pair can also send to others.
    libc::SYS_socketpair,
];
/// Older forms, which newer processors do not have
#[cfg(target_arch = "x86_64")]
const NEVER_OLD: &[c_long] = &[
    libc::SYS_chmod,
    libc::SYS_chown,
    libc::SYS_lchown,
    libc::SYS_utime,
    libc::SYS_utimes,
    libc::SYS_futimesat,
];
#[cfg(not(target_arch = "x86_64"))]
const NEVER_OLD: &[c_long] = &[];

/// Namespaces: a new process would get rights there that the user does not have.
const NAMESPACES: [c_int; 7] = [
    libc::CLONE_NEWNS,
    libc::CLONE_NEWCGROUP,
    libc::CLONE_NEWUTS,
    libc::CLONE_NEWIPC,
    libc::CLONE_NEWUSER,
    libc::CLONE_NEWPID,
    libc::CLONE_NEWNET,
];

// Of files that send signals: how they say which one, and who gets it
const F_SETSIG: c_int = 10;
const F_SETOWN_EX: c_int = 15;
const FIOSETOWN: libc::Ioctl = 0x8901;
const SIOCSPGRP: libc::Ioctl = 0x8902;

/// Calls that begin with the number of a process: when it runs and on which cores, and
/// where its memory is
const FOR_ONE: &[c_long] = &[
    libc::SYS_sched_setaffinity,
    libc::SYS_sched_setscheduler,
    libc::SYS_sched_setparam,
    libc::SYS_sched_setattr,
    libc::SYS_migrate_pages,
    libc::SYS_move_pages,
];
const IOPRIO_WHO_PROCESS: c_int = 1;

/// One half of an argument, after `mask`, has this value.
#[derive(Clone, Copy)]
struct Is {
    /// Where it is in what the filter sees
    place: u32,
    mask: u32,
    value: u32,
}

/// The lower half of an argument. Linux only looks at this one if it expects a
/// number of 32 bits.
fn low(argument: u32, value: c_int) -> Is {
    Is {
        place: 16 + 8 * argument,
        mask: u32::MAX,
        value: value as u32,
    }
}

fn high(argument: u32, value: u32) -> Is {
    Is {
        place: 20 + 8 * argument,
        mask: u32::MAX,
        value,
    }
}

const ALLOW: u32 = libc::SECCOMP_RET_ALLOW;

fn error(number: c_int) -> u32 {
    libc::SECCOMP_RET_ERRNO | number as u32
}

fn statement(code: u32, k: u32) -> sock_filter {
    jump(code, k, 0, 0)
}

/// Skips `yes` or `no` of the next instructions.
fn jump(code: u32, k: u32, yes: u8, no: u8) -> sock_filter {
    sock_filter {
        code: code as u16,
        jt: yes,
        jf: no,
        k,
    }
}

const LOAD: u32 = BPF_LD | BPF_W | BPF_ABS;
const EQUAL: u32 = BPF_JMP | BPF_JEQ | BPF_K;
const AT_LEAST: u32 = BPF_JMP | BPF_JGE | BPF_K;
const MASK: u32 = BPF_ALU | BPF_AND | BPF_K;
const RETURN: u32 = BPF_RET | BPF_K;

struct Filter(Vec<sock_filter>);

impl Filter {
    fn new() -> Self {
        Self(vec![
            // Those of another kind of processor have other numbers.
            statement(LOAD, 4),
            jump(EQUAL, PROCESSOR, 1, 0),
            statement(RETURN, error(libc::EPERM)),
            // From now on, each rule finds the number of the call.
            statement(LOAD, 0),
            jump(AT_LEAST, UNKNOWN, 0, 1),
            statement(RETURN, error(libc::ENOSYS)),
        ])
    }

    /// The answer is `then` if everything in one of `cases` is right, or else
    /// `otherwise`.
    fn rule(&mut self, call: c_long, cases: &[&[Is]], then: u32, otherwise: u32) {
        let mut body = Vec::new();
        for case in cases {
            let mut checks = Vec::new();
            for is in *case {
                checks.push(vec![
                    statement(LOAD, is.place),
                    statement(MASK, is.mask),
                    jump(EQUAL, is.value, 0, 0),
                ]);
            }
            // To the next case, over the rest of this one and its answer
            let length = 3 * checks.len();
            for (n, check) in checks.iter_mut().enumerate() {
                check[2].jf = (length - 3 * (n + 1) + 1) as u8;
            }
            body.extend(checks.into_iter().flatten());
            body.push(statement(RETURN, then));
        }
        body.push(statement(RETURN, otherwise));
        let length = u8::try_from(body.len()).expect("a short rule");
        self.0.push(jump(EQUAL, call as u32, 0, length));
        self.0.extend(body);
    }

    fn refuse(&mut self, call: c_long) {
        self.rule(call, &[], ALLOW, error(libc::EPERM));
    }

    fn allow_only(&mut self, call: c_long, cases: &[&[Is]]) {
        self.rule(call, cases, ALLOW, error(libc::EPERM));
    }

    fn refuse_if(&mut self, call: c_long, cases: &[&[Is]]) {
        self.rule(call, cases, error(libc::EPERM), ALLOW);
    }
}

/// The kinds of new sockets that are possible
fn sockets(needs: &Needs) -> Vec<Vec<Is>> {
    let network = &needs.network;
    let kind = |family, kind, protocol| {
        // Beside the kind, there can be flags.
        let kind = Is {
            mask: 0xf,
            ..low(1, kind)
        };
        vec![low(0, family), kind, low(2, protocol)]
    };
    let mut sockets = Vec::new();
    let has_ports = !network.listen.is_empty() || !network.reach.is_empty();
    if network.outside || network.this_computer || has_ports {
        // Landlock knows the ports of TCP only. So nothing else that has ports,
        // such as TCP over several ways, may be there beside it.
        for protocol in [0, libc::IPPROTO_TCP] {
            sockets.push(kind(libc::AF_INET, libc::SOCK_STREAM, protocol));
        }
    }
    if network.outside {
        for protocol in [0, libc::IPPROTO_TCP] {
            sockets.push(kind(libc::AF_INET6, libc::SOCK_STREAM, protocol));
        }
        for family in [libc::AF_INET, libc::AF_INET6] {
            for protocol in [0, libc::IPPROTO_UDP] {
                sockets.push(kind(family, libc::SOCK_DGRAM, protocol));
            }
        }
        // Which networks this computer is in
        sockets.push(vec![low(0, libc::AF_NETLINK), low(2, libc::NETLINK_ROUTE)]);
    }
    sockets
}

fn filter(needs: &Needs, own: c_int) -> Filter {
    let mut filter = Filter::new();
    for call in NEVER.iter().chain(NEVER_OLD) {
        filter.refuse(*call);
    }
    let sockets = sockets(needs);
    let sockets: Vec<_> = sockets.iter().map(Vec::as_slice).collect();
    filter.allow_only(libc::SYS_socket, &sockets);
    let network = &needs.network;
    if network.listen.is_empty() && !network.this_computer {
        // It would get any free port, and Landlock is not asked.
        filter.refuse(libc::SYS_listen);
    }
    for call in [
        libc::SYS_kill,
        libc::SYS_tgkill,
        libc::SYS_rt_sigqueueinfo,
        libc::SYS_rt_tgsigqueueinfo,
    ] {
        filter.allow_only(call, &[&[low(0, own)]]);
    }
    // The limits of others: one without time ends.
    filter.allow_only(libc::SYS_prlimit64, &[&[low(0, 0)], &[low(0, own)]]);
    // They would slow others down. A thread may do it to itself with 0. Its own number
    // is refused, too, because nobody can tell it from that of another program: Mesa
    // and PipeWire only lose a priority that they do without on many computers.
    for call in FOR_ONE {
        filter.allow_only(*call, &[&[low(0, 0)], &[low(0, own)]]);
    }
    // Here, 0 can also be a whole group, in which other machines are.
    for (call, process) in [
        (libc::SYS_setpriority, libc::PRIO_PROCESS as c_int),
        (libc::SYS_ioprio_set, IOPRIO_WHO_PROCESS),
    ] {
        let kind = low(0, process);
        filter.allow_only(call, &[&[kind, low(1, 0)], &[kind, low(1, own)]]);
    }
    // A file can send any signal to any process of the user, and one that belongs to a
    // terminal does it without being told to whom. A lease makes others wait who
    // want to write a file.
    let signals = Is {
        mask: libc::O_ASYNC as u32,
        ..low(2, libc::O_ASYNC)
    };
    filter.refuse_if(
        libc::SYS_fcntl,
        &[
            &[low(1, libc::F_SETOWN)],
            &[low(1, F_SETOWN_EX)],
            &[low(1, F_SETSIG)],
            &[low(1, libc::F_SETFL), signals],
            &[low(1, libc::F_SETLEASE)],
        ],
    );
    // With a file that is open already, there is no path.
    filter.allow_only(libc::SYS_utimensat, &[&[low(1, 0), high(1, 0)]]);
    let orders = [
        // Typing into the terminal that the program was started from
        libc::TIOCSTI,
        libc::TIOCLINUX,
        // The same as with `fcntl`
        FIOSETOWN,
        SIOCSPGRP,
        libc::FIOASYNC,
    ];
    let orders = orders.map(|order| [low(1, order as c_int)]);
    let orders = orders.each_ref().map(|case| &case[..]);
    filter.refuse_if(libc::SYS_ioctl, &orders);
    let namespaces = NAMESPACES.map(|flag| {
        [Is {
            mask: flag as u32,
            ..low(0, flag)
        }]
    });
    let namespaces = namespaces.each_ref().map(|case| &case[..]);
    filter.refuse_if(libc::SYS_clone, &namespaces);
    // Its flags are behind a pointer. Without it, the system's library uses the
    // one above.
    let missing = error(libc::ENOSYS);
    filter.rule(libc::SYS_clone3, &[], missing, missing);
    filter.0.push(statement(RETURN, ALLOW));
    filter
}

/// Counts for all threads, also for those that run already.
pub fn enter(needs: &Needs) -> io::Result<()> {
    set(filter(needs, process::id() as c_int))
}

fn set(mut filter: Filter) -> io::Result<()> {
    let program = sock_fprog {
        len: filter.0.len() as u16,
        filter: filter.0.as_mut_ptr(),
    };
    // SAFETY: the kernel copies the program, which lives until the call returns.
    let result = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_SET_MODE_FILTER,
            libc::SECCOMP_FILTER_FLAG_TSYNC,
            &raw const program,
        )
    };
    match result {
        0 => Ok(()),
        // The number of a thread that could not follow
        1.. => Err(io::Error::other("a thread has a filter of its own")),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(test)]
mod missing;
#[cfg(test)]
mod real;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Network;

    const OWN: c_int = 1234;
    const REFUSED: u32 = libc::SECCOMP_RET_ERRNO | libc::EPERM as u32;
    const MISSING: u32 = libc::SECCOMP_RET_ERRNO | libc::ENOSYS as u32;

    /// What Linux does with the filter
    fn ask(filter: &Filter, processor: u32, call: c_long, arguments: &[u64]) -> u32 {
        let mut data = [0; 16];
        data[0] = call as u32;
        data[1] = processor;
        for (n, argument) in arguments.iter().enumerate() {
            data[4 + 2 * n] = *argument as u32;
            data[5 + 2 * n] = (*argument >> 32) as u32;
        }
        let (mut place, mut value) = (0, 0);
        loop {
            let one = &filter.0[place];
            place += 1;
            let mut jump = |is_right| place += usize::from(if is_right { one.jt } else { one.jf });
            match u32::from(one.code) {
                LOAD => value = data[one.k as usize / 4],
                MASK => value &= one.k,
                EQUAL => jump(value == one.k),
                AT_LEAST => jump(value >= one.k),
                RETURN => return one.k,
                code => panic!("{code}"),
            }
        }
    }

    fn answer(needs: &Needs, call: c_long, arguments: &[u64]) -> u32 {
        ask(&filter(needs, OWN), PROCESSOR, call, arguments)
    }

    fn with(network: Network) -> Needs {
        Needs {
            network,
            ..Needs::default()
        }
    }

    /// Once more, so that a line that gets lost above is missed here
    #[test]
    fn dangerous_calls_are_refused() {
        use libc::*;
        let programs = [
            SYS_execve,
            SYS_execveat,
            SYS_ptrace,
            SYS_process_vm_readv,
            SYS_process_vm_writev,
            SYS_process_madvise,
            SYS_kcmp,
            SYS_pidfd_open,
            SYS_pidfd_getfd,
            SYS_pidfd_send_signal,
            SYS_tkill,
        ];
        let messages = [
            SYS_mq_open,
            SYS_mq_unlink,
            SYS_msgget,
            SYS_msgsnd,
            SYS_msgrcv,
            SYS_msgctl,
        ];
        let paths = [
            SYS_fchmodat,
            SYS_fchmodat2,
            SYS_fchownat,
            SYS_setxattr,
            SYS_lsetxattr,
            SYS_removexattr,
            SYS_lremovexattr,
            SYS_inotify_add_watch,
            SYS_fanotify_mark,
        ];
        #[cfg(target_arch = "x86_64")]
        let old_paths = [
            SYS_chmod,
            SYS_chown,
            SYS_lchown,
            SYS_utime,
            SYS_utimes,
            SYS_futimesat,
        ];
        #[cfg(not(target_arch = "x86_64"))]
        let old_paths = [];
        let system = [
            SYS_add_key,
            SYS_request_key,
            SYS_keyctl,
            SYS_io_uring_setup,
            SYS_io_uring_enter,
            SYS_io_uring_register,
            SYS_unshare,
            SYS_setns,
            SYS_bpf,
            SYS_perf_event_open,
            SYS_userfaultfd,
        ];
        let memory = [
            SYS_shmget,
            SYS_shmat,
            SYS_shmctl,
            SYS_semget,
            SYS_semop,
            SYS_semtimedop,
            SYS_semctl,
        ];
        let all = [
            &programs[..],
            &messages,
            &paths,
            &old_paths,
            &system,
            &memory,
            &[SYS_socketpair],
        ];
        for call in all.concat() {
            assert_eq!(answer(&Needs::default(), call, &[]), REFUSED, "{call}");
        }
    }

    #[test]
    fn other_calls_are_possible() {
        let nothing = Needs::default();
        for call in [
            libc::SYS_read,
            libc::SYS_openat,
            libc::SYS_mmap,
            libc::SYS_mprotect,
            libc::SYS_futex,
            libc::SYS_recvmsg,
            libc::SYS_renameat,
            libc::SYS_fsync,
            libc::SYS_exit_group,
            i64::from(UNKNOWN) - 1,
        ] {
            assert_eq!(answer(&nothing, call, &[]), ALLOW, "{call}");
        }
        for call in [UNKNOWN, 0x4000_0000, u32::MAX] {
            assert_eq!(answer(&nothing, call.into(), &[]), MISSING, "{call}");
        }
        let filter = filter(&nothing, OWN);
        for call in [libc::SYS_read, libc::SYS_execve] {
            assert_eq!(ask(&filter, 0x4000_0003, call, &[]), REFUSED);
        }
    }

    #[test]
    fn arguments_count() {
        let is = |call, arguments: &[u64], expected| {
            let answer = answer(&Needs::default(), call, arguments);
            assert_eq!(answer, expected, "{call} {arguments:x?}");
        };
        let own = OWN as u64;
        for call in [
            libc::SYS_kill,
            libc::SYS_tgkill,
            libc::SYS_rt_sigqueueinfo,
            libc::SYS_rt_tgsigqueueinfo,
        ] {
            is(call, &[own, 9], ALLOW);
            for other in [own + 1, 1, 0, u64::MAX, own.wrapping_neg()] {
                is(call, &[other, 9], REFUSED);
            }
        }
        is(libc::SYS_prlimit64, &[0, 7], ALLOW);
        is(libc::SYS_prlimit64, &[own, 7], ALLOW);
        is(libc::SYS_prlimit64, &[1, 7], REFUSED);
        for call in [
            libc::SYS_sched_setaffinity,
            libc::SYS_sched_setscheduler,
            libc::SYS_sched_setparam,
            libc::SYS_sched_setattr,
            libc::SYS_migrate_pages,
            libc::SYS_move_pages,
        ] {
            is(call, &[0, 7], ALLOW);
            is(call, &[own, 7], ALLOW);
            for other in [own + 1, 1, u64::MAX] {
                is(call, &[other, 7], REFUSED);
            }
        }
        // Processes, groups and users have other numbers for the drives.
        for (call, first) in [(libc::SYS_setpriority, 0), (libc::SYS_ioprio_set, 1)] {
            for kind in 0..4 {
                for (who, is_own) in [(0, true), (own, true), (own + 1, false), (1, false)] {
                    let is_possible = kind == first && is_own;
                    let expected = if is_possible { ALLOW } else { REFUSED };
                    is(call, &[kind, who, 19], expected);
                }
            }
        }
        // Copies, flags, locks and seals
        for order in [0, 1, 2, 3, 6, 1030, 1033] {
            is(libc::SYS_fcntl, &[3, order, 1], ALLOW);
        }
        let flags = [
            libc::O_NONBLOCK,
            libc::O_ASYNC,
            libc::O_ASYNC | libc::O_NONBLOCK,
        ];
        for (flags, expected) in flags.into_iter().zip([ALLOW, REFUSED, REFUSED]) {
            is(libc::SYS_fcntl, &[3, 4, flags as u64], expected);
        }
        for order in [8, 10, 15, 1024] {
            is(libc::SYS_fcntl, &[3, order, own], REFUSED);
            is(libc::SYS_fcntl, &[3, order | 1 << 32, own], REFUSED);
        }
        is(libc::SYS_utimensat, &[3, 0, 0x1000], ALLOW);
        for path in [0x7fff_0000_1000, 0x1000, 0x1_0000_0000] {
            is(libc::SYS_utimensat, &[3, path, 0], REFUSED);
        }
        is(libc::SYS_ioctl, &[3, 0x5401], ALLOW);
        for order in [0x5412, 0x541c, 0x8901, 0x8902, 0x5452] {
            is(libc::SYS_ioctl, &[0, order], REFUSED);
            // Linux takes the lower half only.
            is(libc::SYS_ioctl, &[0, order | 1 << 32], REFUSED);
        }
        // As the system's library starts a thread
        is(libc::SYS_clone, &[0x3d_0f00], ALLOW);
        // All that Linux has, from the oldest to the newest
        for bit in [17, 25, 26, 27, 28, 29, 30] {
            is(libc::SYS_clone, &[0x11 | 1 << bit], REFUSED);
        }
        is(libc::SYS_clone3, &[0x1000, 88], MISSING);
    }

    #[test]
    fn sockets_follow_the_network() {
        let (tcp, udp) = (libc::IPPROTO_TCP, libc::IPPROTO_UDP);
        let (stream, packets) = (libc::SOCK_STREAM, libc::SOCK_DGRAM);
        let flags = libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
        // Each with the networks that may have it: none, host, outside, between
        let cases = [
            (
                [libc::AF_INET, stream | flags, 0],
                [false, true, true, true],
            ),
            ([libc::AF_INET, stream, tcp], [false, true, true, true]),
            (
                [libc::AF_INET, packets | flags, 0],
                [false, false, true, false],
            ),
            ([libc::AF_INET, packets, udp], [false, false, true, false]),
            ([libc::AF_INET6, stream, tcp], [false, false, true, false]),
            ([libc::AF_INET6, packets, 0], [false, false, true, false]),
            (
                [
                    libc::AF_NETLINK,
                    libc::SOCK_RAW | flags,
                    libc::NETLINK_ROUTE,
                ],
                [false, false, true, false],
            ),
            (
                [libc::AF_NETLINK, libc::SOCK_RAW, libc::NETLINK_SOCK_DIAG],
                [false; 4],
            ),
            ([libc::AF_INET, stream, libc::IPPROTO_MPTCP], [false; 4]),
            ([libc::AF_INET, stream, libc::IPPROTO_SCTP], [false; 4]),
            ([libc::AF_INET, packets, libc::IPPROTO_ICMP], [false; 4]),
            ([libc::AF_INET, libc::SOCK_RAW, tcp], [false; 4]),
            ([libc::AF_UNIX, stream, 0], [false; 4]),
            ([libc::AF_UNIX, packets, 0], [false; 4]),
            ([libc::AF_ALG, libc::SOCK_SEQPACKET, 0], [false; 4]),
            ([libc::AF_VSOCK, stream, 0], [false; 4]),
            ([libc::AF_PACKET, libc::SOCK_RAW, 0], [false; 4]),
        ];
        let networks = [
            Network::default(),
            Network {
                reach: vec![80],
                ..Network::default()
            },
            Network {
                outside: true,
                ..Network::default()
            },
            Network {
                this_computer: true,
                ..Network::default()
            },
        ];
        for (socket, expected) in cases {
            for (network, is_possible) in networks.iter().zip(expected) {
                let answer = answer(
                    &with(network.clone()),
                    libc::SYS_socket,
                    &socket.map(|number| number as u64),
                );
                let expected = if is_possible { ALLOW } else { REFUSED };
                assert_eq!(answer, expected, "{socket:?} {network:?}");
            }
        }
    }

    #[test]
    fn listening_needs_a_reason() {
        let is_possible = |network| answer(&with(network), libc::SYS_listen, &[3, 5]) == ALLOW;
        assert!(!is_possible(Network::default()));
        assert!(!is_possible(Network {
            outside: true,
            reach: vec![80],
            ..Network::default()
        }));
        assert!(is_possible(Network {
            listen: vec![8080],
            ..Network::default()
        }));
        assert!(is_possible(Network {
            this_computer: true,
            ..Network::default()
        }));
    }
}
