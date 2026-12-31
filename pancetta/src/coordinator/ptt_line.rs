//! PAN-357: key the rig by asserting RTS on a separate serial port, and
//! PAN-476: map `rig.ptt` to its keying path ([`ptt_route`]).
//!
//! [`ptt_route`] is the one mapping from `rig.ptt` to a keying path: CAT
//! (`T 1`/`T 0` to rigctld), pancetta's own RTS line on a separate port
//! (below), or managed rigctld spawned with `-P CM108|DTR|RTS -p <device>`
//! ([`RigctldPtt`]), which then keys the line itself on `T 1`/`T 0`.
//!
//! With `rig.ptt.method = "serial_rts"` the Hamlib component wraps its rig in
//! [`LineKeyedRig`]. Every `set_ptt` the Hamlib loop makes (TX frames,
//! bundles, tune, manual PTT, the watchdog, teardown and the halts) drives the
//! RTS line of `rig.ptt.device` and never sends CAT `T 1`/`T 0`. Every other
//! [`RigControl`] method goes to the inner rig unchanged, so rigctld still sets
//! frequency, split and mode and reads the meters.
//!
//! The coordinator owns one [`PttLine`], opened once and held for the session:
//! reopening per frame would pulse RTS on Linux, which raises DTR and RTS when
//! a port opens. Each Hamlib start reconciles it with [`PttLine::configure`],
//! and shutdown lowers and latches it with [`PttLine::release_for_shutdown`]
//! independently of the Hamlib loop.

use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use pancetta_config::rig::{PttMethod, RigConfig};
use pancetta_hamlib::{
    DataModeReadiness, Mode, PttState, ReceiveGain, ReceiveGainCapabilities, RigControl, RigStatus,
    TxMeter, TxMeterLevels, Vfo,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// A modem-control line that can key the rig.
pub(crate) trait RtsLine: Send {
    /// Assert (`true`) or drop (`false`) RTS.
    fn write_rts(&mut self, asserted: bool) -> std::io::Result<()>;
}

impl RtsLine for Box<dyn serialport::SerialPort> {
    fn write_rts(&mut self, asserted: bool) -> std::io::Result<()> {
        self.write_request_to_send(asserted)
            .map_err(std::io::Error::from)
    }
}

/// Open `device` for RTS keying and drop RTS at once. Linux raises DTR and
/// RTS when a port opens, so the low write must come before anything else.
/// On unix the port also gets HUPCL, so the kernel drops RTS when the fd
/// closes however the process ends; a port that cannot take it is refused.
fn open_port_raw(device: &str) -> serialport::Result<Box<dyn serialport::SerialPort>> {
    let builder = serialport::new(device, 9600)
        .flow_control(serialport::FlowControl::None)
        .dtr_on_open(false)
        .timeout(Duration::from_secs(2));
    #[cfg(unix)]
    {
        use serialport::SerialPort as _;
        use std::os::unix::io::AsRawFd;
        let mut port = serialport::TTYPort::open(&builder)?;
        port.write_request_to_send(false)?;
        set_hang_up_on_close(port.as_raw_fd()).map_err(|e| {
            serialport::Error::new(
                serialport::ErrorKind::Io(e.kind()),
                format!("cannot set HUPCL (drop RTS on close): {e}"),
            )
        })?;
        Ok(Box::new(port))
    }
    #[cfg(not(unix))]
    {
        let mut port = builder.open()?;
        port.write_request_to_send(false)?;
        Ok(port)
    }
}

/// Set HUPCL on a tty, so the kernel drops the modem lines (RTS and DTR)
/// on the last close of the port. That unkeys the rig when the process dies
/// without running any Rust code (SIGKILL, abort, OOM kill); `cfmakeraw`
/// leaves HUPCL as the tty had it, and some drivers or udev rules clear it.
#[cfg(unix)]
pub(crate) fn set_hang_up_on_close(fd: std::os::unix::io::RawFd) -> std::io::Result<()> {
    let mut termios = tty_attributes(fd)?;
    termios.c_cflag |= libc::HUPCL;
    // SAFETY: `fd` is an open tty the caller owns for the duration of the
    // call, and `termios` is a fully initialized value from `tcgetattr`.
    let rc = unsafe { libc::tcsetattr(fd, libc::TCSANOW, &termios) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// `tcgetattr` on an open tty.
#[cfg(unix)]
pub(crate) fn tty_attributes(fd: std::os::unix::io::RawFd) -> std::io::Result<libc::termios> {
    // SAFETY: `termios` is plain C data for which all-zero bytes are valid.
    let mut termios: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is an open descriptor the caller owns, and `termios` is a
    // valid, writable `termios` that `tcgetattr` fills in.
    let rc = unsafe { libc::tcgetattr(fd, &mut termios) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(termios)
}

/// Open a serial PTT port with RTS low. The baud rate does not matter for
/// modem lines. Errors read `cannot open serial PTT port <device>: <cause>`.
pub fn open_serial_rts_port(device: &str) -> Result<Box<dyn serialport::SerialPort>> {
    open_port_raw(device).with_context(|| format!("cannot open serial PTT port {device}"))
}

/// The PTT port pancetta itself must key, or `None` when something else keys
/// the rig (CAT or managed rigctld). Only a live rig (`rig_enabled`:
/// interface on, not `PANCETTA_MOCK_RIG`) with `serial_rts` on a non-blank
/// device that is not the CAT port has a line ([`PttRoute::Line`]).
pub(crate) fn line_target(rig: &RigConfig, rig_enabled: bool) -> Option<String> {
    match ptt_route(rig, rig_enabled) {
        PttRoute::Line(device) => Some(device),
        _ => None,
    }
}

/// PAN-476: the `-P <TYPE> -p <device>` pair managed rigctld is spawned with
/// so that it keys a hardware line on `T 1`/`T 0`. Only [`ptt_route`] builds
/// one, so the type is always one of `CM108`, `DTR`, `RTS` (Hamlib matches
/// them case-sensitively) and `-p` never appears without `-P` (Hamlib would
/// default to RTS).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RigctldPtt {
    ptt_type: &'static str,
    device: String,
}

impl RigctldPtt {
    /// The `-P` value: `CM108`, `DTR` or `RTS`.
    pub fn ptt_type(&self) -> &'static str {
        self.ptt_type
    }

    /// The `-p` value: the PTT device (the CAT port string when shared).
    pub fn device(&self) -> &str {
        &self.device
    }
}

impl std::fmt::Display for RigctldPtt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "-P {} -p {}", self.ptt_type, self.device)
    }
}

