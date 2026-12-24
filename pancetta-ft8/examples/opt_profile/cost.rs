//! PAN-582: process CPU time and hardware instruction counters for the
//! local `opt_profile` collector.
//!
//! CPU time is process CPU (`getrusage(RUSAGE_SELF)`, user plus system)
//! so the ft8_lib reference thread that `run_overlapped_passes` spawns is
//! included — "one worker thread" is the rayon width, not the OS thread
//! count. Instructions come from an inherited `perf_event_open` hardware
//! counter on Linux or `proc_pid_rusage` on macOS; both degrade to a
//! named "unavailable" state so the gate still runs on locked-down hosts
//! (`perf_event_paranoid = 4` in the profiling containers, for example).

/// Process CPU time in ms (user + system), or `None` off unix.
#[cfg(unix)]
pub fn cpu_ms() -> Option<f64> {
    // SAFETY: getrusage writes into a zeroed `libc::rusage` of exactly
    // the size libc expects; the pointer is valid for the call's scope.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: plain libc call with a valid out-pointer; no ownership.
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    if rc != 0 {
        return None;
    }
    let secs = |tv: libc::timeval| tv.tv_sec as f64 + tv.tv_usec as f64 / 1_000_000.0;
    Some((secs(usage.ru_utime) + secs(usage.ru_stime)) * 1_000.0)
}

/// Process CPU time in ms, or `None` off unix.
#[cfg(not(unix))]
pub fn cpu_ms() -> Option<f64> {
    None
}

/// The CPU source's name, for the JSON host block.
pub fn cpu_source_name() -> &'static str {
    if cfg!(unix) {
        "getrusage(RUSAGE_SELF)"
    } else {
        "unsupported OS"
    }
}

/// The open instruction counter, when the platform and the host allow
/// one. On Linux it owns the perf-event fd; on macOS it is the
/// `proc_pid_rusage` flavour.
#[cfg(target_os = "linux")]
#[derive(Debug)]
pub struct CounterHandle {
    fd: std::fs::File,
}

#[cfg(target_os = "macos")]
#[derive(Debug)]
pub struct CounterHandle;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[allow(dead_code)]
#[derive(Debug)]
pub struct CounterHandle;

/// A self-tested process-wide instruction counter.
#[derive(Debug)]
pub enum InstructionsState {
    /// The counter is open and its startup self-test counted a plausible
    /// number of instructions for a known loop.
    Available {
        handle: CounterHandle,
        multiplexed: bool,
        self_test_instructions: u64,
    },
    /// The counter could not be opened, or failed its self-test. The
    /// reason names the cause.
    Unavailable { reason: String },
}

impl InstructionsState {
    /// Open the counter (before any worker thread exists, so `inherit`
    /// covers them all) and self-test it on a known busy loop.
    pub fn open_and_self_test() -> InstructionsState {
        let handle = match open_instructions_counter() {
            Ok(handle) => handle,
            Err(reason) => return InstructionsState::Unavailable { reason },
        };
        let before = read_counter(&handle);
        // A loop whose dynamic instruction count is far above the
        // 10,000,000 floor the self-test demands.
        let mut acc: u64 = 0;
        for i in 0..10_000_000u64 {
            acc = acc.wrapping_add(std::hint::black_box(i));
        }
        std::hint::black_box(acc);
        let after = read_counter(&handle);
        let (count, multiplexed) = match (before, after) {
            (Some(b), Some(a)) => (
                a.value.saturating_sub(b.value),
                interval_instructions(b, a).is_none(),
            ),
            _ => {
                return InstructionsState::Unavailable {
                    reason: "counter read failed after a successful open".to_string(),
                }
            }
        };
        if count < 10_000_000 {
            return InstructionsState::Unavailable {
                reason: format!("self-test counted {count}"),
            };
        }
        InstructionsState::Available {
            handle,
            multiplexed,
            self_test_instructions: count,
        }
    }

    /// The cumulative counter read (count plus enabled/running times), or
    /// `None` when unavailable or unreadable. Turn two reads into a count
    /// with [`interval_instructions`], never by subtracting raw values.
    pub fn read(&self) -> Option<CounterRead> {
        match self {
            InstructionsState::Available { handle, .. } => read_counter(handle),
            InstructionsState::Unavailable { .. } => None,
        }
    }

