use std::{
    collections::BTreeMap,
    error::Error,
    fs::{self, File},
    io::{self, ErrorKind},
    os::fd::{AsRawFd, RawFd},
};

use overtick_types::constants::BOT_MEMORY_MB;
use rustix::process::{
    Resource, Rlimit, Signal, getpid, set_parent_process_death_signal, setrlimit,
};
use seccompiler::{
    BackendError, BpfProgram, SeccompAction, SeccompCmpArgLen,
    SeccompCmpOp::{self, Eq, Le, MaskedEq, Ne},
    SeccompCondition, SeccompFilter, SeccompRule, apply_filter_all_threads,
};

use crate::config::V8Error;

/// Memory, threads that started already, and time. Nothing here takes a path, or makes a new
/// descriptor, process or thread.
const ALLOWED: &[i64] = &[
    libc::SYS_brk,
    libc::SYS_clock_getres,
    libc::SYS_clock_gettime,
    libc::SYS_clock_nanosleep,
    libc::SYS_close,
    libc::SYS_exit,
    libc::SYS_exit_group,
    libc::SYS_futex,
    libc::SYS_getpid,
    libc::SYS_getrandom,
    libc::SYS_gettid,
    libc::SYS_gettimeofday,
    libc::SYS_membarrier,
    libc::SYS_mprotect,
    libc::SYS_mremap,
    libc::SYS_munmap,
    libc::SYS_nanosleep,
    libc::SYS_pkey_alloc,
    libc::SYS_pkey_free,
    libc::SYS_pkey_mprotect,
    libc::SYS_restart_syscall,
    libc::SYS_rt_sigaction,
    libc::SYS_rt_sigprocmask,
    libc::SYS_rseq,
    libc::SYS_rt_sigreturn,
    libc::SYS_sched_getaffinity,
    // The mutexes of V8 abort without these two, but only once two threads want the same one.
    libc::SYS_sched_getparam,
    libc::SYS_sched_getscheduler,
    libc::SYS_sched_yield,
    libc::SYS_set_robust_list,
    libc::SYS_sigaltstack,
];

/// Leaves every thread of this process, for good, only what a running isolate needs.
pub(crate) fn lock(max_heap_bytes: usize, connection: &File) -> Result<(), V8Error> {
    limit_resources(max_heap_bytes)
        .map_err(|e| V8Error::Init(format!("cannot limit the process of the bot: {e}")))?;
    filter_system_calls(connection.as_raw_fd())
        .map_err(|e| V8Error::Init(format!("cannot lock the process of the bot: {e}")))
}

fn limit_resources(max_heap_bytes: usize) -> io::Result<()> {
    // A server that is killed cannot stop a bot that ignores the end of its connection.
    set_parent_process_death_signal(Some(Signal::KILL))?;
    // Page tables count toward no limit below. The host kills this process first if they fill it.
    fs::write("/proc/self/oom_score_adj", "1000")?;
    // Zero still lets a program such as systemd-coredump take the dump; one stops that too.
    let set =
        |resource, max| setrlimit(resource, Rlimit { current: Some(max), maximum: Some(max) });
    set(Resource::Core, 1)?;
    // V8 stops a bot at the limit of its memory. This one is for a bot that V8 cannot stop, over
    // what is there already: an allocator may have reserved a gigabyte.
    let spare = u64::from(BOT_MEMORY_MB) << 20;
    set(Resource::Data, private_bytes()? + max_heap_bytes as u64 * 2 + spare)?;
    Ok(())
}

/// What the kernel counts against [`Resource::Data`].
fn private_bytes() -> io::Result<u64> {
    let status = fs::read_to_string("/proc/self/status")?;
    let kib = status.lines().find_map(|line| line.strip_prefix("VmData:")?.strip_suffix("kB"));
    let kib = kib.and_then(|kib| kib.trim().parse::<u64>().ok());
    kib.map(|kib| kib << 10).ok_or_else(|| ErrorKind::InvalidData.into())
}

fn filter_system_calls(connection: RawFd) -> Result<(), Box<dyn Error>> {
    // `abort` signals its own process.
    let own = getpid().as_raw_nonzero().get();
    // The server may have been started with open files that it passes on unknowingly.
    let streams = vec![only_if([(0, Le, libc::STDERR_FILENO)])?, only_if([(0, Eq, connection)])?];
    // `Resource::Data` counts neither shared memory nor stacks.
    let uncounted = MaskedEq((libc::MAP_SHARED | libc::MAP_GROWSDOWN) as u64);
    let private = only_if([(4, Eq, -1), (3, uncounted, 0)])?;
    // As root, these take memory away from the whole host.
    let harmless = only_if([(2, Ne, libc::MADV_HWPOISON), (2, Ne, libc::MADV_SOFT_OFFLINE)])?;
    // Built with recent Linux headers, V8 names memory again as it frees it, and aborts if refused.
    let name_memory = only_if([(0, Eq, libc::PR_SET_VMA), (1, Eq, libc::PR_SET_VMA_ANON_NAME)])?;
    let mut rules: BTreeMap<_, _> = ALLOWED.iter().map(|&call| (call, Vec::new())).collect();
    rules.extend([
        (libc::SYS_tgkill, vec![only_if([(0, Eq, own)])?]),
        (libc::SYS_read, streams.clone()),
        (libc::SYS_write, streams),
        (libc::SYS_mmap, vec![private]),
        (libc::SYS_madvise, vec![harmless]),
        (libc::SYS_prctl, vec![name_memory]),
    ]);
    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Errno(libc::EPERM.unsigned_abs()),
        SeccompAction::Allow,
        std::env::consts::ARCH.try_into()?,
    )?;
    apply_filter_all_threads(&BpfProgram::try_from(filter)?)?;
    Ok(())
}

/// Where all of the `(argument, comparison, value)` hold.
fn only_if<const N: usize>(all: [(u8, SeccompCmpOp, i32); N]) -> Result<SeccompRule, BackendError> {
    let condition = |(argument, is, value): (u8, SeccompCmpOp, i32)| {
        let value = u64::from(value.cast_unsigned());
        SeccompCondition::new(argument, SeccompCmpArgLen::Dword, is, value)
    };
    SeccompRule::new(all.into_iter().map(condition).collect::<Result<_, _>>()?)
}