/// PAN-476: which path keys the rig for a `rig.ptt` setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PttRoute {
    /// `T 1`/`T 0` to rigctld, which keys with its own PTT settings (or the
    /// mock rig while rig control is off).
    Cat,
    /// Pancetta asserts RTS on this separate serial port (PAN-357).
    Line(String),
    /// Managed rigctld keys the line; spawn it with these arguments.
    Rigctld(RigctldPtt),
    /// PAN-618: the interface keys on the transmit audio itself (VOX).
    /// Nothing is keyed: a key-down is a logical TX reservation acknowledged
    /// by [`AudioKeyedRig`], never a `T 1` to rigctld or a line write, and the
    /// audio flush is the stand-down. CAT, when enabled, still sets the dial.
    AudioOnly,
    /// These settings cannot key the rig; the sentence says why.
    Refused(String),
}

/// PAN-476: the one mapping from `rig.ptt` to a keying path. PAN-618:
/// `vox` is [`PttRoute::AudioOnly`] whether or not CAT is enabled, checked
/// before anything else. While `rig_enabled` is false every other method
/// routes to [`PttRoute::Cat`] (the mock rig keys nothing). Otherwise a setting [`PttConfig::refusal`] rejects is
/// [`PttRoute::Refused`] even when the caller skipped validation; `none` and
/// `cat` are `Cat`; `serial_rts` on a separate port is `Line`; and
/// `serial_rts` on (or linked to) the CAT port, `serial_dtr` and `cm108` are
/// `Rigctld`. A shared port passes the CAT port string to `-p`, because Hamlib
/// reuses the CAT descriptor only when the two paths are equal by `strcmp`.
///
/// [`PttConfig::refusal`]: pancetta_config::rig::PttConfig::refusal
pub fn ptt_route(rig: &RigConfig, rig_enabled: bool) -> PttRoute {
    if rig.ptt.method == PttMethod::Vox {
        return PttRoute::AudioOnly;
    }
    if !rig_enabled {
        return PttRoute::Cat;
    }
    let mut live_interface = rig.interface.clone();
    live_interface.enabled = true;
    if let Some(reason) = rig.ptt.refusal(&live_interface) {
        return PttRoute::Refused(reason);
    }
    let device = rig.ptt.device.as_deref().map(str::trim).unwrap_or("");
    let cat = rig.interface.port.trim();
    let rigctld = |ptt_type: &'static str, device: &str| {
        PttRoute::Rigctld(RigctldPtt {
            ptt_type,
            device: device.to_string(),
        })
    };
    match rig.ptt.method {
        PttMethod::None | PttMethod::Cat => PttRoute::Cat,
        PttMethod::SerialRts => {
            if resolves_to_cat_port(device, cat) {
                rigctld("RTS", cat)
            } else {
                PttRoute::Line(device.to_string())
            }
        }
        PttMethod::SerialDtr => {
            if resolves_to_cat_port(device, cat) {
                rigctld("DTR", cat)
            } else {
                rigctld("DTR", device)
            }
        }
        PttMethod::Cm108 => rigctld("CM108", device),
        // Unreachable after `refusal`, but never falls back to CAT.
        ref other => PttRoute::Refused(format!(
            "rig.ptt.method = \"{}\" has no keying path.",
            other.config_name()
        )),
    }
}

/// PAN-476: why a rigctld-keyed PTT method must not key, or `None` when the
/// rigctld pancetta talks to is its own live managed child spawned with the
/// wanted `-P`/`-p` pair. `managed` is that child's recorded pair (`None`
/// when there is no live managed child), and `daemon_listening` says whether
/// a rigctld was already listening on `endpoint` when the Hamlib start
/// probed it. PAN-541: `bind_timeout` is the wait a freshly spawned managed
/// child, still alive, used up without listening.
pub(crate) fn rigctld_ptt_refusal(
    method: &PttMethod,
    wanted: &RigctldPtt,
    managed: Option<&RigctldPtt>,
    daemon_listening: bool,
    bind_timeout: Option<Duration>,
    endpoint: &str,
) -> Option<String> {
    if managed == Some(wanted) {
        return None;
    }
    let name = method.config_name();
    if daemon_listening {
        Some(format!(
            "PTT: rig.ptt.method = \"{name}\" keys through a rigctld that pancetta starts with \
             {wanted}, but the rigctld listening on {endpoint} was not started that way by this \
             pancetta. TX will not key. Stop that rigctld and restart pancetta, or set \
             rig.ptt.method = \"cat\" to key through that rigctld's own PTT settings."
        ))
    } else if let Some(wait) = bind_timeout {
        Some(format!(
            "PTT: Managed rigctld was still not listening after {} at {endpoint}. TX will not \
             key. Check the rigctld log, then restart pancetta or reselect the rig.",
            format_bind_wait(wait)
        ))
    } else {
        Some(format!(
            "PTT: rig.ptt.method = \"{name}\" keys through a rigctld that pancetta starts with \
             {wanted}, but that rigctld is not running (it failed to start or exited). TX will \
             not key; check the rigctld lines in the log and restart pancetta."
        ))
    }
}