    pub fn available(&self) -> bool {
        matches!(self, InstructionsState::Available { .. })
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            InstructionsState::Available { .. } => None,
            InstructionsState::Unavailable { reason } => Some(reason.as_str()),
        }
    }

    pub fn multiplexed(&self) -> bool {
        match self {
            InstructionsState::Available { multiplexed, .. } => *multiplexed,
            InstructionsState::Unavailable { .. } => false,
        }
    }

    /// Instruction count of the startup self-test, when available.
    pub fn self_test_instructions(&self) -> Option<u64> {
        match self {
            InstructionsState::Available {
                self_test_instructions,
                ..
            } => Some(*self_test_instructions),
            InstructionsState::Unavailable { .. } => None,
        }
    }
}

/// One raw counter read: the cumulative count plus the cumulative
/// `PERF_FORMAT_TOTAL_TIME_ENABLED` / `_RUNNING` times (ns). Sources without
/// timing (macOS `proc_pid_rusage`) report both times as 0, which reads as
/// never multiplexed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CounterRead {
    pub value: u64,
    pub time_enabled: u64,
    pub time_running: u64,
}

/// The instructions counted over one interval, given the interval's deltas
/// of count, enabled time and running time. `None` when the counter was
/// multiplexed (scheduled off the PMU) for any part of the interval
/// (`running < enabled`): the raw count is then incomplete, and scaling it
/// would compare estimates against measurements, so a comparison gate must
/// treat it as unavailable.
pub fn counted_instructions(value: u64, time_enabled: u64, time_running: u64) -> Option<u64> {
    if time_running < time_enabled {
        None
    } else {
        Some(value)
    }
}

/// The instructions counted between two cumulative reads, judged on the
/// interval's own enabled/running deltas so multiplexing that starts
/// partway through a run is caught, and multiplexing that ended before the
/// interval does not poison it. `None` when multiplexed.
pub fn interval_instructions(before: CounterRead, after: CounterRead) -> Option<u64> {
    counted_instructions(
        after.value.saturating_sub(before.value),
        after.time_enabled.saturating_sub(before.time_enabled),
        after.time_running.saturating_sub(before.time_running),
    )
}

#[cfg(target_os = "linux")]
const PERF_TYPE_HARDWARE: u32 = 0;
#[cfg(target_os = "linux")]
const PERF_COUNT_HW_INSTRUCTIONS: u64 = 1;
#[cfg(target_os = "linux")]
const PERF_FLAG_FD_CLOEXEC: libc::c_long = 8;
#[cfg(target_os = "linux")]
const PERF_FORMAT_TOTAL_TIME_ENABLED: u64 = 1;
#[cfg(target_os = "linux")]
const PERF_FORMAT_TOTAL_TIME_RUNNING: u64 = 2;

/// The 64-byte `PERF_ATTR_SIZE_VER0` form of `perf_event_attr`, laid out
/// by hand because `libc` does not ship the struct. Field order and widths
/// match the UAPI header (`include/uapi/linux/perf_event.h`).
#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct PerfEventAttrV0 {
    type_: u32,
    size: u32,
    config: u64,
    sample_period: u64,
    sample_type: u64,
    read_format: u64,
    flags: u64,
    wakeup_events: u32,
    bp_type: u32,
    config1: u64,
}

#[cfg(target_os = "linux")]
impl PerfEventAttrV0 {
    fn instructions_inherited() -> Self {
        Self {
            type_: PERF_TYPE_HARDWARE,
            size: std::mem::size_of::<PerfEventAttrV0>() as u32,
            config: PERF_COUNT_HW_INSTRUCTIONS,
            sample_period: 0,
            sample_type: 0,
            read_format: PERF_FORMAT_TOTAL_TIME_ENABLED | PERF_FORMAT_TOTAL_TIME_RUNNING,
            // disabled(0) | inherit(1<<1) | exclude_kernel(1<<5) | exclude_hv(1<<6)
            flags: (1 << 1) | (1 << 5) | (1 << 6),
            wakeup_events: 0,
            bp_type: 0,
            config1: 0,
        }
    }
}