/// PAN-541: a managed-rigctld bind wait as operator copy: whole seconds as
/// `8 s`, anything finer in milliseconds.
pub(crate) fn format_bind_wait(wait: Duration) -> String {
    if wait.subsec_nanos() == 0 {
        format!("{} s", wait.as_secs())
    } else {
        format!("{} ms", wait.as_millis())
    }
}

/// PAN-540: the managed rigctld child, shared so a [`RigctldClient`]'s
/// key-down authority can ask whether this exact child is still running. A
/// later spawn is a different `Arc`, so it never answers for an old client.
///
/// [`RigctldClient`]: pancetta_hamlib::RigctldClient
pub(crate) type ManagedRigctld = Arc<Mutex<std::process::Child>>;

/// PAN-540: whether the managed child is still running. Fails closed: a
/// poisoned lock or a failed status read answers `false`.
pub(crate) fn managed_rigctld_running(child: &Mutex<std::process::Child>) -> bool {
    child
        .lock()
        .is_ok_and(|mut child| matches!(child.try_wait(), Ok(None)))
}

/// PAN-540: whether the managed child has definitely exited, the predicate
/// the drop sites used before the child was shared. A poisoned lock still
/// reads the child, so a dead one is always released.
pub(crate) fn managed_rigctld_exited(child: &Mutex<std::process::Child>) -> bool {
    child
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .try_wait()
        .ok()
        .flatten()
        .is_some()
}

/// PAN-540: kill and reap the managed child, even through a poisoned lock.
pub(crate) fn kill_managed_rigctld(child: &Mutex<std::process::Child>) {
    let mut child = child
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = child.kill();
    let _ = child.wait();
}

/// PAN-540: the key-down authority a managed-PTT [`RigctldClient`] asks after
/// each socket opens: "the child checked at start is still running". While
/// it runs it holds the listener, so a socket opened before a `true` answer
/// reached it.
///
/// [`RigctldClient`]: pancetta_hamlib::RigctldClient
pub(crate) fn managed_ptt_authority(child: ManagedRigctld) -> pancetta_hamlib::ManagedPttAuthority {
    Arc::new(move || managed_rigctld_running(&child))
}

type Opener = Arc<dyn Fn(&str) -> Result<Box<dyn RtsLine>> + Send + Sync>;

#[derive(Default)]
struct LineState {
    device: Option<String>,
    handle: Option<Box<dyn RtsLine>>,
    shut: bool,
    /// A `configure` that could not lower the old line to switch away from
    /// it: the target it wanted (`None` = CAT keying) and the CAT port. While
    /// set, every key-down is refused (it would key the old device, a method
    /// the operator no longer configured); the first confirmed low write
    /// applies the switch.
    pending_switch: Option<(Option<String>, String)>,
}

/// The coordinator's serial PTT line.
pub(crate) struct PttLine {
    opener: Opener,
    state: Mutex<LineState>,
    /// The line may be asserted: set before a key-down write, cleared only by
    /// a confirmed low write. Read lock-free by [`PttLine::is_asserted`].
    maybe_asserted: AtomicBool,
}

impl PttLine {
    /// The production line, opening real serial ports.
    pub(crate) fn serial() -> Self {
        Self::with_opener(Arc::new(|device: &str| {
            open_port_raw(device)
                .map(|port| Box::new(port) as Box<dyn RtsLine>)
                .map_err(anyhow::Error::from)
        }))
    }

    /// A line with a custom opener (tests use a fake line).
    pub(crate) fn with_opener(opener: Opener) -> Self {
        Self {
            opener,
            state: Mutex::new(LineState::default()),
            maybe_asserted: AtomicBool::new(false),
        }
    }

    /// Whether the line may be asserted right now.
    pub(crate) fn is_asserted(&self) -> bool {
        self.maybe_asserted.load(Ordering::Acquire)
    }

    /// Reconcile the line with this Hamlib start's target. Reuses an open
    /// handle for the same device, lowers and closes the old handle when the
    /// target changes or becomes `None`, refuses a device that resolves to
    /// the CAT port, and opens the new device with RTS low.
    pub(crate) async fn configure(
        self: &Arc<Self>,
        target: Option<String>,
        cat_port: &str,
    ) -> Result<()> {
        let line = self.clone();
        let cat_port = cat_port.trim().to_string();
        run_blocking(move || line.configure_blocking(target, &cat_port)).await
    }

    /// Assert (`true`) or drop (`false`) the line. A key-down is refused
    /// after shutdown, with no device, or on a poisoned lock; an unkey always
    /// tries to lower the line.
    pub(crate) async fn set(self: &Arc<Self>, asserted: bool) -> Result<()> {
        let line = self.clone();
        run_blocking(move || line.set_blocking(asserted)).await
    }

    /// Lower the line and latch it: every later key-down is refused, and an
    /// unkey still succeeds. A no-op when no line was ever configured.
    pub(crate) async fn release_for_shutdown(self: &Arc<Self>) -> Result<()> {
        let line = self.clone();
        run_blocking(move || line.release_blocking()).await
    }

    fn lock_for(&self, asserted: bool) -> Result<MutexGuard<'_, LineState>> {
        match self.state.lock() {
            Ok(guard) => Ok(guard),
            // Fail closed for TX, never block an unkey.
            Err(_) if asserted => Err(anyhow!(
                "serial PTT line state is poisoned; refusing to key"
            )),
            Err(poisoned) => Ok(poisoned.into_inner()),
        }
    }

    fn open_locked(&self, state: &mut LineState, device: &str) -> Result<()> {
        let mut handle = (self.opener)(device)
            .with_context(|| format!("cannot open serial PTT port {device}"))?;
        handle
            .write_rts(false)
            .with_context(|| format!("cannot open serial PTT port {device}"))?;
        self.maybe_asserted.store(false, Ordering::Release);
        state.handle = Some(handle);
        Ok(())
    }

    fn configure_blocking(&self, target: Option<String>, cat_port: &str) -> Result<()> {
        let mut state = self.lock_for(false)?;
        self.reconcile_locked(&mut state, target, cat_port)
    }

    fn reconcile_locked(
        &self,
        state: &mut LineState,
        target: Option<String>,
        cat_port: &str,
    ) -> Result<()> {
        state.pending_switch = None;
        if state.device == target && state.handle.is_some() {
            return Ok(());
        }
        if state.device != target {
            if let Some(old) = state.device.clone() {
                if self.is_asserted() {
                    // Never switch away from a line that may still key the
                    // rig: keep it (get_ptt reports On, so the watchdog keeps
                    // unkeying) and refuse key-downs until a low write is
                    // confirmed, which then applies the switch.
                    if let Err(e) = self.lower_locked(state, &old) {
                        state.pending_switch = Some((target, cat_port.to_string()));
                        return Err(e.context(format!(
                            "cannot switch the serial PTT port away from {old}: RTS may still \
                             be asserted there; TX is refused until it is confirmed low"
                        )));
                    }
                } else if let Some(handle) = state.handle.as_mut() {
                    if let Err(e) = handle.write_rts(false) {
                        tracing::warn!(
                            "Serial PTT: could not lower RTS on {old} before closing it: {e}"
                        );
                    }
                }
            }
            state.handle = None;
            self.maybe_asserted.store(false, Ordering::Release);
            state.device = None;
        }
        if state.shut {
            // Released for shutdown: never open (and so never pulse) a port.
            return Ok(());
        }
        let Some(device) = target else {
            return Ok(());
        };
        if resolves_to_cat_port(&device, cat_port) {
            return Err(anyhow!(
                "rig.ptt.device = \"{device}\" resolves to the CAT port (rig.interface.port = \
                 \"{cat_port}\"). rigctld owns that port; serial_rts needs a separate PTT port"
            ));
        }
        state.device = Some(device.clone());
        self.open_locked(state, &device)
    }

    /// Drive RTS low on `device`: through the open handle, or by reopening
    /// the port (which writes RTS low) when there is none or the write fails.
    fn lower_locked(&self, state: &mut LineState, device: &str) -> Result<()> {
        if let Some(handle) = state.handle.as_mut() {
            if handle.write_rts(false).is_ok() {
                self.maybe_asserted.store(false, Ordering::Release);
                return Ok(());
            }
            state.handle = None;
        }
        self.open_locked(state, device)
    }

    /// Whether a PTT device is configured (its open may still be pending).
    pub(crate) fn has_device(&self) -> bool {
        match self.state.lock() {
            Ok(state) => state.device.is_some(),
            Err(poisoned) => poisoned.into_inner().device.is_some(),
        }
    }

    pub(crate) fn unreleased_device(&self) -> Option<String> {
        match self.state.lock() {
            Ok(state) => state.pending_switch.as_ref().and(state.device.clone()),
            Err(poisoned) => {
                let state = poisoned.into_inner();
                state.pending_switch.as_ref().and(state.device.clone())
            }
        }
    }

    fn set_blocking(&self, asserted: bool) -> Result<()> {
        let mut state = self.lock_for(asserted)?;
        if asserted && state.shut {
            return Err(anyhow!(
                "serial PTT line is released for shutdown; refusing to key"
            ));
        }
        if asserted && state.pending_switch.is_some() {
            return Err(anyhow!(
                "serial PTT port {} may still be asserted from the previous PTT settings; \
                 refusing to key until it is confirmed low",
                state.device.as_deref().unwrap_or("?")
            ));
        }
        let result = self.drive_locked(&mut state, asserted);
        if result.is_ok() && !asserted && !self.is_asserted() {
            if let Some((target, cat_port)) = state.pending_switch.take() {
                // The old line is confirmed low: apply the deferred switch.
                // The unkey itself succeeded, so a failed open is only logged.
                if let Err(e) = self.reconcile_locked(&mut state, target, &cat_port) {
                    tracing::warn!("Serial PTT: {e:#}");
                }
            }
        }
        result
    }

    fn drive_locked(&self, state: &mut LineState, asserted: bool) -> Result<()> {
        let Some(device) = state.device.clone() else {
            if asserted {
                return Err(anyhow!("no serial PTT port is open; refusing to key"));
            }
            return Ok(());
        };
        if state.handle.is_none() {
            if !asserted && !self.is_asserted() {
                // Never asserted since the last confirmed low: nothing to drop.
                return Ok(());
            }
            // Reopening writes RTS low, which is the unkey itself.
            self.open_locked(state, &device)?;
            if !asserted {
                return Ok(());
            }
        }
        if asserted {
            self.maybe_asserted.store(true, Ordering::Release);
        }
        let Some(handle) = state.handle.as_mut() else {
            return Err(anyhow!("serial PTT port {device} has no open handle"));
        };
        match handle.write_rts(asserted) {
            Ok(()) => {
                if !asserted {
                    self.maybe_asserted.store(false, Ordering::Release);
                }
                Ok(())
            }
            Err(e) => {
                // Drop the handle so the next call reopens the port; the line
                // stays "possibly asserted" until a low write is confirmed.
                state.handle = None;
                Err(anyhow!(
                    "serial PTT port {device}: cannot {} RTS: {e}",
                    if asserted { "assert" } else { "drop" }
                ))
            }
        }
    }

    fn release_blocking(&self) -> Result<()> {
        {
            let mut state = self.lock_for(false)?;
            state.shut = true;
        }
        self.set_blocking(false)
    }
}