#[cfg(target_os = "linux")]
fn open_instructions_counter() -> Result<CounterHandle, String> {
    use std::os::unix::io::FromRawFd;
    let attr = PerfEventAttrV0::instructions_inherited();
    // SAFETY: the syscall reads `attr` (a valid 64-byte repr(C) struct)
    // and returns a raw fd; no pointer escapes. pid 0 is the calling
    // thread, cpu -1 any cpu, group -1 no group, and PERF_FLAG_FD_CLOEXEC
    // closes the fd on exec.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_perf_event_open,
            &attr as *const PerfEventAttrV0,
            0 as libc::c_long,
            -1 as libc::c_long,
            -1 as libc::c_long,
            PERF_FLAG_FD_CLOEXEC,
        )
    };
    if rc < 0 {
        // libc::syscall returns -1 and leaves the error in errno; read it
        // before any other call can overwrite it.
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        let paranoid = std::fs::read_to_string("/proc/sys/kernel/perf_event_paranoid")
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "unknown".to_string());
        return Err(perf_open_failure_reason(errno, &paranoid));
    }
    // SAFETY: `rc` is a fresh, valid fd from the syscall above and is
    // owned by the returned handle from here on.
    Ok(CounterHandle {
        // SAFETY: see above — sole owner of the fresh fd.
        fd: unsafe { std::fs::File::from_raw_fd(rc as libc::c_int) },
    })
}

/// The "unavailable" reason for a failed `perf_event_open`. Only a
/// permission refusal (EPERM from a seccomp filter or capability check,
/// EACCES from the `perf_event_paranoid` check) gets the sysctl advice; any
/// other errno (ENOENT/EOPNOTSUPP for a missing hardware counter, ENOSYS,
/// ...) is named as itself.
#[cfg(target_os = "linux")]
fn perf_open_failure_reason(errno: libc::c_int, paranoid: &str) -> String {
    let name = match errno {
        libc::EPERM => "EPERM",
        libc::EACCES => "EACCES",
        _ => {
            let text = std::io::Error::from_raw_os_error(errno);
            return format!("perf_event_open failed with errno {errno} ({text})");
        }
    };
    format!(
        "perf_event_open failed with {name} \
(kernel.perf_event_paranoid = {paranoid}; 2 or lower allows user-space counting)"
    )
}

#[cfg(target_os = "linux")]
fn read_counter(handle: &CounterHandle) -> Option<CounterRead> {
    use std::io::Read;
    let mut buf = [0u8; 24];
    (&handle.fd).read_exact(&mut buf).ok()?;
    let mut words = [0u64; 3];
    for (i, word) in words.iter_mut().enumerate() {
        let start = i * 8;
        *word = u64::from_ne_bytes(buf[start..start + 8].try_into().ok()?);
    }
    // read_format = TOTAL_TIME_ENABLED | TOTAL_TIME_RUNNING without
    // PERF_FORMAT_GROUP/ID: { u64 value; u64 time_enabled; u64 time_running; }
    let [value, time_enabled, time_running] = words;
    Some(CounterRead {
        value,
        time_enabled,
        time_running,
    })
}

#[cfg(target_os = "macos")]
fn open_instructions_counter() -> Result<CounterHandle, String> {
    Ok(CounterHandle)
}

#[cfg(target_os = "macos")]
fn read_counter(_handle: &CounterHandle) -> Option<CounterRead> {
    // SAFETY: rusage_info_v4 is a plain C struct of integers, for which
    // all-zero bytes are a valid value.
    let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    // SAFETY: proc_pid_rusage writes into `info`, a zeroed struct of the
    // exact size the flavor expects; the pointer is valid for the call.
    // libc declares the buffer as `*mut rusage_info_t` (itself a
    // `*mut c_void`), so the struct pointer is cast to that type.
    let rc = unsafe {
        libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V4,
            &mut info as *mut libc::rusage_info_v4 as *mut libc::rusage_info_t,
        )
    };
    if rc != 0 {
        return None;
    }
    Some(CounterRead {
        value: info.ri_instructions,
        time_enabled: 0,
        time_running: 0,
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn open_instructions_counter() -> Result<CounterHandle, String> {
    Err("instructions are only counted on Linux and macOS".to_string())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn read_counter(_handle: &CounterHandle) -> Option<CounterRead> {
    None
}

#[cfg(test)]
#[path = "tests/cost_tests.rs"]
mod cost_tests;