impl Drop for PttLine {
    /// Lower RTS before the handle closes: a line dropped without
    /// `release_for_shutdown` (the coordinator unwinding after a panic) must
    /// never leave the rig keyed. Best effort; HUPCL backs it on unix.
    fn drop(&mut self) {
        let state = match self.state.get_mut() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(handle) = state.handle.as_mut() {
            if let Err(e) = handle.write_rts(false) {
                tracing::warn!("Serial PTT: could not lower RTS while closing the port: {e}");
            }
        }
    }
}

/// Whether `device` canonicalizes to the CAT port (catches
/// `/dev/serial/by-id` symlinks). Skipped when either path does not resolve,
/// for example `COM3` on Windows. `test-rig --ptt` uses it too.
pub fn resolves_to_cat_port(device: &str, cat_port: &str) -> bool {
    if device == cat_port {
        return true;
    }
    if cat_port.is_empty() {
        return false;
    }
    match (
        std::fs::canonicalize(device),
        std::fs::canonicalize(cat_port),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

pub(crate) fn rigctld_opens_device(device: &str, cat_port: &str, ptt: Option<&RigctldPtt>) -> bool {
    resolves_to_cat_port(device, cat_port.trim())
        || ptt.is_some_and(|ptt| resolves_to_cat_port(device, ptt.device()))
}

async fn run_blocking<F>(body: F) -> Result<()>
where
    F: FnOnce() -> Result<()> + Send + 'static,
{
    tokio::task::spawn_blocking(body)
        .await
        .map_err(|e| anyhow!("serial PTT task failed: {e}"))?
}

/// A rig keyed by a [`PttLine`] instead of CAT. `set_ptt` drives the line,
/// `get_ptt` reports `On` while the line may be asserted, and every other
/// method forwards to the inner rig with the same arguments and result.
pub(crate) struct LineKeyedRig {
    inner: Arc<dyn RigControl + Send + Sync>,
    line: Arc<PttLine>,
    data_mode: Option<DataModeReadiness>,
    /// Serializes a key-down with the data-mode CAT mutations below, as the
    /// inner `RigctldClient` serializes `T 1` with them under its own lock.
    key_gate: tokio::sync::Mutex<()>,
    /// The configured method keys by CAT, and this wrapper is only here to
    /// unkey a retained RTS line it could not switch away from. Once that
    /// line is released (no device left), PTT goes to the inner rig.
    cat_after_release: bool,
}

impl LineKeyedRig {
    pub(crate) fn new(inner: Arc<dyn RigControl + Send + Sync>, line: Arc<PttLine>) -> Self {
        Self {
            inner,
            line,
            data_mode: None,
            key_gate: tokio::sync::Mutex::new(()),
            cat_after_release: false,
        }
    }

    /// The configured method keys by CAT: once the retained line is
    /// confirmed low and released, `set_ptt` keys the inner rig (PR #745).
    pub(crate) fn keying_cat_after_release(mut self) -> Self {
        self.cat_after_release = true;
        self
    }

    fn keys_by_cat(&self) -> bool {
        self.cat_after_release && !self.line.has_device()
    }

    /// The rig's data mode is managed (`rig.data_mode` is set). The inner
    /// `RigctldClient` refuses a mode or VFO change while it knows the rig is
    /// keyed, but under serial RTS it never sees the key-down. So, like it,
    /// this wrapper refuses a key-down while the data mode is not ready,
    /// refuses those CAT mutations while the line may be asserted, and drops
    /// the line before a (re)connect prepares the mode, as the client's own
    /// connect sends `T 0` first (PAN-357 review).
    pub(crate) fn with_data_mode(mut self, readiness: DataModeReadiness) -> Self {
        self.data_mode = Some(readiness);
        self
    }

    /// Under a managed data mode, hold the key gate and refuse while the
    /// line may be asserted. Without one, CAT mutations pass straight through.
    async fn unkeyed_mutation(&self) -> Result<Option<tokio::sync::MutexGuard<'_, ()>>> {
        if self.data_mode.is_none() {
            return Ok(None);
        }
        let gate = self.key_gate.lock().await;
        if self.line.is_asserted() {
            return Err(anyhow!("Cannot change rig data mode while keyed"));
        }
        Ok(Some(gate))
    }
}

// Keep in step with `pancetta-hamlib/src/rig.rs` (`trait RigControl`): every
// trait method, including the defaulted ones, must forward explicitly, or the
// wrapper silently answers with the trait default instead of the rig.
#[async_trait]
impl RigControl for LineKeyedRig {
    async fn receive_gain_capabilities(&self) -> Result<ReceiveGainCapabilities> {
        self.inner.receive_gain_capabilities().await
    }

    async fn get_receive_gain(&self) -> Result<ReceiveGain> {
        self.inner.get_receive_gain().await
    }

    async fn set_receive_gain(
        &self,
        gain: ReceiveGain,
        deadline: tokio::time::Instant,
    ) -> Result<()> {
        self.inner.set_receive_gain(gain, deadline).await
    }

    async fn connect(&self) -> Result<()> {
        if self.data_mode.is_none() {
            return self.inner.connect().await;
        }
        let _gate = self.key_gate.lock().await;
        // The client's connect sends `T 0` before it prepares the data mode;
        // the line is this rig's PTT, so drop it first.
        self.line.set(false).await?;
        self.inner.connect().await
    }

    async fn disconnect(&self) -> Result<()> {
        self.inner.disconnect().await
    }

    async fn get_status(&self) -> Result<RigStatus> {
        self.inner.get_status().await
    }

    async fn set_frequency(&self, vfo: Vfo, freq: u64) -> Result<()> {
        let _gate = self.unkeyed_mutation().await?;
        self.inner.set_frequency(vfo, freq).await
    }

    async fn set_frequency_once(&self, vfo: Vfo, freq: u64) -> Result<()> {
        let _gate = self.unkeyed_mutation().await?;
        self.inner.set_frequency_once(vfo, freq).await
    }

    async fn get_frequency(&self, vfo: Vfo) -> Result<u64> {
        self.inner.get_frequency(vfo).await
    }

    async fn set_mode(&self, vfo: Vfo, mode: Mode, width: Option<i32>) -> Result<()> {
        self.inner.set_mode(vfo, mode, width).await
    }

    async fn get_mode(&self, vfo: Vfo) -> Result<(Mode, i32)> {
        self.inner.get_mode(vfo).await
    }

    async fn set_vfo(&self, vfo: Vfo) -> Result<()> {
        let _gate = self.unkeyed_mutation().await?;
        self.inner.set_vfo(vfo).await
    }

    async fn get_vfo(&self) -> Result<Vfo> {
        self.inner.get_vfo().await
    }

    async fn set_ptt(&self, vfo: Vfo, ptt: PttState) -> Result<()> {
        if ptt == PttState::Off {
            // An unkey never waits for the gate.
            self.line.set(false).await?;
            if self.keys_by_cat() {
                return self.inner.set_ptt(vfo, PttState::Off).await;
            }
            return Ok(());
        }
        if self.keys_by_cat() {
            return self.inner.set_ptt(vfo, PttState::On).await;
        }
        let _gate = self.key_gate.lock().await;
        if self.data_mode.as_ref().is_some_and(|mode| !mode.is_ready()) {
            return Err(anyhow!("rig data mode is not ready"));
        }
        self.line.set(true).await
    }

    async fn get_ptt(&self, vfo: Vfo) -> Result<PttState> {
        if self.line.is_asserted() {
            return Ok(PttState::On);
        }
        self.inner.get_ptt(vfo).await
    }

    fn connection_generation(&self) -> u64 {
        self.inner.connection_generation()
    }

    async fn get_attenuator(&self) -> Result<i32> {
        self.inner.get_attenuator().await
    }

    async fn set_attenuator(&self, db: i32) -> Result<()> {
        self.inner.set_attenuator(db).await
    }

    async fn supported_attenuator_steps(&self) -> Result<Vec<i32>> {
        self.inner.supported_attenuator_steps().await
    }

    async fn set_power_level(&self, level: f32) -> Result<()> {
        self.inner.set_power_level(level).await
    }

    async fn get_power_level(&self) -> Result<f32> {
        self.inner.get_power_level().await
    }

    async fn set_preamp(&self, preamp_db: i32) -> Result<()> {
        self.inner.set_preamp(preamp_db).await
    }

    async fn get_preamp(&self) -> Result<i32> {
        self.inner.get_preamp().await
    }

    async fn get_s_meter(&self) -> Result<i32> {
        self.inner.get_s_meter().await
    }

    async fn get_swr(&self) -> Result<f32> {
        self.inner.get_swr().await
    }

    async fn reports_swr(&self) -> Result<bool> {
        self.inner.reports_swr().await
    }

    async fn get_tx_meter(&self, meter: TxMeter) -> Result<f32> {
        self.inner.get_tx_meter(meter).await
    }

    async fn tx_meter_levels(&self) -> Result<TxMeterLevels> {
        self.inner.tx_meter_levels().await
    }

    async fn set_memory_channel(&self, vfo: Vfo, channel: i32) -> Result<()> {
        let _gate = self.unkeyed_mutation().await?;
        self.inner.set_memory_channel(vfo, channel).await
    }

    async fn get_memory_channel(&self, vfo: Vfo) -> Result<i32> {
        self.inner.get_memory_channel(vfo).await
    }

    async fn set_scan(&self, vfo: Vfo, enable: bool) -> Result<()> {
        self.inner.set_scan(vfo, enable).await
    }

    async fn get_info(&self) -> Result<String> {
        self.inner.get_info().await
    }

    async fn set_split(&self, enabled: bool, tx_vfo: Vfo) -> Result<()> {
        let _gate = self.unkeyed_mutation().await?;
        self.inner.set_split(enabled, tx_vfo).await
    }

    async fn get_split(&self) -> Result<(bool, Vfo)> {
        self.inner.get_split().await
    }

    async fn get_split_freq(&self) -> Result<u64> {
        self.inner.get_split_freq().await
    }

    async fn set_split_freq(&self, tx_freq: u64) -> Result<()> {
        let _gate = self.unkeyed_mutation().await?;
        self.inner.set_split_freq(tx_freq).await
    }
}

/// PAN-618: a rig whose interface keys on the transmit audio itself (VOX,
/// [`PttRoute::AudioOnly`]). `set_ptt` never reaches the inner rig: a
/// key-down is a logical TX reservation and an unkey its release, both
/// acknowledged here, so the TX worker's `PttGuard`, the Hamlib command loop
/// and the watchdog keep serializing admission and settling releases without
/// a `T 1`/`T 0` to rigctld or a call into the mock rig. `get_ptt` reports
/// the reservation. Every other method forwards to the inner rig unchanged,
/// so CAT (when enabled) still sets and reads the dial, split and mode.
///
/// This is not `RigctldClient::with_ptt_refusal`: a refusal would mark every
/// frame unconfirmed under I11, while here the reservation is the whole
/// key-down and the audio flush is the stand-down.
pub(crate) struct AudioKeyedRig {
    inner: Arc<dyn RigControl + Send + Sync>,
    reserved: AtomicBool,
    /// Bumped by every release, so a reservation still waiting on
    /// `key_gate` when a release lands never stores `reserved` after it.
    release_epoch: std::sync::atomic::AtomicU64,
    /// The inner rig is the rig-off mock, whose meters are simulated: report
    /// no SWR metering (I20 warns, never blocks) instead of its fake reading.
    no_rig_meters: bool,
    data_mode: Option<DataModeReadiness>,
    /// Serializes a reservation with the data-mode CAT mutations below, as
    /// [`LineKeyedRig`] does for its line.
    key_gate: tokio::sync::Mutex<()>,
}

impl AudioKeyedRig {
    pub(crate) fn new(inner: Arc<dyn RigControl + Send + Sync>) -> Self {
        Self {
            inner,
            reserved: AtomicBool::new(false),
            release_epoch: std::sync::atomic::AtomicU64::new(0),
            no_rig_meters: false,
            data_mode: None,
            key_gate: tokio::sync::Mutex::new(()),
        }
    }

    /// Rig control is off: the inner rig is the mock, so SWR protection
    /// must not trust its simulated SWR.
    pub(crate) fn without_rig_meters(mut self) -> Self {
        self.no_rig_meters = true;
        self
    }

    /// The rig's data mode is managed (`rig.data_mode` is set): refuse a
    /// reservation while the data mode is not ready, and refuse data-mode CAT
    /// mutations while TX is reserved, as the inner `RigctldClient` would if
    /// it saw the key-down.
    pub(crate) fn with_data_mode(mut self, readiness: DataModeReadiness) -> Self {
        self.data_mode = Some(readiness);
        self
    }

    fn is_reserved(&self) -> bool {
        self.reserved.load(Ordering::Acquire)
    }

    async fn unkeyed_mutation(&self) -> Result<Option<tokio::sync::MutexGuard<'_, ()>>> {
        if self.data_mode.is_none() {
            return Ok(None);
        }
        let gate = self.key_gate.lock().await;
        if self.is_reserved() {
            return Err(anyhow!("Cannot change rig data mode while keyed"));
        }
        Ok(Some(gate))
    }
}

// Keep in step with `pancetta-hamlib/src/rig.rs` (`trait RigControl`), as
// `LineKeyedRig` does: every method forwards explicitly except `set_ptt` and
// `get_ptt`.
#[async_trait]
impl RigControl for AudioKeyedRig {
    async fn receive_gain_capabilities(&self) -> Result<ReceiveGainCapabilities> {
        self.inner.receive_gain_capabilities().await
    }

    async fn get_receive_gain(&self) -> Result<ReceiveGain> {
        self.inner.get_receive_gain().await
    }

    async fn set_receive_gain(
        &self,
        gain: ReceiveGain,
        deadline: tokio::time::Instant,
    ) -> Result<()> {
        self.inner.set_receive_gain(gain, deadline).await
    }

    async fn connect(&self) -> Result<()> {
        if self.data_mode.is_none() {
            return self.inner.connect().await;
        }
        // A (re)connect prepares the data mode (mode and VFO writes): never
        // while the interface may be keyed by transmit audio.
        let _gate = self.key_gate.lock().await;
        if self.is_reserved() {
            return Err(anyhow!(
                "Cannot prepare rig data mode while keyed; reconnecting after the transmission"
            ));
        }
        self.inner.connect().await
    }

    async fn disconnect(&self) -> Result<()> {
        self.inner.disconnect().await
    }

    async fn get_status(&self) -> Result<RigStatus> {
        let mut status = self.inner.get_status().await?;
        status.ptt = Some(if self.is_reserved() {
            PttState::On
        } else {
            PttState::Off
        });
        Ok(status)
    }

    async fn set_frequency(&self, vfo: Vfo, freq: u64) -> Result<()> {
        let _gate = self.unkeyed_mutation().await?;
        self.inner.set_frequency(vfo, freq).await
    }

    async fn set_frequency_once(&self, vfo: Vfo, freq: u64) -> Result<()> {
        let _gate = self.unkeyed_mutation().await?;
        self.inner.set_frequency_once(vfo, freq).await
    }

    async fn get_frequency(&self, vfo: Vfo) -> Result<u64> {
        self.inner.get_frequency(vfo).await
    }

    async fn set_mode(&self, vfo: Vfo, mode: Mode, width: Option<i32>) -> Result<()> {
        self.inner.set_mode(vfo, mode, width).await
    }

    async fn get_mode(&self, vfo: Vfo) -> Result<(Mode, i32)> {
        self.inner.get_mode(vfo).await
    }

    async fn set_vfo(&self, vfo: Vfo) -> Result<()> {
        let _gate = self.unkeyed_mutation().await?;
        self.inner.set_vfo(vfo).await
    }

    async fn get_vfo(&self) -> Result<Vfo> {
        self.inner.get_vfo().await
    }

    async fn set_ptt(&self, _vfo: Vfo, ptt: PttState) -> Result<()> {
        if ptt == PttState::Off {
            // A release never waits for the gate and never reaches the rig.
            self.release_epoch.fetch_add(1, Ordering::AcqRel);
            self.reserved.store(false, Ordering::Release);
            return Ok(());
        }
        let epoch = self.release_epoch.load(Ordering::Acquire);
        let _gate = self.key_gate.lock().await;
        if self.data_mode.as_ref().is_some_and(|mode| !mode.is_ready()) {
            return Err(anyhow!("rig data mode is not ready"));
        }
        if self.release_epoch.load(Ordering::Acquire) != epoch {
            // A release landed while this reservation waited for the gate.
            return Err(anyhow!("TX was released before the key-down was reserved"));
        }
        self.reserved.store(true, Ordering::Release);
        Ok(())
    }

    async fn get_ptt(&self, _vfo: Vfo) -> Result<PttState> {
        Ok(if self.is_reserved() {
            PttState::On
        } else {
            PttState::Off
        })
    }

    fn connection_generation(&self) -> u64 {
        self.inner.connection_generation()
    }

    async fn get_attenuator(&self) -> Result<i32> {
        self.inner.get_attenuator().await
    }

    async fn set_attenuator(&self, db: i32) -> Result<()> {
        self.inner.set_attenuator(db).await
    }

    async fn supported_attenuator_steps(&self) -> Result<Vec<i32>> {
        self.inner.supported_attenuator_steps().await
    }

    async fn set_power_level(&self, level: f32) -> Result<()> {
        self.inner.set_power_level(level).await
    }

    async fn get_power_level(&self) -> Result<f32> {
        self.inner.get_power_level().await
    }

    async fn set_preamp(&self, preamp_db: i32) -> Result<()> {
        self.inner.set_preamp(preamp_db).await
    }

    async fn get_preamp(&self) -> Result<i32> {
        self.inner.get_preamp().await
    }

    async fn get_s_meter(&self) -> Result<i32> {
        self.inner.get_s_meter().await
    }

    async fn get_swr(&self) -> Result<f32> {
        if self.no_rig_meters {
            return Err(anyhow!("no SWR reading: rig control is off"));
        }
        self.inner.get_swr().await
    }

    async fn reports_swr(&self) -> Result<bool> {
        if self.no_rig_meters {
            return Ok(false);
        }
        self.inner.reports_swr().await
    }

    async fn get_tx_meter(&self, meter: TxMeter) -> Result<f32> {
        if self.no_rig_meters {
            return Err(anyhow!("no TX meter reading: rig control is off"));
        }
        self.inner.get_tx_meter(meter).await
    }

    async fn tx_meter_levels(&self) -> Result<TxMeterLevels> {
        if self.no_rig_meters {
            return Err(anyhow!("no TX meter reading: rig control is off"));
        }
        self.inner.tx_meter_levels().await
    }

    async fn set_memory_channel(&self, vfo: Vfo, channel: i32) -> Result<()> {
        let _gate = self.unkeyed_mutation().await?;
        self.inner.set_memory_channel(vfo, channel).await
    }

    async fn get_memory_channel(&self, vfo: Vfo) -> Result<i32> {
        self.inner.get_memory_channel(vfo).await
    }

    async fn set_scan(&self, vfo: Vfo, enable: bool) -> Result<()> {
        self.inner.set_scan(vfo, enable).await
    }

    async fn get_info(&self) -> Result<String> {
        self.inner.get_info().await
    }

    async fn set_split(&self, enabled: bool, tx_vfo: Vfo) -> Result<()> {
        let _gate = self.unkeyed_mutation().await?;
        self.inner.set_split(enabled, tx_vfo).await
    }

    async fn get_split(&self) -> Result<(bool, Vfo)> {
        self.inner.get_split().await
    }

    async fn get_split_freq(&self) -> Result<u64> {
        self.inner.get_split_freq().await
    }

    async fn set_split_freq(&self, tx_freq: u64) -> Result<()> {
        let _gate = self.unkeyed_mutation().await?;
        self.inner.set_split_freq(tx_freq).await
    }
}

#[cfg(test)]
#[path = "ptt_line/tests/ptt_line_tests.rs"]
mod ptt_line_tests;

#[cfg(test)]
#[path = "ptt_line/tests/tx_frame_rts_tests.rs"]
mod tx_frame_rts_tests;

#[cfg(test)]
#[path = "ptt_line/tests/ptt_route_tests.rs"]
mod ptt_route_tests;

#[cfg(all(test, unix))]
#[path = "ptt_line/tests/managed_rigctld_ptt_tests.rs"]
mod managed_rigctld_ptt_tests;
