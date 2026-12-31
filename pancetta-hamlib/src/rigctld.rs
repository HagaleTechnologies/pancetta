//! Rigctld TCP client implementation
//!
//! This module provides a real implementation of the RigControl trait
//! that connects to rigctld (Hamlib's TCP daemon) for radio control.

use crate::models::{Mode, Vfo};
use crate::rig::{
    ConnectionState, PttState, ReceiveGain, ReceiveGainCapabilities, RigControl, RigStatus,
};
use crate::{DataModePolicy, DataModeReadiness};
use anyhow::{anyhow, Result};
use async_trait::async_trait;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, RwLock};
use tokio::time::{timeout, Duration};
use tracing::{error, info, instrument, warn};

/// Rigctld connection configuration
#[derive(Debug, Clone)]
pub struct RigctldConfig {
    /// Host address (default: "127.0.0.1")
    pub host: String,
    /// Port number (default: 4532)
    pub port: u16,
    /// Connection timeout in milliseconds
    pub timeout_ms: u64,
    /// Command timeout in milliseconds
    pub command_timeout_ms: u64,
    /// Retry count for failed commands
    pub retry_count: u32,
    /// Polling interval for status updates (milliseconds)
    pub poll_interval_ms: u64,
}

impl Default for RigctldConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 4532,
            timeout_ms: 5000,
            command_timeout_ms: 1000,
            retry_count: 3,
            poll_interval_ms: 500,
        }
    }
}

/// Rigctld client state
struct RigctldState {
    /// Current connection status
    connected: bool,
    /// Last frequency for caching
    last_frequency: u64,
    /// Last mode for caching
    last_mode: Mode,
    /// Last PTT state
    last_ptt: PttState,
    /// Last signal strength
    last_signal_strength: i32,
}

/// PAN-540: answers whether the managed rigctld the caller checked at start
/// is still running. [`RigctldClient`] asks it once per opened socket; a
/// connection it approved may key, any other can only unkey. It must fail
/// closed (answer `false` when it cannot tell).
pub type ManagedPttAuthority = Arc<dyn Fn() -> bool + Send + Sync>;

/// A persistent connection to rigctld with a buffered reader.
/// The BufReader must be kept alive across commands so that
/// partially-read data isn't lost between calls.
struct RigctldConnection {
    reader: BufReader<tokio::io::ReadHalf<TcpStream>>,
    writer: tokio::io::WriteHalf<TcpStream>,
    managed_ptt: bool,
}

/// Rigctld TCP client
pub struct RigctldClient {
    /// Configuration
    config: RigctldConfig,
    generation: AtomicU64,
    prepared_generation: AtomicU64,
    mode_epoch: u64,
    transaction: Mutex<()>,
    data_mode: Option<(DataModePolicy, DataModeReadiness)>,
    /// PAN-476: when set, every key-down (`On`, `OnMic`, `OnData`) fails
    /// with this reason before anything is written; an unkey still sends
    /// `T 0`.
    ptt_refusal: Option<String>,
    /// PAN-540: when set, every connect asks it after its socket opens,
    /// and only a connection it approved may send a key-down. Every
    /// connection can still unkey.
    managed_ptt_authority: Option<ManagedPttAuthority>,
    /// PAN-618: the interface keys on audio (VOX); this client never keys the
    /// rig. A data-mode (re)connect then checks PTT is off with a read-only
    /// `t` instead of forcing `T 0`, and fails closed if the rig reports
    /// anything else.
    audio_keyed: bool,
    /// Persistent connection (reader + writer)
    conn: Arc<Mutex<Option<RigctldConnection>>>,
    /// Internal state
    state: Arc<RwLock<RigctldState>>,
}

// Cancellation of an in-flight exchange loses the socket and mode confirmation.
struct ModeIoGuard<'a> {
    client: &'a RigctldClient,
    completed: bool,
}
impl Drop for ModeIoGuard<'_> {
    fn drop(&mut self) {
        if !self.completed {
            self.client.invalidate_mode();
        }
    }
}

impl RigctldClient {
    /// Create a new rigctld client
    pub fn new(config: RigctldConfig) -> Self {
        Self {
            config,
            generation: AtomicU64::new(0),
            prepared_generation: AtomicU64::new(0),
            mode_epoch: 0,
            transaction: Mutex::new(()),
            data_mode: None,
            ptt_refusal: None,
            managed_ptt_authority: None,
            audio_keyed: false,
            conn: Arc::new(Mutex::new(None)),
            state: Arc::new(RwLock::new(RigctldState {
                connected: false,
                last_frequency: 0,
                last_mode: Mode::USB,
                last_ptt: PttState::Off,
                last_signal_strength: -120,
            })),
        }
    }

    /// Opt into exact CAT mode application with shared TX readiness.
    pub fn with_data_mode(mut self, policy: DataModePolicy, readiness: DataModeReadiness) -> Self {
        readiness.configure(true);
        self.mode_epoch = readiness.epoch();
        self.data_mode = Some((policy, readiness));
        self
    }

    /// A `get_ptt` (`t`) reply as a [`PttState`]. PAN-618: shared by
    /// `get_ptt` and the audio-keyed data-mode check.
    fn parse_ptt_response(response: &str) -> Result<PttState> {
        match response.trim() {
            "0" => Ok(PttState::Off),
            "1" => Ok(PttState::On),
            "2" => Ok(PttState::OnMic),
            "3" => Ok(PttState::OnData),
            _ => Err(anyhow!("Invalid PTT response: {response}")),
        }
    }

    /// PAN-618: the rig keys on audio (VOX, the I15 route `AudioOnly`), so
    /// this client never writes PTT on its own. Its data-mode (re)connect
    /// verifies PTT is off with a read-only `t` instead of sending `T 0`.
    /// Key-downs never reach it: the coordinator wraps it in an audio-keyed
    /// adapter that acknowledges them locally.
    pub fn with_audio_keyed(mut self, audio_keyed: bool) -> Self {
        self.audio_keyed = audio_keyed;
        self
    }

    /// PAN-476: refuse every key-down with `reason` (the daemon this client
    /// talks to cannot key the configured PTT line). `None` keys normally.
    /// Unkeys are never refused.
    pub fn with_ptt_refusal(mut self, reason: Option<String>) -> Self {
        self.ptt_refusal = reason;
        self
    }

    /// PAN-540: bind key-down to a managed rigctld. Every connect asks
    /// `authority` once, after its socket opens and before it is used;
    /// only a connection it approved may send a key-down. The caller's
    /// authority answers whether the managed child it checked for the
    /// requested PTT arguments is still running. Every connection can
    /// still send PTT-off, and a key-down is never redialled or replayed.
    pub fn with_managed_ptt_authority(mut self, authority: ManagedPttAuthority) -> Self {
        self.managed_ptt_authority = Some(authority);
        self
    }

    async fn managed_lock(&self) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        if self.data_mode.is_some() {
            Some(self.transaction.lock().await)
        } else {
            None
        }
    }

    fn invalidate_mode(&self) {
        if let Some((_, readiness)) = &self.data_mode {
            readiness.invalidate_epoch(self.mode_epoch);
        }
        self.prepared_generation.store(0, Ordering::Release);
    }

    fn mode_ready(&self) -> bool {
        self.data_mode.as_ref().is_none_or(|(_, readiness)| {
            readiness.is_ready_for(self.mode_epoch)
                && self.prepared_generation.load(Ordering::Acquire)
                    == self.generation.load(Ordering::Acquire)
                && self.generation.load(Ordering::Acquire) != 0
        })
    }

    async fn begin_mutation(&self) -> Result<()> {
        self.invalidate_mode();
        if self.state.read().await.last_ptt != PttState::Off {
            return Err(anyhow!("Cannot change rig data mode while keyed"));
        }
        Ok(())
    }

    fn reserve_receive_restore(&self, rx: &str) {
        if let Some((_, readiness)) = &self.data_mode {
            readiness.reserve_restore(self.mode_epoch, if rx == "VFOA" { 1 } else { 2 });
        }
    }

    // A failed/cancelled temporary selection survives socket replacement and
    // component restart through the shared handle. Never infer RX from the
    // VFO we may have left selected while working on the split transmitter.
    async fn restore_receive_vfo(&self) -> Result<()> {
        if let Some((_, readiness)) = &self.data_mode {
            let target = readiness.restore_target();
            if target != 0 {
                let token = if target == 1 { "VFOA" } else { "VFOB" };
                self.send_command_inner(&format!("V {token}"), true).await?;
                readiness.restored(self.mode_epoch, target);
            }
        }
        Ok(())
    }

    async fn receive_vfo(&self) -> Result<&'static str> {
        match self.send_command("\\get_vfo").await?.as_str() {
            "VFOA" => Ok("VFOA"),
            "VFOB" => Ok("VFOB"),
            _ => Err(anyhow!("Cannot establish receive VFO for rig data mode")),
        }
    }

    // Caller owns transaction. No retries here: a reconnect loses VFO selection.
    async fn managed_frequency(&self, vfo: Vfo, frequency: u64) -> Result<()> {
        self.restore_receive_vfo().await?;
        let rx = self.receive_vfo().await?;
        let target = if vfo == Vfo::Current {
            rx
        } else {
            Self::vfo_to_string(vfo)
        };
        if target != rx {
            self.reserve_receive_restore(rx);
        }
        let result = async {
            if target != rx {
                self.send_command_inner(&format!("V {target}"), true)
                    .await?;
            }
            self.send_command_inner(&format!("F {frequency}"), true)
                .await?;
            Ok::<(), anyhow::Error>(())
        }
        .await;
        let restore = if target != rx {
            self.restore_receive_vfo().await
        } else {
            Ok(())
        };
        result?;
        restore?;
        self.prepare_mode(false, None).await?;
        self.state.write().await.last_frequency = frequency;
        Ok(())
    }

    // All preparation and ready publication is serialized with keying and VFO access.
    async fn prepare_mode(&self, unkey: bool, known_split: Option<(bool, Vfo)>) -> Result<()> {
        self.invalidate_mode();
        let Some((policy, readiness)) = &self.data_mode else {
            return Ok(());
        };
        let generation = self.generation.load(Ordering::Acquire);
        if unkey && self.audio_keyed {
            // PAN-618: never write PTT for an audio-keyed rig; read it under
            // the transaction already held and refuse unless it is off.
            let response = self.send_command_inner("t", false).await?;
            match Self::parse_ptt_response(&response)? {
                PttState::Off => self.state.write().await.last_ptt = PttState::Off,
                other => {
                    return Err(anyhow!(
                        "Cannot prepare rig data mode: the rig reports PTT {other:?} and \
                         pancetta does not key an audio-keyed (VOX) rig"
                    ))
                }
            }
        } else if unkey {
            self.send_command_inner("T 0", true).await?;
            self.state.write().await.last_ptt = PttState::Off;
        } else if self.state.read().await.last_ptt != PttState::Off {
            return Err(anyhow!("Cannot prepare rig data mode while keyed"));
        }
        self.restore_receive_vfo().await?;
        let rx = self.receive_vfo().await?;
        let (split, tx) = if let Some(split) = known_split {
            split
        } else {
            let response = self.send_command("s").await?;
            let mut lines = response.lines();
            Self::parse_split_vfo_response(lines.next().unwrap_or(""), lines.next().unwrap_or(""))?
        };
        let tx = if split {
            match tx {
                Vfo::A => "VFOA",
                Vfo::B => "VFOB",
                _ => return Err(anyhow!("Cannot establish split TX VFO for rig data mode")),
            }
        } else {
            rx
        };
        if tx != rx {
            self.reserve_receive_restore(rx);
        }
        let result = async {
            self.send_command_inner(&policy.command(), true).await?;
            if tx != rx {
                self.send_command_inner(&format!("V {tx}"), true).await?;
                self.send_command_inner(&policy.command(), true).await?;
            }
            Ok::<(), anyhow::Error>(())
        }
        .await;
        // Restore even after a failed selection or mode write. Failure stays blocked.
        let restore = if tx != rx {
            self.restore_receive_vfo().await
        } else {
            Ok(())
        };
        result?;
        restore?;
        if generation == 0 || generation != self.generation.load(Ordering::Acquire) {
            return Err(anyhow!("Rig connection changed during mode preparation"));
        }
        self.prepared_generation
            .store(generation, Ordering::Release);
        readiness.confirm(self.mode_epoch);
        Ok(())
    }

    async fn connect_unlocked(&self) -> Result<()> {
        self.invalidate_mode();
        info!(
            "Connecting to rigctld at {}:{}",
            self.config.host, self.config.port
        );

        let addr = format!("{}:{}", self.config.host, self.config.port);
        let connect_result = timeout(
            Duration::from_millis(self.config.timeout_ms),
            TcpStream::connect(&addr),
        )
        .await;

        match connect_result {
            Ok(Ok(stream)) => {
                stream.set_nodelay(true)?;
                // PAN-540: ask after the socket opened. A managed child that
                // is running now was running when this socket connected, so
                // this socket reached it.
                let managed_ptt = match &self.managed_ptt_authority {
                    Some(authority) => {
                        let running = authority();
                        if !running {
                            warn!("Managed rigctld is not running: this connection cannot key");
                        }
                        running
                    }
                    None => false,
                };

                // Split into reader/writer and wrap reader in BufReader
                let (read_half, write_half) = tokio::io::split(stream);
                *self.conn.lock().await = Some(RigctldConnection {
                    reader: BufReader::new(read_half),
                    writer: write_half,
                    managed_ptt,
                });

                // Update state
                let mut state = self.state.write().await;
                state.connected = true;
                self.generation.fetch_add(1, Ordering::SeqCst);

                info!("Successfully connected to rigctld");

                // Verify with a simple frequency query
                drop(state); // release write lock before send_command
                match self.send_command("f").await {
                    Ok(resp) => {
                        info!("Rigctld connection verified (freq={})", resp);
                        if self.data_mode.is_some() {
                            if let Err(error) = self.prepare_mode(true, None).await {
                                self.state.write().await.connected = false;
                                return Err(error);
                            }
                        }
                        Ok(())
                    }
                    Err(e) => {
                        error!("Failed to verify connection: {}", e);
                        let mut state = self.state.write().await;
                        state.connected = false;
                        *self.conn.lock().await = None;
                        Err(anyhow!("Connection verification failed: {}", e))
                    }
                }
            }
            Ok(Err(e)) => {
                error!("Failed to connect to rigctld: {}", e);
                Err(anyhow!("Connection failed: {}", e))
            }
            Err(_) => {
                error!("Connection timeout");
                Err(anyhow!("Connection timeout"))
            }
        }
    }

    /// Create with default configuration
    // rationale: inherent `default()` is kept (callers use `Type::default()`);
    // switching to a `Default` impl would change the public API shape.
    #[allow(clippy::should_implement_trait)]
    pub fn default() -> Self {
        Self::new(RigctldConfig::default())
    }

    /// Send a command and get response
    async fn send_command(&self, command: &str) -> Result<String> {
        self.send_command_inner(command, false).await
    }

    async fn send_command_inner(&self, command: &str, require_ack: bool) -> Result<String> {
        let mut conn_guard = self.conn.lock().await;
        if self.managed_ptt_authority.is_some()
            && Self::is_ptt_key_down(command)
            && conn_guard.as_ref().is_some_and(|conn| !conn.managed_ptt)
        {
            return Err(anyhow!(
                "PTT: the managed rigctld is not running. Restart pancetta to enable key-down."
            ));
        }
        let Some(mut conn) = conn_guard.take() else {
            self.invalidate_mode();
            self.state.write().await.connected = false;
            return Err(anyhow!("Not connected to rigctld"));
        };
        let mut cancellation = ModeIoGuard {
            client: self,
            completed: false,
        };
        let mut complete_error = false;
        let mut complete_response = false;
        let result = timeout(
            Duration::from_millis(self.config.command_timeout_ms),
            async {
                conn.writer
                    .write_all(format!("{command}\n").as_bytes())
                    .await?;
                conn.writer.flush().await?;
                let mut response = String::new();
                let n = conn.reader.read_line(&mut response).await?;
                if n == 0 || !response.ends_with('\n') {
                    return Err(anyhow!("rigctld closed or truncated response"));
                }
                complete_response = true;
                let response = response.trim().to_owned();
                complete_error = response.starts_with("RPRT ")
                    && response
                        .split_whitespace()
                        .nth(1)
                        .is_some_and(|s| s.parse::<i32>().is_ok());
                if require_ack && response != "RPRT 0" {
                    return Err(anyhow!(
                        "Missing successful rigctld acknowledgement: {response}"
                    ));
                }
                if response.starts_with("RPRT") {
                    if response != "RPRT 0" {
                        return Err(anyhow!("Rigctld error: {response}"));
                    }
                    return Ok(String::new());
                }
                if command.trim() == "s"
                    || (self.data_mode.is_some()
                        && matches!(command.split_whitespace().next(), Some("m" | "\\get_mode")))
                {
                    complete_response = false;
                    let mut vfo = String::new();
                    let n = conn.reader.read_line(&mut vfo).await?;
                    if n == 0 || !vfo.ends_with('\n') {
                        return Err(anyhow!("Incomplete rigctld split response"));
                    }
                    complete_response = true;
                    return Ok(format!("{response}\n{}", vfo.trim()));
                }
                Ok(response)
            },
        )
        .await
        .map_err(|_| anyhow!("Command timeout"))
        .and_then(|r| r);
        // Negative RPRT is a complete response, but dropping on errors also prevents
        // a malformed/late response from leaking into the next operation.
        if result.is_ok() || complete_error || (complete_response && self.data_mode.is_none()) {
            *conn_guard = Some(conn);
            cancellation.completed =
                result.is_ok() || self.data_mode.is_none() || (complete_error && !require_ack);
            if result.is_err() && self.data_mode.is_some() && require_ack {
                self.state.write().await.connected = false;
            }
        } else {
            self.state.write().await.connected = false;
        }
        result
    }

    // Keep the socket out of the shared slot while awaiting I/O. Cancellation
    // drops it, so a delayed response cannot be consumed by a later operation.
    async fn gain_request(
        &self,
        commands: &[String],
        deadline: tokio::time::Instant,
        extended: bool,
    ) -> Result<Vec<String>> {
        let mut cancellation = ModeIoGuard {
            client: self,
            completed: false,
        };
        let mut guard = tokio::time::timeout_at(deadline, self.conn.lock())
            .await
            .map_err(|_| anyhow!("Gain transaction deadline expired waiting for transport"))?;
        let mut conn = guard
            .take()
            .ok_or_else(|| anyhow!("Not connected to rigctld"))?;
        let mut capabilities_rejected = false;
        let result = tokio::time::timeout_at(deadline, async {
            let mut replies = Vec::new();
            for command in commands {
                // No command is initiated at or beyond the absolute deadline.
                if tokio::time::Instant::now() >= deadline {
                    return Err(anyhow!("Gain transaction deadline expired"));
                }
                conn.writer
                    .write_all(format!("{command}\n").as_bytes())
                    .await?;
                conn.writer.flush().await?;
                let mut response = String::new();
                loop {
                    let mut line = String::new();
                    let bytes = conn.reader.read_line(&mut line).await?;
                    if bytes == 0 || !line.ends_with('\n') {
                        return Err(anyhow!("Incomplete rigctld gain response"));
                    }
                    let line = line.trim();
                    if line.starts_with("RPRT") {
                        if line != "RPRT 0" {
                            // The optional dump_caps query can receive a complete error reply.
                            // Keep that socket so an unsupported query cannot revoke PTT.
                            capabilities_rejected = extended
                                && conn.managed_ptt
                                && line
                                    .strip_prefix("RPRT ")
                                    .is_some_and(|status| status.parse::<i32>().is_ok());
                            return Err(anyhow!("Rigctld gain error: {line}"));
                        }
                        if !extended && command.starts_with("l ") {
                            return Err(anyhow!("Missing integer gain readback"));
                        }
                        break;
                    }
                    if extended {
                        response.push_str(line);
                        response.push('\n');
                        if response.len() > 131072 {
                            return Err(anyhow!("Oversized rigctld capabilities response"));
                        }
                    } else if command.starts_with("l ") {
                        let value = line
                            .parse::<i32>()
                            .map_err(|_| anyhow!("Invalid integer gain: {line}"))?;
                        if !(0..=120).contains(&value) {
                            return Err(anyhow!("Invalid gain range: {line}"));
                        }
                        response.push_str(line);
                        break;
                    } else {
                        return Err(anyhow!("Missing gain command acknowledgement"));
                    }
                }
                replies.push(response);
            }
            Ok(replies)
        })
        .await
        .map_err(|_| anyhow!("Gain transaction timeout"))
        .and_then(|value| value);
        if result.is_ok() || capabilities_rejected {
            *guard = Some(conn);
            cancellation.completed = true;
        } else {
            self.state.write().await.connected = false;
        }
        result
    }

    /// A transport failure during `+\dump_caps` drops the link. A complete
    /// rejection keeps an authorized managed PTT socket available.
    async fn dump_caps(&self) -> Result<String> {
        let replies = self
            .gain_request(
                &["+\\dump_caps".to_owned()],
                tokio::time::Instant::now() + Duration::from_millis(self.config.command_timeout_ms),
                true,
            )
            .await?;
        replies
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("Missing dump_caps reply"))
    }

    /// Read an additional line from the connection (for multi-line responses).
    /// Must be called while the connection is still valid.
    async fn read_extra_line(&self) -> Result<String> {
        let mut conn_guard = self.conn.lock().await;
        if let Some(conn) = conn_guard.as_mut() {
            let mut line = String::new();
            match timeout(
                Duration::from_millis(self.config.command_timeout_ms),
                conn.reader.read_line(&mut line),
            )
            .await
            {
                Ok(Ok(0)) => Err(anyhow!("rigctld closed connection (extra line)")),
                Ok(Ok(_)) => Ok(line.trim().to_string()),
                Ok(Err(e)) => Err(anyhow!("Failed to read extra line: {}", e)),
                Err(_) => Err(anyhow!("Timeout reading extra line")),
            }
        } else {
            Err(anyhow!("Not connected to rigctld"))
        }
    }

    /// Send command with retry logic
    async fn send_command_with_retry(&self, command: &str) -> Result<String> {
        if self.managed_ptt_authority.is_some() && Self::is_ptt_key_down(command) {
            // Never redial or replay a key-down after a transport error.
            return self.send_command_inner(command, command == "T 1").await;
        }
        let mut last_error = None;

        for attempt in 0..self.config.retry_count {
            // PTT is only successful after an explicit daemon acknowledgement.
            // Keep the existing retry/reconnect policy for the production caller.
            match self
                .send_command_inner(command, matches!(command, "T 0" | "T 1"))
                .await
            {
                Ok(response) => return Ok(response),
                Err(e) => {
                    warn!("Command failed (attempt {}): {}", attempt + 1, e);
                    last_error = Some(e);

                    // Reconnect if disconnected
                    let state = self.state.read().await;
                    if !state.connected {
                        drop(state);
                        let reconnect = self.connect_unlocked().await;
                        if self.data_mode.is_some() {
                            reconnect?;
                        }
                    }
                }
            }
        }

        Err(last_error.unwrap_or_else(|| anyhow!("Command failed after retries")))
    }

    /// Parse frequency from response
    fn parse_frequency(response: &str) -> Result<u64> {
        response
            .trim()
            .parse::<u64>()
            .map_err(|e| anyhow!("Failed to parse frequency: {}", e))
    }

    /// Parse mode from response (mode + passband on one line, space-separated)
    #[allow(dead_code)]
    fn parse_mode(response: &str) -> Result<(Mode, i32)> {
        let parts: Vec<&str> = response.split_whitespace().collect();
        if parts.len() >= 2 {
            let mode = Self::string_to_mode(parts[0]);
            let passband = parts[1].parse::<i32>().unwrap_or_else(|_| {
                tracing::warn!(
                    "rigctld: could not parse passband from '{}', \
                     using 0 (disabled passband filter)",
                    parts[1]
                );
                0
            });
            Ok((mode, passband))
        } else {
            Err(anyhow!("Invalid mode response format"))
        }
    }

    /// Convert string to Mode enum
    fn string_to_mode(s: &str) -> Mode {
        match s.to_uppercase().as_str() {
            "USB" => Mode::USB,
            "LSB" => Mode::LSB,
            "CW" => Mode::CW,
            "FM" => Mode::FM,
            "AM" => Mode::AM,
            "RTTY" => Mode::RTTY,
            "FT8" => Mode::FT8,
            "FT4" => Mode::FT4,
            "PSK31" => Mode::PSK31,
            "PACKET" => Mode::PACKET,
            _ => Mode::USB, // Default
        }
    }

    /// Convert Mode enum to string
    fn mode_to_string(mode: Mode) -> &'static str {
        match mode {
            Mode::USB => "USB",
            Mode::LSB => "LSB",
            Mode::CW => "CW",
            Mode::FM => "FM",
            Mode::AM => "AM",
            Mode::RTTY => "RTTY",
            Mode::FT8 => "PKTUSB", // FT8 uses USB data mode
            Mode::FT4 => "PKTUSB", // FT4 uses USB data mode
            Mode::PSK31 => "PKTUSB",
            Mode::PACKET => "PKTFM",
            _ => "USB",
        }
    }

    /// First token of every rigctld command this client is permitted to send.
    ///
    /// SECURITY (I-12): `send_raw_command` is a public escape hatch, so an
    /// untrusted/buggy caller could otherwise reach *any* rigctld verb,
    /// including dangerous configuration ones (`\set_conf`, `q`/quit, reset,
    /// memory-clear, etc.). We constrain it to an allow-list keyed on the
    /// first whitespace-separated token. The set covers three groups.
    ///
    /// Verbs this client already issues internally (so nothing that works
    /// today breaks) — short form `f` (get_freq), `F` (set_freq), `m`
    /// (get_mode), `T` (set_ptt), `V` (set_vfo); long form `\set_mode`,
    /// `\get_ptt`, `\get_level`, `\set_vfo`, `\get_vfo`, `\set_level`,
    /// `\set_mem`, `\get_mem`, `\set_func`, `\get_info`.
    ///
    /// The standard read/write pairs of the above (so the escape hatch can
    /// read what it can already set and vice versa) — `M` (set_mode), `t`
    /// (get_ptt), `v` (get_vfo), `s` (get_split_vfo), `i` (get_split_freq).
    ///
    /// The antenna verbs the escape hatch was documented for — `y` (get_ant),
    /// `Y` (set_ant), `\get_ant`, `\set_ant`.
    ///
    /// Anything else (notably `\set_conf`, `q`, `Q`, `reset`, `\reset`,
    /// `\send_morse`, free text) is rejected without being sent.
    const ALLOWED_COMMAND_VERBS: &'static [&'static str] = &[
        // short-form verbs (internal + their read/write pair + antenna)
        "f",
        "F",
        "I",
        "i",
        "m",
        "M",
        "S",
        "s",
        "t",
        "T",
        "v",
        "V",
        "y",
        "Y",
        // long-form `\verb` commands (internal + antenna pair)
        "\\set_mode",
        "\\get_mode",
        "\\set_ptt",
        "\\get_ptt",
        "\\set_level",
        "\\get_level",
        "\\set_vfo",
        "\\get_vfo",
        "\\set_func",
        "\\get_func",
        "\\set_mem",
        "\\get_mem",
        "\\get_info",
        "\\set_ant",
        "\\get_ant",
    ];

    /// Send a raw command to rigctld and return the response string.
    ///
    /// This is a public escape hatch for commands that don't have a
    /// higher-level wrapper (e.g. antenna control via `y` / `Y`).
    ///
    /// The command must contain only printable ASCII characters (0x20..=0x7E).
    /// Embedded newlines (`\n`, `\r`) and non-printable bytes are rejected
    /// to prevent protocol injection. Additionally (I-12), the first token
    /// must be one of [`Self::ALLOWED_COMMAND_VERBS`]; any other verb
    /// (e.g. `\set_conf`, `q`, arbitrary text) is rejected without being
    /// sent to the rig.
    pub async fn send_raw_command(&self, cmd: &str) -> Result<String> {
        // Reject embedded newlines and non-printable ASCII to prevent injection
        if cmd.bytes().any(|b| b == b'\n' || b == b'\r') {
            return Err(anyhow!("raw command must not contain newline characters"));
        }
        if cmd.bytes().any(|b| !(0x20..=0x7E).contains(&b)) {
            return Err(anyhow!(
                "raw command must contain only printable ASCII characters (0x20-0x7E)"
            ));
        }
        // SECURITY (I-12): grammar allow-list keyed on the first token.
        if !Self::raw_command_allowed(cmd) {
            let verb = cmd.split_whitespace().next().unwrap_or("");
            return Err(anyhow!(
                "raw command verb '{}' is not in the rigctld allow-list",
                verb
            ));
        }
        // PAN-476: a raw key-down must not bypass the PTT refusal.
        if Self::is_ptt_key_down(cmd) {
            if let Some(reason) = &self.ptt_refusal {
                return Err(anyhow!("{reason}"));
            }
        }
        let _transaction = self.managed_lock().await;
        if self.data_mode.is_some() {
            // Raw commands must not bypass the generation or keyed-state gates.
            let verb = cmd.split_whitespace().next().unwrap_or("");
            if matches!(verb, "T" | "\\set_ptt") {
                return Err(anyhow!("Use set_ptt for a mode-managed rig"));
            }
            if matches!(
                verb,
                "F" | "I"
                    | "S"
                    | "V"
                    | "M"
                    | "\\set_mode"
                    | "\\set_vfo"
                    | "\\set_mem"
                    | "\\set_func"
            ) {
                self.begin_mutation().await?;
                let response = self.send_command_inner(cmd, true).await?;
                self.prepare_mode(false, None).await?;
                return Ok(response);
            }
        }
        self.send_command_with_retry(cmd).await
    }

    fn is_ptt_key_down(command: &str) -> bool {
        let mut tokens = command.split_whitespace();
        if !matches!(tokens.next(), Some("T" | "\\set_ptt")) {
            return false;
        }
        // Accept an explicit off argument, optionally preceded by a VFO.
        // A trailing zero alone does not establish that the command unkeys.
        match (tokens.next(), tokens.next(), tokens.next()) {
            (Some("0"), None, None) => false,
            (Some(vfo), Some("0"), None) => {
                !vfo.starts_with(|character: char| character.is_ascii_alphabetic())
            }
            _ => true,
        }
    }

    /// Returns `true` iff the first whitespace-separated token of `cmd` is in
    /// [`Self::ALLOWED_COMMAND_VERBS`]. Pure, side-effect-free helper so the
    /// I-12 allow-list can be unit-tested without a live rigctld connection.
    fn raw_command_allowed(cmd: &str) -> bool {
        let verb = cmd.split_whitespace().next().unwrap_or("");
        Self::ALLOWED_COMMAND_VERBS.contains(&verb)
    }

    /// Convert VFO enum to rigctld string
    fn vfo_to_string(vfo: Vfo) -> &'static str {
        match vfo {
            Vfo::A => "VFOA",
            Vfo::B => "VFOB",
            Vfo::Current => "currVFO",
            _ => "currVFO",
        }
    }

    /// Parse the flag and TX VFO returned by rigctld's `s` command.
    fn parse_split_vfo_response(flag_line: &str, vfo_line: &str) -> Result<(bool, Vfo)> {
        let enabled = match flag_line.trim() {
            "1" => true,
            "0" => false,
            other => {
                return Err(anyhow!(
                    "rigctld: could not parse split flag from '{other}'"
                ))
            }
        };
        let vfo = match vfo_line.trim() {
            "VFOA" => Vfo::A,
            "VFOB" => Vfo::B,
            _ => Vfo::Current,
        };
        Ok((enabled, vfo))
    }

    /// Zero is the coordinator's simplex sentinel, never a valid split dial.
    fn parse_split_freq_response(response: &str) -> Result<u64> {
        let frequency = Self::parse_frequency(response)?;
        if frequency == 0 {
            return Err(anyhow!("rigctld: split TX frequency must be positive"));
        }
        Ok(frequency)
    }

    /// Format the rigctld short-form command to set split mode + TX VFO.
    fn split_command(enabled: bool, tx_vfo: Vfo) -> String {
        format!(
            "S {} {}",
            if enabled { 1 } else { 0 },
            Self::vfo_to_string(tx_vfo)
        )
    }

    /// Format the rigctld short-form command to set the split TX frequency.
    fn split_freq_command(tx_freq: u64) -> String {
        format!("I {}", tx_freq)
    }
}

// Positional protocol-1 prefix. Never infer ATT from arbitrary numeric lines.
fn parse_attenuator_steps(body: &str) -> Result<Vec<i32>> {
    if body.len() > 65536 || body.lines().count() > 2048 {
        return Err(anyhow!("Oversize attenuator capabilities"));
    }
    let mut lines = body.lines().map(str::trim);
    if lines.next() != Some("dump_state:") || lines.next() != Some("1") {
        return Err(anyhow!("Unknown dump_state header or protocol"));
    }
    for _ in 0..2 {
        lines
            .next()
            .ok_or_else(|| anyhow!("Missing dump_state identity"))?
            .parse::<i32>()?;
    }
    for width in [7, 7, 2, 2] {
        loop {
            let row = lines
                .next()
                .ok_or_else(|| anyhow!("Missing dump_state section terminator"))?;
            let values: Vec<_> = row.split_whitespace().collect();
            if values.len() != width {
                return Err(anyhow!("Malformed dump_state section"));
            }
            let mut all_zero = true;
            for value in values {
                let number = if let Some(hex) = value.strip_prefix("0x") {
                    u64::from_str_radix(hex, 16)? as f64
                } else {
                    value.parse::<f64>()?
                };
                if !number.is_finite() {
                    return Err(anyhow!("Invalid dump_state section value"));
                }
                all_zero &= number == 0.0;
            }
            if all_zero {
                break;
            }
        }
    }
    for _ in 0..4 {
        lines
            .next()
            .ok_or_else(|| anyhow!("Missing dump_state limit"))?
            .parse::<i64>()?;
    }
    // Preamp is a separate list, never an ATT fallback.
    let parse_list = |line: &str| -> Result<Vec<i32>> {
        line.split_whitespace()
            .map(|v| {
                let db = v.parse::<i32>()?;
                if db < 0 {
                    return Err(anyhow!("Negative gain capability"));
                }
                Ok(db)
            })
            .collect()
    };
    parse_list(lines.next().ok_or_else(|| anyhow!("Missing preamp list"))?)?;
    let mut steps = parse_list(
        lines
            .next()
            .ok_or_else(|| anyhow!("Missing attenuator list"))?,
    )?;
    let mut masks = Vec::new();
    for _ in 0..6 {
        let line = lines
            .next()
            .ok_or_else(|| anyhow!("Missing operation mask"))?;
        let hex = line
            .strip_prefix("0x")
            .ok_or_else(|| anyhow!("Malformed operation mask"))?;
        masks.push(u64::from_str_radix(hex, 16)?);
    }
    if masks[2] & 2 == 0 || masks[3] & 2 == 0 || !steps.iter().any(|&v| v > 0) {
        return Err(anyhow!("Attenuator get/set unsupported"));
    }
    // Optional protocol-1 key/value extensions precede the terminal response.
    // Hamlib prints them, closed by a bare `done`, once any client ran chk_vfo.
    let mut done = false;
    loop {
        let line = lines
            .next()
            .ok_or_else(|| anyhow!("Missing terminal RPRT"))?;
        if line == "RPRT 0" {
            if lines.next().is_some() {
                return Err(anyhow!("Trailing dump_state data"));
            }
            break;
        }
        if !done && line == "done" {
            done = true;
        } else if done || !line.contains('=') {
            return Err(anyhow!("Invalid dump_state extension or terminal error"));
        }
    }
    steps.push(0);
    steps.sort_unstable();
    steps.dedup();
    Ok(steps)
}

#[async_trait]
impl RigControl for RigctldClient {
    async fn receive_gain_capabilities(&self) -> Result<ReceiveGainCapabilities> {
        let _transaction = self.managed_lock().await;
        parse_gain_capabilities(&self.dump_caps().await?)
    }

    async fn reports_swr(&self) -> Result<bool> {
        let _transaction = self.managed_lock().await;
        parse_reports_swr(&self.dump_caps().await?)
    }

    async fn tx_meter_levels(&self) -> Result<crate::rig::TxMeterLevels> {
        let _transaction = self.managed_lock().await;
        parse_tx_meter_levels(&self.dump_caps().await?)
    }

    async fn get_receive_gain(&self) -> Result<ReceiveGain> {
        let _transaction = self.managed_lock().await;
        let replies = self
            .gain_request(
                &["l PREAMP".to_owned(), "l ATT".to_owned()],
                tokio::time::Instant::now() + Duration::from_millis(self.config.command_timeout_ms),
                false,
            )
            .await?;
        Ok(ReceiveGain {
            preamp_db: replies[0].parse()?,
            attenuator_db: replies[1].parse()?,
        })
    }

    async fn set_receive_gain(
        &self,
        gain: ReceiveGain,
        deadline: tokio::time::Instant,
    ) -> Result<()> {
        let _transaction = self.managed_lock().await;
        if !(0..=120).contains(&gain.preamp_db) || !(0..=120).contains(&gain.attenuator_db) {
            return Err(anyhow!("Receive gain outside integer dB range"));
        }
        let preamp = format!("L PREAMP {}", gain.preamp_db);
        let attenuator = format!("L ATT {}", gain.attenuator_db);
        // Remove the opposite gain first. Both controls are always written,
        // including during restoration after a partially applied pair.
        let writes = if gain.attenuator_db > 0 {
            [preamp, attenuator]
        } else {
            [attenuator, preamp]
        };
        let replies = self
            .gain_request(
                &[
                    writes[0].clone(),
                    writes[1].clone(),
                    "l PREAMP".to_owned(),
                    "l ATT".to_owned(),
                ],
                deadline,
                false,
            )
            .await?;
        let actual = ReceiveGain {
            preamp_db: replies[2].parse()?,
            attenuator_db: replies[3].parse()?,
        };
        if actual != gain {
            return Err(anyhow!(
                "Receive-gain readback mismatch: requested {gain:?}, got {actual:?}"
            ));
        }
        Ok(())
    }

    #[instrument(skip(self))]
    async fn connect(&self) -> Result<()> {
        let _transaction = self.managed_lock().await;
        self.connect_unlocked().await
    }

    async fn disconnect(&self) -> Result<()> {
        let _transaction = self.managed_lock().await;
        self.invalidate_mode();
        info!("Disconnecting from rigctld");

        // Close connection
        *self.conn.lock().await = None;

        // Update state
        let mut state = self.state.write().await;
        state.connected = false;

        Ok(())
    }

    async fn get_status(&self) -> Result<RigStatus> {
        let state = self.state.read().await;

        Ok(RigStatus {
            connection_state: if state.connected {
                ConnectionState::Connected
            } else {
                ConnectionState::Disconnected
            },
            frequency: Some(state.last_frequency),
            mode: Some(state.last_mode),
            width: None,
            vfo: Some(Vfo::Current),
            ptt: Some(state.last_ptt),
            power_level: None,
            s_meter: Some(state.last_signal_strength),
            swr: None, // PAN-251: read live with get_swr; never invented
            memory_channel: None,
            last_update: std::time::Instant::now(),
            last_error: None,
        })
    }

    #[instrument(skip(self))]
    async fn set_frequency(&self, vfo: Vfo, frequency: u64) -> Result<()> {
        let _transaction = self.managed_lock().await;
        if self.data_mode.is_some() {
            self.begin_mutation().await?;
            return self.managed_frequency(vfo, frequency).await;
        }

        // Use short-form rigctld command: "F <freq>" sets current VFO frequency
        // For non-current VFO, switch VFO first
        if !matches!(vfo, Vfo::Current | Vfo::A) {
            self.send_command_with_retry(&format!("V {}", Self::vfo_to_string(vfo)))
                .await?;
        }
        let result = self
            .send_command_with_retry(&format!("F {}", frequency))
            .await;

        // Restore to VFO A after operating on a non-current VFO
        if !matches!(vfo, Vfo::Current | Vfo::A) {
            let _ = self.send_command_with_retry("V VFOA").await;
        }
        result?;

        // Update cached value
        let mut state = self.state.write().await;
        state.last_frequency = frequency;

        Ok(())
    }

    /// One `F` write, never retried: a rejected write (`RPRT -n`) or a
    /// transport error is returned as is. The data-mode path already sends
    /// its single `F` without retry.
    #[instrument(skip(self))]
    async fn set_frequency_once(&self, vfo: Vfo, frequency: u64) -> Result<()> {
        let _transaction = self.managed_lock().await;
        if self.data_mode.is_some() {
            self.begin_mutation().await?;
            return self.managed_frequency(vfo, frequency).await;
        }
        if !matches!(vfo, Vfo::Current | Vfo::A) {
            self.send_command_with_retry(&format!("V {}", Self::vfo_to_string(vfo)))
                .await?;
        }
        let result = self.send_command(&format!("F {}", frequency)).await;
        if !matches!(vfo, Vfo::Current | Vfo::A) {
            let _ = self.send_command_with_retry("V VFOA").await;
        }
        result?;
        self.state.write().await.last_frequency = frequency;
        Ok(())
    }

    async fn get_frequency(&self, vfo: Vfo) -> Result<u64> {
        let _transaction = self.managed_lock().await;
        if self.data_mode.is_some() && vfo != Vfo::Current {
            let mut cancellation = ModeIoGuard {
                client: self,
                completed: false,
            };
            self.restore_receive_vfo().await?;
            let rx = self.receive_vfo().await?;
            let target = Self::vfo_to_string(vfo);
            if target != rx {
                self.reserve_receive_restore(rx);
            }
            let result = async {
                if target != rx {
                    self.send_command_inner(&format!("V {target}"), true)
                        .await?;
                }
                Self::parse_frequency(&self.send_command("f").await?)
            }
            .await;
            let restore = if target != rx {
                self.restore_receive_vfo().await
            } else {
                Ok(())
            };
            let frequency = result?;
            restore?;
            cancellation.completed = true;
            return Ok(frequency);
        }
        // Use short-form: "f" gets current VFO frequency
        if !matches!(vfo, Vfo::Current | Vfo::A) {
            self.send_command_with_retry(&format!("V {}", Self::vfo_to_string(vfo)))
                .await?;
        }
        let result = async {
            let response = self.send_command_with_retry("f").await?;
            Self::parse_frequency(&response)
        }
        .await;

        // Restore to VFO A after operating on a non-current VFO
        if !matches!(vfo, Vfo::Current | Vfo::A) {
            let _ = self.send_command_with_retry("V VFOA").await;
        }
        let frequency = result?;

        // Update cached value
        let mut state = self.state.write().await;
        state.last_frequency = frequency;

        Ok(frequency)
    }

    #[instrument(skip(self))]
    async fn set_mode(&self, vfo: Vfo, mode: Mode, passband: Option<i32>) -> Result<()> {
        let _transaction = self.managed_lock().await;
        if self.data_mode.is_some() {
            return Err(anyhow!("The configured data mode owns mode control"));
        }

        // Switch VFO first if needed (same pattern as set_frequency)
        if !matches!(vfo, Vfo::Current | Vfo::A) {
            self.send_command_with_retry(&format!("V {}", Self::vfo_to_string(vfo)))
                .await?;
        }

        let pb = passband.unwrap_or(0);
        // rigctld \set_mode takes only (mode, passband), NOT (vfo, mode, passband)
        let cmd = format!("\\set_mode {} {}", Self::mode_to_string(mode), pb);

        let result = self.send_command_with_retry(&cmd).await;

        // Restore to VFO A after operating on a non-current VFO
        if !matches!(vfo, Vfo::Current | Vfo::A) {
            let _ = self.send_command_with_retry("V VFOA").await;
        }
        result?;

        // Update cached value
        let mut state = self.state.write().await;
        state.last_mode = mode;

        Ok(())
    }

    async fn get_mode(&self, _vfo: Vfo) -> Result<(Mode, i32)> {
        let _transaction = self.managed_lock().await;
        if self.data_mode.is_some() {
            let response = self.send_command_with_retry("m").await?;
            let (token, width) = response
                .split_once('\n')
                .ok_or_else(|| anyhow!("Incomplete mode response"))?;
            return Ok((Self::string_to_mode(token), width.parse()?));
        }
        // Use short-form "m" which returns two lines: mode\npassband\n
        // We must consume both lines to keep the BufReader in sync.
        let mode_str = self.send_command_with_retry("m").await?;
        let passband_str = self.read_extra_line().await.unwrap_or_default();
        let mode = Self::string_to_mode(&mode_str);
        let passband = passband_str.parse::<i32>().unwrap_or_else(|_| {
            tracing::warn!(
                "rigctld: could not parse passband from '{}', using 0",
                passband_str
            );
            0
        });

        // Update cached value
        let mut state = self.state.write().await;
        state.last_mode = mode;

        Ok((mode, passband))
    }

    #[instrument(skip(self))]
    async fn set_ptt(&self, _vfo: Vfo, state: PttState) -> Result<()> {
        if state != PttState::Off {
            if let Some(reason) = &self.ptt_refusal {
                return Err(anyhow!("{reason}"));
            }
        }
        let _transaction = self.managed_lock().await;
        if self.data_mode.is_some() && state != PttState::Off {
            if !self.mode_ready() {
                return Err(anyhow!("rig data mode is not ready"));
            }
            // Never reconnect or replay a key-down from an old slot.
            self.send_command_inner("T 1", true).await?;
            self.state.write().await.last_ptt = state;
            return Ok(());
        }

        let ptt_value = match state {
            PttState::On | PttState::OnMic | PttState::OnData => "1",
            PttState::Off => "0",
        };

        // Use rigctld's short-form command `T <0|1>` (no VFO arg). The
        // long-form `\set_ptt currVFO N` returns RPRT -1 (RIG_EINVAL) on
        // some hamlib drivers (incl. the FTdx10's) — short form works
        // reliably and matches tx_test's validated pattern.
        let cmd = format!("T {}", ptt_value);
        self.send_command_with_retry(&cmd).await?;

        // Update cached value
        let mut state_guard = self.state.write().await;
        state_guard.last_ptt = state;

        Ok(())
    }

    async fn get_ptt(&self, vfo: Vfo) -> Result<PttState> {
        let _transaction = self.managed_lock().await;
        let cmd = format!("\\get_ptt {}", Self::vfo_to_string(vfo));
        let response = self.send_command_with_retry(&cmd).await?;

        let ptt = Self::parse_ptt_response(&response)?;

        // Update cached value
        let mut state = self.state.write().await;
        state.last_ptt = ptt;

        Ok(ptt)
    }

    async fn get_s_meter(&self) -> Result<i32> {
        let _transaction = self.managed_lock().await;
        // Get signal strength
        let response = self.send_command_with_retry("\\get_level STRENGTH").await?;

        // Parse the integer reading (rigctld returns values like "-54").
        // Per hamlib convention, STRENGTH is dB relative to S9: 0 = S9,
        // -54 ≈ S0, +20 = S9 + 20 dB. On parse failure
        // return an error rather than the silent -120 fallback that would
        // be indistinguishable from a real "very weak signal" reading and
        // poison the SNR / band-noise displays in the TUI.
        let strength = response.trim().parse::<i32>().map_err(|e| {
            anyhow!(
                "rigctld: could not parse signal strength from '{}': {}",
                response.trim(),
                e
            )
        })?;

        // Update cached value
        let mut state = self.state.write().await;
        state.last_signal_strength = strength;

        Ok(strength)
    }

    async fn set_vfo(&self, vfo: Vfo) -> Result<()> {
        let _transaction = self.managed_lock().await;
        if self.data_mode.is_some() {
            self.begin_mutation().await?;
            self.send_command_inner(&format!("V {}", Self::vfo_to_string(vfo)), true)
                .await?;
            return self.prepare_mode(false, None).await;
        }

        let cmd = format!("\\set_vfo {}", Self::vfo_to_string(vfo));
        self.send_command_with_retry(&cmd).await?;
        Ok(())
    }

    async fn get_vfo(&self) -> Result<Vfo> {
        let _transaction = self.managed_lock().await;
        let response = self.send_command_with_retry("\\get_vfo").await?;

        let vfo = match response.trim() {
            "VFOA" => Vfo::A,
            "VFOB" => Vfo::B,
            _ => Vfo::Current,
        };

        Ok(vfo)
    }

    fn connection_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    async fn get_attenuator(&self) -> Result<i32> {
        let _transaction = self.managed_lock().await;
        let response = self.send_command("\\get_level ATT").await?;
        let db = response
            .parse::<i32>()
            .map_err(|_| anyhow!("Invalid integer attenuator response: {response}"))?;
        if db < 0 {
            return Err(anyhow!("Negative attenuator response"));
        }
        Ok(db)
    }

    async fn set_attenuator(&self, db: i32) -> Result<()> {
        let _transaction = self.managed_lock().await;
        if db < 0 {
            return Err(anyhow!("Attenuation must be nonnegative"));
        }
        // A gain change is never retried: a lost acknowledgement is ambiguous.
        let response = self
            .send_command_inner(&format!("\\set_level ATT {db}"), true)
            .await?;
        if !response.is_empty() {
            return Err(anyhow!("Missing attenuator acknowledgement"));
        }
        Ok(())
    }

    async fn supported_attenuator_steps(&self) -> Result<Vec<i32>> {
        timeout(Duration::from_secs(2), async {
            let mut stream =
                TcpStream::connect((self.config.host.as_str(), self.config.port)).await?;
            stream.write_all(b"+\\dump_state\n").await?;
            // Limit the read itself, including a peer that never sends a newline.
            let mut reader = BufReader::new(stream.take(65537));
            let mut body = String::new();
            for _ in 0..2048 {
                let mut line = String::new();
                if reader.read_line(&mut line).await? == 0 {
                    return Err(anyhow!("Truncated attenuator capabilities"));
                }
                body.push_str(&line);
                if body.len() > 65536 {
                    return Err(anyhow!("Oversize attenuator capabilities"));
                }
                if line.trim().starts_with("RPRT") {
                    return parse_attenuator_steps(&body);
                }
            }
            Err(anyhow!("Too many attenuator capability lines"))
        })
        .await
        .map_err(|_| anyhow!("Attenuator capability discovery timeout"))?
    }

    async fn set_power_level(&self, watts: f32) -> Result<()> {
        let _transaction = self.managed_lock().await;
        // Convert watts to percentage (0.0 - 1.0)
        // Assuming 100W max for now (should be configurable)
        let level = (watts / 100.0).clamp(0.0, 1.0);
        let cmd = format!("\\set_level RFPOWER {}", level);
        self.send_command_with_retry(&cmd).await?;
        Ok(())
    }

    async fn get_power_level(&self) -> Result<f32> {
        let _transaction = self.managed_lock().await;
        let response = self.send_command_with_retry("\\get_level RFPOWER").await?;

        // Parse as fraction (0.0 - 1.0) and convert to watts
        let level = response.trim().parse::<f32>().unwrap_or_else(|_| {
            tracing::warn!(
                "rigctld: could not parse power level from '{}', using 0.0",
                response.trim()
            );
            0.0
        });

        Ok(level * 100.0) // Convert to watts (assuming 100W max)
    }

    async fn set_preamp(&self, preamp_db: i32) -> Result<()> {
        let _transaction = self.managed_lock().await;
        self.send_command_with_retry(&format!("\\set_level PREAMP {}", preamp_db))
            .await?;
        Ok(())
    }

    async fn get_preamp(&self) -> Result<i32> {
        let _transaction = self.managed_lock().await;
        let response = self.send_command_with_retry("\\get_level PREAMP").await?;
        response.trim().parse::<i32>().map_err(|error| {
            anyhow!(
                "rigctld: could not parse PREAMP from '{}': {}",
                response.trim(),
                error
            )
        })
    }

    async fn get_swr(&self) -> Result<f32> {
        let _transaction = self.managed_lock().await;
        // PAN-251: read once, without retry warnings. The coordinator samples
        // every 500 ms while keyed and redials a dropped link itself. Never
        // invent a reading: an unparseable reply is an error, not 1.0:1.
        let response = self.send_command("\\get_level SWR").await?;
        response.trim().parse::<f32>().map_err(|e| {
            anyhow!(
                "rigctld: could not parse SWR from '{}': {}",
                response.trim(),
                e
            )
        })
    }

    async fn get_tx_meter(&self, meter: crate::rig::TxMeter) -> Result<f32> {
        let _transaction = self.managed_lock().await;
        // PAN-291: read once, without retry, like `get_swr`. The coordinator
        // samples every 500 ms while keyed. Never invent a reading: an
        // unparseable reply is an error, not 0.
        let level = meter.hamlib_level();
        let response = self.send_command(&format!("\\get_level {level}")).await?;
        response.trim().parse::<f32>().map_err(|e| {
            anyhow!(
                "rigctld: could not parse {} from '{}': {}",
                level,
                response.trim(),
                e
            )
        })
    }

    async fn set_memory_channel(&self, vfo: Vfo, channel: i32) -> Result<()> {
        let _transaction = self.managed_lock().await;
        if self.data_mode.is_some() {
            self.begin_mutation().await?;
            self.send_command_inner(
                &format!("\\set_mem {} {}", Self::vfo_to_string(vfo), channel),
                true,
            )
            .await?;
            return self.prepare_mode(false, None).await;
        }
        let cmd = format!("\\set_mem {} {}", Self::vfo_to_string(vfo), channel);
        self.send_command_with_retry(&cmd).await?;
        Ok(())
    }

    async fn get_memory_channel(&self, vfo: Vfo) -> Result<i32> {
        let _transaction = self.managed_lock().await;
        let cmd = format!("\\get_mem {}", Self::vfo_to_string(vfo));
        let response = self.send_command_with_retry(&cmd).await?;

        let channel = response
            .trim()
            .parse::<i32>()
            .map_err(|e| anyhow!("Failed to parse memory channel: {}", e))?;

        Ok(channel)
    }

    async fn set_scan(&self, vfo: Vfo, enable: bool) -> Result<()> {
        let _transaction = self.managed_lock().await;
        let scan_value = if enable { "1" } else { "0" };
        let cmd = format!(
            "\\set_func {} SCAN {}",
            Self::vfo_to_string(vfo),
            scan_value
        );
        self.send_command_with_retry(&cmd).await?;
        Ok(())
    }

    async fn get_info(&self) -> Result<String> {
        let _transaction = self.managed_lock().await;
        // NOTE: \dump_state returns dozens of lines and corrupts the BufReader
        // stream. Use the single-line \get_info command instead which returns
        // just the rig model/info string.
        let response = self.send_command_with_retry("\\get_info").await?;
        Ok(response)
    }

    #[instrument(skip(self))]
    async fn set_split(&self, enabled: bool, tx_vfo: Vfo) -> Result<()> {
        let _transaction = self.managed_lock().await;
        if self.data_mode.is_some() {
            self.begin_mutation().await?;
            self.send_command_inner(&Self::split_command(enabled, tx_vfo), true)
                .await?;
            return self.prepare_mode(false, Some((enabled, tx_vfo))).await;
        }

        // OPERATOR-CONFIRM(split): exact short-form verified on-air (FTdx10).
        self.send_command_with_retry(&Self::split_command(enabled, tx_vfo))
            .await?;
        Ok(())
    }

    async fn get_split(&self) -> Result<(bool, Vfo)> {
        let _transaction = self.managed_lock().await;
        // NOTE: `s` is Hamlib's standard get_split_vfo short form, returning
        // flag then TX VFO. Awaiting FTdx10 OPERATOR-CONFIRM(split-read).
        // Read once, without retry warnings: the coordinator logs unavailable
        // split readback once per episode and retries on the next poll tick.
        let response = self.send_command("s").await?;
        let (flag, vfo) = response
            .split_once('\n')
            .ok_or_else(|| anyhow!("Missing rigctld split VFO response"))?;
        Self::parse_split_vfo_response(flag, vfo)
    }

    async fn get_split_freq(&self) -> Result<u64> {
        let _transaction = self.managed_lock().await;
        // NOTE: `i` is Hamlib's standard get_split_freq short form.
        // Awaiting FTdx10 OPERATOR-CONFIRM(split-read), as above.
        let response = self.send_command("i").await?;
        Self::parse_split_freq_response(&response)
    }

    #[instrument(skip(self))]
    async fn set_split_freq(&self, tx_freq: u64) -> Result<()> {
        let _transaction = self.managed_lock().await;
        if self.data_mode.is_some() {
            self.begin_mutation().await?;
            self.send_command_inner(&Self::split_freq_command(tx_freq), true)
                .await?;
            return self.prepare_mode(false, None).await;
        }

        // OPERATOR-CONFIRM(split): exact short-form verified on-air (FTdx10).
        self.send_command_with_retry(&Self::split_freq_command(tx_freq))
            .await?;
        Ok(())
    }
}

// Hamlib dumpcaps.c emits dB-suffixed integer steps and named level lists.
// Unknown or malformed formats fail closed rather than guessing model values.
fn parse_gain_capabilities(response: &str) -> Result<ReceiveGainCapabilities> {
    fn field<'a>(response: &'a str, name: &str) -> Result<&'a str> {
        response
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .ok_or_else(|| anyhow!("Missing gain capability field {name}"))
    }
    for name in ["Get level:", "Set level:"] {
        let levels = field(response, name)?;
        if !["PREAMP", "ATT"].iter().all(|level| {
            levels
                .split_whitespace()
                .any(|token| token.split('(').next() == Some(*level))
        }) {
            return Err(anyhow!("Backend cannot read and set PREAMP and ATT"));
        }
    }
    fn steps(value: &str) -> Result<Vec<i32>> {
        let mut result = vec![0];
        for token in value.split_whitespace() {
            if token == "None" {
                continue;
            }
            let number = token.strip_suffix("dB").unwrap_or(token).parse::<i32>()?;
            if !(0..=120).contains(&number) {
                return Err(anyhow!("Invalid gain step"));
            }
            result.push(number);
        }
        result.sort_unstable();
        result.dedup();
        Ok(result)
    }
    Ok(ReceiveGainCapabilities {
        preamp_db: steps(field(response, "Preamp:")?)?,
        attenuator_db: steps(field(response, "Attenuator:")?)?,
    })
}

/// The level names in Hamlib's dump_caps `Get level:` line, with any
/// `(range)` suffix removed. A reply without that line is an error.
fn get_level_names(response: &str) -> Result<Vec<&str>> {
    let levels = response
        .lines()
        .find_map(|line| line.strip_prefix("Get level:"))
        .ok_or_else(|| anyhow!("Missing Get level capability field"))?;
    Ok(levels
        .split_whitespace()
        .filter_map(|token| token.split('(').next())
        .collect())
}

/// `true` when Hamlib's dump_caps `Get level:` list names SWR.
fn parse_reports_swr(response: &str) -> Result<bool> {
    Ok(get_level_names(response)?.contains(&"SWR"))
}

/// Which transmit meters Hamlib's dump_caps `Get level:` list names, by exact
/// token (PAN-291). `RFPOWER` alone is the power setting, not a meter.
fn parse_tx_meter_levels(response: &str) -> Result<crate::rig::TxMeterLevels> {
    let names = get_level_names(response)?;
    Ok(crate::rig::TxMeterLevels {
        alc: names.contains(&"ALC"),
        forward_power_watts: names.contains(&"RFPOWER_METER_WATTS"),
        forward_power_fraction: names.contains(&"RFPOWER_METER"),
    })
}

#[cfg(test)]
mod allow_list_tests {
    use super::*;

    /// Every command the client currently issues internally (plus the
    /// documented antenna escape-hatch verbs) must pass the I-12 allow-list,
    /// so tightening it breaks nothing that works today.
    #[test]
    fn accepts_all_internal_and_documented_commands() {
        let accepted = [
            // short-form internal callers
            "f",
            "F 14074000",
            "I 14090000",
            "s",
            "i",
            "m",
            "S 1 VFOB",
            "S 0 VFOA",
            "T 1",
            "T 0",
            "V VFOA",
            // their read/write pairs
            "M PKTUSB 0",
            "t",
            "v",
            // long-form internal callers
            "\\set_mode PKTUSB 0",
            "\\get_ptt VFOA",
            "\\get_level STRENGTH",
            "\\get_level RFPOWER",
            "\\get_level SWR",
            "\\get_level ALC",
            "\\get_level RFPOWER_METER",
            "\\get_level RFPOWER_METER_WATTS",
            "\\set_level RFPOWER 0.5",
            "\\set_vfo VFOA",
            "\\get_vfo",
            "\\set_func VFOA SCAN 1",
            "\\get_mem VFOA",
            "\\set_mem VFOA 3",
            "\\get_info",
            // documented antenna escape hatch
            "y",
            "Y 1",
            "\\get_ant",
            "\\set_ant 1",
        ];
        for cmd in accepted {
            assert!(
                RigctldClient::raw_command_allowed(cmd),
                "expected allow-list to accept {cmd:?}"
            );
        }
    }

    /// Unknown / dangerous verbs must be rejected without being sent.
    #[test]
    fn rejects_unknown_and_dangerous_commands() {
        let rejected = [
            "\\set_conf serial_speed 115200",
            "\\reset",
            "q",
            "Q",
            "reset",
            "\\send_morse hi",
            "\\dump_state",
            "rm -rf /",
            "arbitrary text",
            "",
            "   ",
            // an allowed verb only matches as the *first* token, not as an arg
            "echo f",
        ];
        for cmd in rejected {
            assert!(
                !RigctldClient::raw_command_allowed(cmd),
                "expected allow-list to reject {cmd:?}"
            );
        }
    }

    /// The async wrapper surfaces the rejection as an `Err` (and therefore
    /// never reaches `send_command_with_retry`). We use a client that is not
    /// connected; an allow-listed command would fail at the connection step,
    /// but a rejected command fails earlier with the allow-list message.
    #[tokio::test]
    async fn send_raw_command_rejects_disallowed_verb() {
        let client = RigctldClient::new(RigctldConfig::default());
        let err = client
            .send_raw_command("\\set_conf foo bar")
            .await
            .expect_err("disallowed verb must be rejected");
        assert!(
            err.to_string().contains("allow-list"),
            "unexpected error: {err}"
        );
    }
}

#[cfg(test)]
mod split_tests {
    use super::*;
    use crate::models::Vfo;

    #[test]
    fn split_command_strings() {
        assert_eq!(RigctldClient::split_command(true, Vfo::B), "S 1 VFOB");
        assert_eq!(RigctldClient::split_command(false, Vfo::A), "S 0 VFOA");
        assert_eq!(RigctldClient::split_freq_command(14_090_000), "I 14090000");
    }
}

#[cfg(test)]
mod split_read_tests {
    use super::*;

    pub(super) async fn connected_client() -> (Arc<RigctldClient>, TcpStream) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client_stream = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (server_stream, _) = listener.accept().await.unwrap();
        let client = Arc::new(RigctldClient::new(RigctldConfig {
            command_timeout_ms: 1_000,
            ..Default::default()
        }));
        let (reader, writer) = tokio::io::split(client_stream);
        *client.conn.lock().await = Some(RigctldConnection {
            reader: BufReader::new(reader),
            writer,
            managed_ptt: false,
        });
        client.state.write().await.connected = true;
        (client, server_stream)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn receive_gain_level_wire_round_trip_and_bad_response() {
        let (client, server) = connected_client().await;
        let server_task = tokio::spawn(async move {
            let (reader, mut writer) = tokio::io::split(server);
            let mut reader = BufReader::new(reader);
            for (expected, reply) in [
                ("\\set_level PREAMP 10\n", "RPRT 0\n"),
                ("\\get_level PREAMP\n", "10\n"),
                ("\\set_level ATT 6\n", "RPRT 0\n"),
                ("\\get_level ATT\n", "6\n"),
                ("\\get_level PREAMP\n", "invalid\n"),
                ("\\get_level ATT\n", "invalid\n"),
            ] {
                let mut command = String::new();
                reader.read_line(&mut command).await.unwrap();
                assert_eq!(command, expected);
                writer.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        client.set_preamp(10).await.unwrap();
        assert_eq!(client.get_preamp().await.unwrap(), 10);
        client.set_attenuator(6).await.unwrap();
        assert_eq!(client.get_attenuator().await.unwrap(), 6);
        assert!(client.get_preamp().await.is_err());
        assert!(client.get_attenuator().await.is_err());
        server_task.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn split_response_is_consumed_before_a_concurrent_frequency_query() {
        let (client, server) = connected_client().await;
        let (reader, mut writer) = tokio::io::split(server);
        let mut reader = BufReader::new(reader);
        let (first_line_tx, first_line_rx) = tokio::sync::oneshot::channel();
        let server_task = tokio::spawn(async move {
            let mut command = String::new();
            reader.read_line(&mut command).await.unwrap();
            assert_eq!(command, "s\n");
            writer.write_all(b"1\n").await.unwrap();
            first_line_tx.send(()).unwrap();
            command.clear();
            assert!(
                timeout(Duration::from_millis(20), reader.read_line(&mut command))
                    .await
                    .is_err(),
                "another command must not consume the pending VFO line"
            );
            writer.write_all(b"VFOB\n").await.unwrap();
            reader.read_line(&mut command).await.unwrap();
            assert_eq!(command, "f\n");
            writer.write_all(b"14074000\n").await.unwrap();
        });
        let split_client = client.clone();
        let split_task = tokio::spawn(async move { split_client.get_split().await });
        first_line_rx.await.unwrap();
        assert_eq!(
            client.get_frequency(Vfo::Current).await.unwrap(),
            14_074_000
        );
        assert_eq!(split_task.await.unwrap().unwrap(), (true, Vfo::B));
        server_task.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn unsupported_split_does_not_retry_or_consume_the_next_response() {
        let (client, server) = connected_client().await;
        let server_task = tokio::spawn(async move {
            let (reader, mut writer) = tokio::io::split(server);
            let mut reader = BufReader::new(reader);
            for (expected, reply) in [("s\n", "RPRT -11\n"), ("f\n", "14074000\n")] {
                let mut command = String::new();
                reader.read_line(&mut command).await.unwrap();
                assert_eq!(command, expected);
                writer.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        assert!(client.get_split().await.is_err());
        assert_eq!(
            client.get_frequency(Vfo::Current).await.unwrap(),
            14_074_000
        );
        server_task.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn incomplete_split_response_disconnects_instead_of_reusing_a_partial_reply() {
        let (client, mut server) = connected_client().await;
        let server_task = tokio::spawn(async move {
            let mut command = String::new();
            let mut reader = BufReader::new(&mut server);
            reader.read_line(&mut command).await.unwrap();
            assert_eq!(command, "s\n");
            server.write_all(b"1\n").await.unwrap();
        });
        assert!(client.get_split().await.is_err());
        assert!(!client.state.read().await.connected);
        assert!(client.conn.lock().await.is_none());
        server_task.await.unwrap();
    }

    #[test]
    fn parse_split_vfo_response() {
        for (flag, vfo, expected) in [
            ("1", "VFOB", (true, Vfo::B)),
            ("0", "VFOA", (false, Vfo::A)),
            ("1", "Mem", (true, Vfo::Current)),
            (" 1 ", " VFOB ", (true, Vfo::B)),
        ] {
            assert_eq!(
                RigctldClient::parse_split_vfo_response(flag, vfo).unwrap(),
                expected
            );
        }
        for flag in ["x", "", "2", "RPRT -1"] {
            assert!(RigctldClient::parse_split_vfo_response(flag, "VFOB").is_err());
        }
    }

    #[test]
    fn parse_split_freq_response() {
        assert_eq!(
            RigctldClient::parse_split_freq_response("15000000").unwrap(),
            15_000_000
        );
        for response in ["abc", "", "0", "-1"] {
            assert!(RigctldClient::parse_split_freq_response(response).is_err());
        }
    }
}

#[cfg(test)]
mod attenuator_tests {
    use super::*;

    // Protocol shape checked against Hamlib tests/rigctl_parse.c dump_state,
    // protocol 1, and include/hamlib/rig.h RIG_LEVEL_ATT bit 1 (2026-10-30).
    const STATE: &str = "dump_state:\n1\n1\n0\n1800000 30000000 0x4 -1 -1 0x1 0x1\n0 0 0 0 0 0 0\n0 0 0 0 0 0 0\n0x4 1\n0 0\n0x4 2400\n0 0\n0\n0\n0\n0\n10 20\n20 10 10\n0x0\n0x0\n0x2\n0x2\n0x0\n0x0\nRPRT 0\n";

    #[test]
    fn supported_attenuator_protocol_one() {
        assert_eq!(parse_attenuator_steps(STATE).unwrap(), vec![0, 10, 20]);
    }

    /// After any Hamlib client ran `chk_vfo`, upstream dump_state appends a
    /// key/value block closed by a bare `done` line (tests/rigctl_parse.c).
    #[test]
    fn accepts_the_extended_block_closed_by_done() {
        let extended = STATE.replace(
            "RPRT 0\n",
            "vfo_ops=0x0\nptt_type=0x1\nrigctld_version=Hamlib 4.6\nlevel_gran=0=0,1,0;\nparm_gran=\nrig_model=1\nhamlib_version=Hamlib 4.6\ndone\nRPRT 0\n",
        );
        assert_eq!(parse_attenuator_steps(&extended).unwrap(), vec![0, 10, 20]);
    }

    #[test]
    fn done_must_be_the_last_line_before_the_terminal_response() {
        for invalid in [
            STATE.replace("RPRT 0\n", "done\nrig_model=1\nRPRT 0\n"),
            STATE.replace("RPRT 0\n", "done\ndone\nRPRT 0\n"),
            STATE.replace("RPRT 0\n", "done\n"),
            STATE.replace("RPRT 0\n", "done\nRPRT -11\n"),
        ] {
            assert!(parse_attenuator_steps(&invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn rejects_unsafe_or_incomplete_capabilities() {
        for invalid in [
            STATE.replacen("\n1\n", "\n2\n", 1),
            STATE.replace("0x2", "0x0"),
            STATE.replace("20 10 10", ""),
            STATE.replace("20 10 10", "-6 10"),
            STATE.replacen("0 0 0 0 0 0 0", "0 0", 1),
            STATE.replace("RPRT 0", "RPRT -11"),
            STATE.replace("RPRT 0\n", ""),
            STATE.replace("0x2", "garbage"),
            "x".repeat(65537),
        ] {
            assert!(parse_attenuator_steps(&invalid).is_err(), "{invalid}");
        }
        assert!(!RigctldClient::raw_command_allowed("+\\dump_state"));
        assert!(!RigctldClient::raw_command_allowed("\\dump_state"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn attenuator_integer_commands_and_readback() {
        let (client, server) = super::split_read_tests::connected_client().await;
        let server_task = tokio::spawn(async move {
            let (reader, mut writer) = tokio::io::split(server);
            let mut reader = BufReader::new(reader);
            for (expected, reply) in [
                ("\\set_level ATT 10\n", "RPRT 0\n"),
                ("\\get_level ATT\n", "10\n"),
                ("\\set_level ATT 20\n", "RPRT -11\n"),
                ("\\get_level ATT\n", "-1\n"),
                ("\\get_level ATT\n", "1.0\n"),
                ("\\set_level ATT 10\n", "\n"),
                ("\\set_level ATT 10\n", "RPRT 0 garbage\n"),
            ] {
                let mut command = String::new();
                reader.read_line(&mut command).await.unwrap();
                assert_eq!(command, expected);
                writer.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        assert!(client.set_attenuator(-1).await.is_err());
        client.set_attenuator(10).await.unwrap();
        assert_eq!(client.get_attenuator().await.unwrap(), 10);
        assert!(client.set_attenuator(20).await.is_err());
        assert!(client.get_attenuator().await.is_err());
        assert!(client.get_attenuator().await.is_err());
        assert!(client.set_attenuator(10).await.is_err());
        assert!(client.set_attenuator(10).await.is_err());
        server_task.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn ptt_readback_never_treats_transmitting_or_malformed_states_as_off() {
        let (client, server) = super::split_read_tests::connected_client().await;
        let server_task = tokio::spawn(async move {
            let (reader, mut writer) = tokio::io::split(server);
            let mut reader = BufReader::new(reader);
            for reply in ["0\n", "1\n", "2\n", "3\n", "garbage\n", "RPRT 0\n"] {
                let mut command = String::new();
                reader.read_line(&mut command).await.unwrap();
                assert!(command.starts_with("\\get_ptt "));
                writer.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        for expected in [
            PttState::Off,
            PttState::On,
            PttState::OnMic,
            PttState::OnData,
        ] {
            assert_eq!(client.get_ptt(Vfo::Current).await.unwrap(), expected);
        }
        assert!(client.get_ptt(Vfo::Current).await.is_err());
        assert!(client.get_ptt(Vfo::Current).await.is_err());
        server_task.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn discovery_uses_separate_connection() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = RigctldClient::new(RigctldConfig {
            port: listener.local_addr().unwrap().port(),
            ..Default::default()
        });
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = tokio::io::split(stream);
            let mut reader = BufReader::new(reader);
            let mut command = String::new();
            reader.read_line(&mut command).await.unwrap();
            assert_eq!(command, "+\\dump_state\n");
            writer.write_all(STATE.as_bytes()).await.unwrap();
        });
        assert_eq!(
            client.supported_attenuator_steps().await.unwrap(),
            vec![0, 10, 20]
        );
        assert!(client.conn.lock().await.is_none());
        server.await.unwrap();
    }
    #[tokio::test(flavor = "current_thread")]
    async fn discovery_rejects_truncation_oversize_and_timeout() {
        for body in [
            Some(STATE.replace("RPRT 0\n", "")),
            Some("x".repeat(65537)),
            Some("\n".repeat(2049)),
            None,
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let client = RigctldClient::new(RigctldConfig {
                port: listener.local_addr().unwrap().port(),
                ..Default::default()
            });
            let server = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let (reader, mut writer) = tokio::io::split(stream);
                let mut reader = BufReader::new(reader);
                let mut request = String::new();
                reader.read_line(&mut request).await.unwrap();
                if let Some(body) = body {
                    let _ = writer.write_all(body.as_bytes()).await;
                } else {
                    tokio::time::sleep(Duration::from_millis(2100)).await;
                }
            });
            assert!(client.supported_attenuator_steps().await.is_err());
            assert!(client.conn.lock().await.is_none());
            server.await.unwrap();
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn attenuator_timeout_disconnects_without_retry() {
        let (client, server) = super::split_read_tests::connected_client().await;
        let server_task = tokio::spawn(async move {
            let mut reader = BufReader::new(server);
            let mut command = String::new();
            reader.read_line(&mut command).await.unwrap();
            assert_eq!(command, "\\set_level ATT 10\n");
            tokio::time::sleep(Duration::from_millis(1100)).await;
        });
        assert!(client.set_attenuator(10).await.is_err());
        assert!(client.conn.lock().await.is_none());
        assert!(!client.state.read().await.connected);
        server_task.await.unwrap();
    }
}

#[cfg(test)]
mod swr_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Fake rigctld: answers every `\get_level SWR` with `reply` and counts
    /// those requests until the client hangs up. Any other command fails the
    /// test.
    async fn swr_fixture(
        reply: &'static str,
    ) -> (
        Arc<RigctldClient>,
        Arc<AtomicUsize>,
        tokio::task::JoinHandle<()>,
    ) {
        let (client, server) = super::split_read_tests::connected_client().await;
        let requests = Arc::new(AtomicUsize::new(0));
        let counted = requests.clone();
        let task = tokio::spawn(async move {
            let (reader, mut writer) = tokio::io::split(server);
            let mut reader = BufReader::new(reader);
            loop {
                let mut command = String::new();
                if reader.read_line(&mut command).await.unwrap_or(0) == 0 {
                    break;
                }
                assert_eq!(command, "\\get_level SWR\n");
                counted.fetch_add(1, Ordering::SeqCst);
                if writer
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
        (client, requests, task)
    }

    /// Hang up, let the fake server drain, and return how many SWR reads it saw.
    pub(super) async fn requests_after_hangup(
        client: Arc<RigctldClient>,
        requests: Arc<AtomicUsize>,
        task: tokio::task::JoinHandle<()>,
    ) -> usize {
        drop(client);
        task.await.unwrap();
        requests.load(Ordering::SeqCst)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn get_swr_returns_a_numeric_reply_unchanged() {
        let (client, requests, task) = swr_fixture("4.2").await;
        assert_eq!(client.get_swr().await.unwrap(), 4.2);
        assert_eq!(requests_after_hangup(client, requests, task).await, 1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn get_swr_returns_zero_as_read() {
        let (client, requests, task) = swr_fixture("0.000000").await;
        assert_eq!(client.get_swr().await.unwrap(), 0.0);
        assert_eq!(requests_after_hangup(client, requests, task).await, 1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn get_swr_unparseable_reply_is_an_error_not_a_perfect_match() {
        for reply in ["N/A", ""] {
            let (client, requests, task) = swr_fixture(reply).await;
            let result = client.get_swr().await;
            assert!(result.is_err(), "{reply:?} must not read as {result:?}");
            assert_eq!(requests_after_hangup(client, requests, task).await, 1);
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn get_swr_rprt_error_is_read_once() {
        let (client, requests, task) = swr_fixture("RPRT -11").await;
        assert!(client.get_swr().await.is_err());
        assert_eq!(requests_after_hangup(client, requests, task).await, 1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn get_status_does_not_invent_swr() {
        let (client, requests, task) = swr_fixture("1.0").await;
        assert_eq!(client.get_status().await.unwrap().swr, None);
        // get_status reports cached state only; it sends nothing to the rig.
        assert_eq!(requests_after_hangup(client, requests, task).await, 0);
    }

    #[test]
    fn parse_reports_swr_reads_the_get_level_line() {
        for (response, expected) in [
            (
                "Get level: PREAMP(0..0/0) ATT(0..0/0) SWR(0..0/0) ALC(0..1/0)\n",
                true,
            ),
            // Older Hamlib lists bare level names.
            ("Get level: PREAMP ATT SWR STRENGTH\n", true),
            (
                "Get level: PREAMP(0..0/0) ATT(0..0/0) STRENGTH(-54..50/1)\n",
                false,
            ),
            // Exact token match: SWRX is not SWR.
            ("Get level: SWRX(0..0/0)\n", false),
        ] {
            assert_eq!(parse_reports_swr(response).unwrap(), expected, "{response}");
        }
        assert!(parse_reports_swr("dump_caps:\nSet level: SWR(0..0/0)\n").is_err());
    }
}

#[cfg(test)]
mod tx_meter_tests {
    use super::*;
    use crate::rig::{TxMeter, TxMeterLevels};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Fake rigctld: answers every command with `reply`, asserts each command
    /// equals `expected_command`, and counts requests until the client hangs up.
    async fn meter_fixture(
        expected_command: String,
        reply: &'static str,
    ) -> (
        Arc<RigctldClient>,
        Arc<AtomicUsize>,
        tokio::task::JoinHandle<()>,
    ) {
        let (client, server) = super::split_read_tests::connected_client().await;
        let requests = Arc::new(AtomicUsize::new(0));
        let counted = requests.clone();
        let task = tokio::spawn(async move {
            let (reader, mut writer) = tokio::io::split(server);
            let mut reader = BufReader::new(reader);
            loop {
                let mut command = String::new();
                if reader.read_line(&mut command).await.unwrap_or(0) == 0 {
                    break;
                }
                assert_eq!(command, expected_command);
                counted.fetch_add(1, Ordering::SeqCst);
                if writer
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
        (client, requests, task)
    }

    const METERS: [(TxMeter, &str); 3] = [
        (TxMeter::Alc, "\\get_level ALC\n"),
        (
            TxMeter::ForwardPowerWatts,
            "\\get_level RFPOWER_METER_WATTS\n",
        ),
        (TxMeter::ForwardPowerFraction, "\\get_level RFPOWER_METER\n"),
    ];

    #[tokio::test(flavor = "current_thread")]
    async fn get_tx_meter_sends_each_level_once() {
        for (meter, command) in METERS {
            let (client, requests, task) = meter_fixture(command.to_string(), "0.35").await;
            assert_eq!(client.get_tx_meter(meter).await.unwrap(), 0.35);
            assert_eq!(
                super::swr_tests::requests_after_hangup(client, requests, task).await,
                1,
                "{meter:?}"
            );
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn get_tx_meter_unparseable_reply_is_an_error() {
        for (meter, command) in METERS {
            for reply in ["N/A", ""] {
                let (client, requests, task) = meter_fixture(command.to_string(), reply).await;
                let result = client.get_tx_meter(meter).await;
                assert!(result.is_err(), "{reply:?} must not read as {result:?}");
                assert_eq!(
                    super::swr_tests::requests_after_hangup(client, requests, task).await,
                    1
                );
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn get_tx_meter_rprt_error_is_read_once() {
        let (client, requests, task) =
            meter_fixture("\\get_level ALC\n".to_string(), "RPRT -11").await;
        assert!(client.get_tx_meter(TxMeter::Alc).await.is_err());
        assert_eq!(
            super::swr_tests::requests_after_hangup(client, requests, task).await,
            1
        );
    }

    #[test]
    fn parse_tx_meter_levels_reads_the_get_level_line() {
        let all = TxMeterLevels {
            alc: true,
            forward_power_watts: true,
            forward_power_fraction: true,
        };
        for (response, expected) in [
            (
                "Get level: ATT(0..0/0) PREAMP(0..0/0) ALC(0..1/0) SWR(0..5/0) RFPOWER(0..1/0) RFPOWER_METER(0..1/0) RFPOWER_METER_WATTS(0..100/0)\n",
                all,
            ),
            // Older Hamlib lists bare level names.
            ("Get level: ALC RFPOWER_METER RFPOWER_METER_WATTS\n", all),
            // RFPOWER alone is the power setting, not a meter.
            ("Get level: PREAMP RFPOWER(0..1/0)\n", TxMeterLevels::default()),
            // Exact token match: ALCX is not ALC.
            ("Get level: ALCX(0..1/0)\n", TxMeterLevels::default()),
        ] {
            assert_eq!(parse_tx_meter_levels(response).unwrap(), expected, "{response}");
        }
        assert!(parse_tx_meter_levels("dump_caps:\nSet level: ALC(0..1/0)\n").is_err());
    }
}

#[cfg(test)]
mod receive_gain_tests {
    use super::*;

    async fn fixture(
        script: Vec<(&'static str, &'static str)>,
    ) -> (RigctldClient, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (server, _) = listener.accept().await.unwrap();
        let client = RigctldClient::default();
        let (reader, writer) = tokio::io::split(stream);
        *client.conn.lock().await = Some(RigctldConnection {
            reader: BufReader::new(reader),
            writer,
            managed_ptt: false,
        });
        let task = tokio::spawn(async move {
            let (reader, mut writer) = tokio::io::split(server);
            let mut reader = BufReader::new(reader);
            for (expected, reply) in script {
                let mut command = String::new();
                reader.read_line(&mut command).await.unwrap();
                assert_eq!(command.trim(), expected);
                writer.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        (client, task)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn gain_capabilities_read_complete_extended_reply() {
        let (client, task) = fixture(vec![("+\\dump_caps", "dump_caps:\nPreamp: 10dB 20dB\nAttenuator: 6dB 12dB\nGet level: PREAMP(0..0/0) ATT(0..0/0) STRENGTH(-54..50/1)\nSet level: PREAMP(0..0/0) ATT(0..0/0)\nRPRT 0\n"), ("l PREAMP", "10\n"), ("l ATT", "0\n")]).await;
        let caps = client.receive_gain_capabilities().await.unwrap();
        assert_eq!(caps.preamp_db, vec![0, 10, 20]);
        assert_eq!(caps.attenuator_db, vec![0, 6, 12]);
        assert_eq!(client.get_receive_gain().await.unwrap().preamp_db, 10);
        task.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn reports_swr_round_trips_dump_caps() {
        let (client, task) = fixture(vec![(
            "+\\dump_caps",
            "dump_caps:\nGet level: PREAMP(0..0/0) SWR(0..0/0)\nSet level: PREAMP(0..0/0)\nRPRT 0\n",
        )])
        .await;
        assert!(client.reports_swr().await.unwrap());
        task.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn tx_meter_levels_round_trips_dump_caps() {
        let (client, task) = fixture(vec![(
            "+\\dump_caps",
            "dump_caps:\nGet level: PREAMP(0..0/0) ALC(0..1/0) RFPOWER_METER_WATTS(0..100/0)\nSet level: PREAMP(0..0/0)\nRPRT 0\n",
        )])
        .await;
        assert_eq!(
            client.tx_meter_levels().await.unwrap(),
            crate::rig::TxMeterLevels {
                alc: true,
                forward_power_watts: true,
                forward_power_fraction: false,
            }
        );
        task.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn gain_pair_disables_other_control_and_confirms_readback() {
        let (client, task) = fixture(vec![
            ("L PREAMP 0", "RPRT 0\n"),
            ("L ATT 6", "RPRT 0\n"),
            ("l PREAMP", "0\n"),
            ("l ATT", "6\n"),
        ])
        .await;
        client
            .set_receive_gain(
                crate::ReceiveGain {
                    preamp_db: 0,
                    attenuator_db: 6,
                },
                tokio::time::Instant::now() + Duration::from_secs(1),
            )
            .await
            .unwrap();
        task.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn gain_readback_mismatch_never_succeeds() {
        let (client, task) = fixture(vec![
            ("L ATT 0", "RPRT 0\n"),
            ("L PREAMP 10", "RPRT 0\n"),
            ("l PREAMP", "0\n"),
            ("l ATT", "0\n"),
        ])
        .await;
        assert!(client
            .set_receive_gain(
                crate::ReceiveGain {
                    preamp_db: 10,
                    attenuator_db: 0
                },
                tokio::time::Instant::now() + Duration::from_secs(1)
            )
            .await
            .is_err());
        task.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn gain_invalid_integer_discards_connection() {
        let (client, task) = fixture(vec![("l PREAMP", "10.5\n")]).await;
        assert!(client.get_receive_gain().await.is_err());
        assert!(client.conn.lock().await.is_none());
        task.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn gain_partial_reply_and_error_discard_connection() {
        for reply in ["RPRT -11\n", "10"] {
            let (client, task) = fixture(vec![("l PREAMP", reply)]).await;
            assert!(client.get_receive_gain().await.is_err());
            assert!(client.conn.lock().await.is_none());
            task.await.unwrap();
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn gain_partial_pair_still_restores_both_original_controls() {
        let (client, task) =
            fixture(vec![("L ATT 0", "RPRT 0\n"), ("L PREAMP 20", "RPRT -1\n")]).await;
        assert!(client
            .set_receive_gain(
                ReceiveGain {
                    preamp_db: 20,
                    attenuator_db: 0
                },
                tokio::time::Instant::now() + Duration::from_secs(1)
            )
            .await
            .is_err());
        task.await.unwrap();
        // A failed transport is discarded; reconnect supplies a fresh stream.
        let (restored_client, restore_task) = fixture(vec![
            ("L ATT 0", "RPRT 0\n"),
            ("L PREAMP 10", "RPRT 0\n"),
            ("l PREAMP", "10\n"),
            ("l ATT", "0\n"),
        ])
        .await;
        *client.conn.lock().await = restored_client.conn.lock().await.take();
        client
            .set_receive_gain(
                ReceiveGain {
                    preamp_db: 10,
                    attenuator_db: 0,
                },
                tokio::time::Instant::now() + Duration::from_secs(1),
            )
            .await
            .unwrap();
        restore_task.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn gain_deadline_and_cancellation_discard_pending_reply() {
        for cancel in [false, true] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let stream = TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap();
            let (server, _) = listener.accept().await.unwrap();
            let client = RigctldClient::default();
            let (reader, writer) = tokio::io::split(stream);
            *client.conn.lock().await = Some(RigctldConnection {
                reader: BufReader::new(reader),
                writer,
                managed_ptt: false,
            });
            let mut server = BufReader::new(server);
            let transaction = client.set_receive_gain(
                ReceiveGain {
                    preamp_db: 10,
                    attenuator_db: 0,
                },
                tokio::time::Instant::now() + Duration::from_millis(30),
            );
            if cancel {
                tokio::pin!(transaction);
                let mut command = String::new();
                tokio::select! {
                    _ = &mut transaction => panic!("server has not acknowledged"),
                    _ = server.read_line(&mut command) => assert_eq!(command, "L ATT 0\n"),
                }
            } else {
                assert!(transaction.await.is_err());
            }
            // In either case an unfinished protocol exchange is quarantined.
            assert!(client.conn.lock().await.is_none());
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn gain_expired_deadline_never_writes() {
        let (client, mut server) = split_read_tests::connected_client().await;
        assert!(client
            .set_receive_gain(
                ReceiveGain {
                    preamp_db: 10,
                    attenuator_db: 0
                },
                tokio::time::Instant::now() - Duration::from_millis(1)
            )
            .await
            .is_err());
        let mut byte = [0];
        use tokio::io::AsyncReadExt;
        let read = timeout(Duration::from_millis(20), server.read(&mut byte)).await;
        assert!(read.is_err() || matches!(read, Ok(Ok(0))));
    }

    #[test]
    fn gain_capabilities_fail_closed() {
        for text in [
            "",
            "Preamp: 10dB\nAttenuator: 6dB\n",
            "Preamp: bogus\nAttenuator: 6dB\nGet level: PREAMP ATT\nSet level: PREAMP ATT\n",
        ] {
            assert!(parse_gain_capabilities(text).is_err());
        }
    }
}

#[cfg(test)]
mod managed_mode_tests {
    use super::*;

    async fn peer(
        script: Vec<(&'static str, &'static str)>,
    ) -> (
        RigctldClient,
        DataModeReadiness,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let readiness = DataModeReadiness::new(true);
        let client = RigctldClient::new(RigctldConfig {
            port: listener.local_addr().unwrap().port(),
            command_timeout_ms: 100,
            retry_count: 2,
            ..Default::default()
        })
        .with_data_mode(
            DataModePolicy::new("PKTUSB", Some(3000)).unwrap(),
            readiness.clone(),
        );
        let task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = tokio::io::split(stream);
            let mut read = BufReader::new(read);
            for (expected, response) in script {
                let mut line = String::new();
                read.read_line(&mut line).await.unwrap();
                assert_eq!(line.trim(), expected);
                write.write_all(response.as_bytes()).await.unwrap();
            }
        });
        (client, readiness, task)
    }

    fn startup() -> Vec<(&'static str, &'static str)> {
        vec![
            ("f", "14074000\n"),
            ("T 0", "RPRT 0\n"),
            ("\\get_vfo", "VFOA\n"),
            ("s", "0\nVFOA\n"),
            ("\\set_mode PKTUSB 3000", "RPRT 0\n"),
        ]
    }

    #[tokio::test(flavor = "current_thread")]
    async fn startup_and_band_hop_prepare_exact_mode_before_keying() {
        let mut script = startup();
        script.extend([
            ("\\get_vfo", "VFOA\n"),
            ("F 7074000", "RPRT 0\n"),
            ("\\get_vfo", "VFOA\n"),
            ("s", "0\nVFOA\n"),
            ("\\set_mode PKTUSB 3000", "RPRT 0\n"),
            ("T 1", "RPRT 0\n"),
            ("T 0", "RPRT 0\n"),
        ]);
        let (client, ready, server) = peer(script).await;
        assert!(!ready.is_ready());
        assert!(client.set_ptt(Vfo::Current, PttState::On).await.is_err());
        client.connect().await.unwrap();
        assert!(ready.is_ready());
        client.set_frequency(Vfo::A, 7_074_000).await.unwrap();
        assert!(ready.is_ready());
        client.set_ptt(Vfo::Current, PttState::On).await.unwrap();
        assert!(client.set_frequency(Vfo::A, 14_074_000).await.is_err());
        assert!(!ready.is_ready());
        client.set_ptt(Vfo::Current, PttState::Off).await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn split_applies_both_vfos_and_confirms_restoration() {
        let mut script = startup();
        script.extend([
            ("S 1 VFOB", "RPRT 0\n"),
            ("\\get_vfo", "VFOA\n"),
            ("\\set_mode PKTUSB 3000", "RPRT 0\n"),
            ("V VFOB", "RPRT 0\n"),
            ("\\set_mode PKTUSB 3000", "RPRT 0\n"),
            ("V VFOA", "RPRT 0\n"),
            ("T 1", "RPRT 0\n"),
        ]);
        let (client, ready, server) = peer(script).await;
        client.connect().await.unwrap();
        client.set_split(true, Vfo::B).await.unwrap();
        assert!(ready.is_ready());
        client.set_ptt(Vfo::Current, PttState::On).await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rejected_or_malformed_mode_and_failed_restore_never_allow_keying() {
        for reply in ["RPRT -1\n", "OK\n", ""] {
            let mut script = startup();
            script.last_mut().unwrap().1 = reply;
            let (client, ready, server) = peer(script).await;
            assert!(client.connect().await.is_err());
            assert!(!ready.is_ready());
            assert!(client.set_ptt(Vfo::Current, PttState::On).await.is_err());
            server.await.unwrap();
        }
        let mut script = startup();
        script.extend([
            ("S 1 VFOB", "RPRT 0\n"),
            ("\\get_vfo", "VFOA\n"),
            ("\\set_mode PKTUSB 3000", "RPRT 0\n"),
            ("V VFOB", "RPRT 0\n"),
            ("\\set_mode PKTUSB 3000", "RPRT 0\n"),
            ("V VFOA", "RPRT -1\n"),
        ]);
        let (client, ready, server) = peer(script).await;
        client.connect().await.unwrap();
        assert!(client.set_split(true, Vfo::B).await.is_err());
        assert!(!ready.is_ready());
        assert!(client.set_ptt(Vfo::Current, PttState::On).await.is_err());
        server.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn mode_rejection_restores_receive_vfo_and_never_blocks_unkey() {
        let mut script = startup();
        script.extend([
            ("S 1 VFOB", "RPRT 0\n"),
            ("\\get_vfo", "VFOA\n"),
            ("\\set_mode PKTUSB 3000", "RPRT 0\n"),
            ("V VFOB", "RPRT 0\n"),
            ("\\set_mode PKTUSB 3000", "RPRT -1\n"),
            ("V VFOA", "RPRT 0\n"),
            ("T 0", "RPRT 0\n"),
        ]);
        let (client, ready, server) = peer(script).await;
        client.connect().await.unwrap();
        assert!(client.set_split(true, Vfo::B).await.is_err());
        assert!(!ready.is_ready());
        client.set_ptt(Vfo::Current, PttState::Off).await.unwrap();
        assert!(!ready.is_ready());
        server.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn failed_key_down_is_not_retried_on_a_new_connection() {
        let mut script = startup();
        script.push(("T 1", ""));
        let (client, ready, server) = peer(script).await;
        client.connect().await.unwrap();
        assert!(client.set_ptt(Vfo::Current, PttState::On).await.is_err());
        assert!(!ready.is_ready());
        assert_eq!(client.connection_generation(), 1);
        server.await.unwrap();
    }
}

#[cfg(test)]
mod managed_recovery_tests {
    use super::*;

    async fn respond(
        reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>,
        writer: &mut tokio::net::tcp::OwnedWriteHalf,
        expected: &str,
        response: &str,
    ) {
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert_eq!(line.trim(), expected);
        writer.write_all(response.as_bytes()).await.unwrap();
    }

    async fn prepare(
        stream: TcpStream,
    ) -> (
        BufReader<tokio::net::tcp::OwnedReadHalf>,
        tokio::net::tcp::OwnedWriteHalf,
    ) {
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        for (command, response) in [
            ("f", "14074000\n"),
            ("T 0", "RPRT 0\n"),
            ("\\get_vfo", "VFOA\n"),
            ("s", "0\nVFOB\n"),
            ("\\set_mode PKTUSB 3000", "RPRT 0\n"),
        ] {
            respond(&mut read, &mut write, command, response).await;
        }
        (read, write)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn implicit_poll_reconnect_prepares_a_new_generation_before_fresh_key_down() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ready = DataModeReadiness::new(true);
        let client = RigctldClient::new(RigctldConfig {
            port: listener.local_addr().unwrap().port(),
            command_timeout_ms: 100,
            retry_count: 2,
            ..Default::default()
        })
        .with_data_mode(
            DataModePolicy::new("PKTUSB", Some(3000)).unwrap(),
            ready.clone(),
        );
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (mut read, write) = prepare(stream).await;
            let mut line = String::new();
            read.read_line(&mut line).await.unwrap();
            assert_eq!(line.trim(), "f");
            drop(read);
            drop(write);
            let (stream, _) = listener.accept().await.unwrap();
            let (mut read, mut write) = prepare(stream).await;
            respond(&mut read, &mut write, "f", "7074000\n").await;
            respond(&mut read, &mut write, "T 1", "RPRT 0\n").await;
        });
        client.connect().await.unwrap();
        assert_eq!(client.get_frequency(Vfo::Current).await.unwrap(), 7_074_000);
        assert_eq!(client.connection_generation(), 2);
        assert!(ready.is_ready());
        client.set_ptt(Vfo::Current, PttState::On).await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pending_split_mode_serializes_polling_and_cancel_invalidates_readiness() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ready = DataModeReadiness::new(true);
        let client = Arc::new(
            RigctldClient::new(RigctldConfig {
                port: listener.local_addr().unwrap().port(),
                command_timeout_ms: 500,
                ..Default::default()
            })
            .with_data_mode(
                DataModePolicy::new("PKTUSB", Some(3000)).unwrap(),
                ready.clone(),
            ),
        );
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (mut read, mut write) = prepare(stream).await;
            for (command, response) in [
                ("S 1 VFOB", "RPRT 0\n"),
                ("\\get_vfo", "VFOA\n"),
                ("\\set_mode PKTUSB 3000", "RPRT 0\n"),
                ("V VFOB", "RPRT 0\n"),
            ] {
                respond(&mut read, &mut write, command, response).await;
            }
            let mut line = String::new();
            read.read_line(&mut line).await.unwrap();
            assert_eq!(line.trim(), "\\set_mode PKTUSB 3000");
            entered_tx.send(()).unwrap();
            release_rx.await.unwrap();
            // Abort must close the socket, rather than reuse a late mode reply.
            line.clear();
            assert_eq!(read.read_line(&mut line).await.unwrap(), 0);
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut read = BufReader::new(read);
            // The rig is still on B after cancellation. Restore A before
            // asking which VFO is the receive VFO on the new connection.
            for (command, response) in [
                ("f", "7075000\n"),
                ("T 0", "RPRT 0\n"),
                ("V VFOA", "RPRT 0\n"),
                ("\\get_vfo", "VFOA\n"),
                ("s", "1\nVFOB\n"),
                ("\\set_mode PKTUSB 3000", "RPRT 0\n"),
                ("V VFOB", "RPRT 0\n"),
                ("\\set_mode PKTUSB 3000", "RPRT 0\n"),
                ("V VFOA", "RPRT 0\n"),
                ("T 1", "RPRT 0\n"),
            ] {
                respond(&mut read, &mut write, command, response).await;
            }
        });
        client.connect().await.unwrap();
        let task = tokio::spawn({
            let client = client.clone();
            async move { client.set_split(true, Vfo::B).await }
        });
        entered_rx.await.unwrap();
        assert!(!ready.is_ready());
        // Poll cannot send while the temporary B is selected.
        let mut poll = Box::pin(client.get_frequency(Vfo::Current));
        assert!(matches!(
            futures::poll!(&mut poll),
            std::task::Poll::Pending
        ));
        drop(poll);
        task.abort();
        let _ = task.await;
        assert!(!ready.is_ready());
        assert!(client.set_ptt(Vfo::Current, PttState::On).await.is_err());
        release_tx.send(()).unwrap();
        client.connect().await.unwrap();
        assert!(ready.is_ready());
        client.set_ptt(Vfo::Current, PttState::On).await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn mode_timeout_keeps_readiness_blocked_and_drops_socket() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ready = DataModeReadiness::new(true);
        let client = RigctldClient::new(RigctldConfig {
            port: listener.local_addr().unwrap().port(),
            command_timeout_ms: 20,
            ..Default::default()
        })
        .with_data_mode(
            DataModePolicy::new("PKTUSB", Some(3000)).unwrap(),
            ready.clone(),
        );
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut read = BufReader::new(read);
            for (command, response) in [
                ("f", "14074000\n"),
                ("T 0", "RPRT 0\n"),
                ("\\get_vfo", "VFOA\n"),
                ("s", "0\nVFOA\n"),
            ] {
                respond(&mut read, &mut write, command, response).await;
            }
            let mut line = String::new();
            read.read_line(&mut line).await.unwrap();
            assert_eq!(line.trim(), "\\set_mode PKTUSB 3000");
            done_rx.await.unwrap();
            line.clear();
            assert_eq!(read.read_line(&mut line).await.unwrap(), 0);
        });
        let error = client.connect().await.unwrap_err();
        assert!(error.to_string().contains("timeout"));
        assert!(!ready.is_ready());
        assert!(client.conn.lock().await.is_none());
        assert!(client.set_ptt(Vfo::Current, PttState::On).await.is_err());
        done_tx.send(()).unwrap();
        server.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn no_policy_connect_qsy_split_and_key_never_write_mode() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = RigctldClient::new(RigctldConfig {
            port: listener.local_addr().unwrap().port(),
            ..Default::default()
        });
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut read = BufReader::new(read);
            for (command, response) in [
                ("f", "14074000\n"),
                ("F 7074000", "RPRT 0\n"),
                ("S 1 VFOB", "RPRT 0\n"),
                ("I 7075000", "RPRT 0\n"),
                ("T 1", "RPRT 0\n"),
                ("T 0", "RPRT 0\n"),
            ] {
                respond(&mut read, &mut write, command, response).await;
            }
        });
        client.connect().await.unwrap();
        client.set_frequency(Vfo::A, 7_074_000).await.unwrap();
        client.set_split(true, Vfo::B).await.unwrap();
        client.set_split_freq(7_075_000).await.unwrap();
        client.set_ptt(Vfo::Current, PttState::On).await.unwrap();
        client.set_ptt(Vfo::Current, PttState::Off).await.unwrap();
        server.await.unwrap();
    }
    #[tokio::test(flavor = "current_thread")]
    async fn rejected_optional_read_while_keyed_keeps_connection_and_mode_ready() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ready = DataModeReadiness::new(true);
        let client = RigctldClient::new(RigctldConfig {
            port: listener.local_addr().unwrap().port(),
            retry_count: 1,
            ..Default::default()
        })
        .with_data_mode(
            DataModePolicy::new("PKTUSB", Some(3000)).unwrap(),
            ready.clone(),
        );
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (mut read, mut write) = prepare(stream).await;
            for (command, response) in [
                ("T 1", "RPRT 0\n"),
                ("\\get_level STRENGTH", "RPRT -11\n"),
                ("\\get_level SWR", "RPRT -11\n"),
                ("f", "14074000\n"),
                ("T 0", "RPRT 0\n"),
            ] {
                respond(&mut read, &mut write, command, response).await;
            }
        });
        client.connect().await.unwrap();
        client.set_ptt(Vfo::Current, PttState::On).await.unwrap();
        assert!(client.get_s_meter().await.is_err());
        assert!(client.get_swr().await.is_err());
        assert!(ready.is_ready());
        assert_eq!(
            client.get_frequency(Vfo::Current).await.unwrap(),
            14_074_000
        );
        assert_eq!(client.connection_generation(), 1);
        client.set_ptt(Vfo::Current, PttState::Off).await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn failed_receive_restore_is_retried_before_preparing_a_replacement_connection() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ready = DataModeReadiness::new(true);
        let client = RigctldClient::new(RigctldConfig {
            port: listener.local_addr().unwrap().port(),
            ..Default::default()
        })
        .with_data_mode(
            DataModePolicy::new("PKTUSB", Some(3000)).unwrap(),
            ready.clone(),
        );
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (mut read, mut write) = prepare(stream).await;
            for (command, response) in [
                ("S 1 VFOB", "RPRT 0\n"),
                ("\\get_vfo", "VFOA\n"),
                ("\\set_mode PKTUSB 3000", "RPRT 0\n"),
                ("V VFOB", "RPRT 0\n"),
                ("\\set_mode PKTUSB 3000", "RPRT 0\n"),
                ("V VFOA", "RPRT -1\n"),
            ] {
                respond(&mut read, &mut write, command, response).await;
            }
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut read = BufReader::new(read);
            for (command, response) in [
                ("f", "7075000\n"),
                ("T 0", "RPRT 0\n"),
                ("V VFOA", "RPRT 0\n"),
                ("\\get_vfo", "VFOA\n"),
                ("s", "1\nVFOB\n"),
                ("\\set_mode PKTUSB 3000", "RPRT 0\n"),
                ("V VFOB", "RPRT 0\n"),
                ("\\set_mode PKTUSB 3000", "RPRT 0\n"),
                ("V VFOA", "RPRT 0\n"),
                ("T 1", "RPRT 0\n"),
            ] {
                respond(&mut read, &mut write, command, response).await;
            }
        });
        client.connect().await.unwrap();
        assert!(client.set_split(true, Vfo::B).await.is_err());
        assert!(!ready.is_ready());
        client.connect().await.unwrap();
        assert!(ready.is_ready());
        client.set_ptt(Vfo::Current, PttState::On).await.unwrap();
        server.await.unwrap();
    }
}

#[cfg(test)]
mod vfo_restore_tests {
    use super::*;

    const A_FREQUENCY: u64 = 14_074_000;
    const B_FREQUENCY: u64 = 7_074_000;

    #[derive(Clone, Copy, Debug)]
    enum Operation {
        WriteFrequency,
        ReadFrequency,
        WriteMode,
    }

    impl Operation {
        fn command(self) -> String {
            match self {
                Self::WriteFrequency => format!("F {B_FREQUENCY}"),
                Self::ReadFrequency => "f".into(),
                Self::WriteMode => "\\set_mode CW 500".into(),
            }
        }

        async fn run(self, client: &RigctldClient, vfo: Vfo) -> Result<()> {
            match self {
                Self::WriteFrequency => client.set_frequency(vfo, B_FREQUENCY).await,
                Self::ReadFrequency => client.get_frequency(vfo).await.map(|_| ()),
                Self::WriteMode => client.set_mode(vfo, Mode::CW, Some(500)).await,
            }
        }
    }

    // The transcript checks wire order; the stateful replies independently check
    // which VFO the next current-frequency query actually addresses.
    async fn exercise(
        operation: Operation,
        vfo: Vfo,
        failure: Option<&'static str>,
        restore_fails: bool,
    ) {
        let (client, server) = super::split_read_tests::connected_client().await;
        {
            let mut state = client.state.write().await;
            state.last_frequency = A_FREQUENCY;
            state.last_mode = Mode::USB;
        }
        let switches = !matches!(vfo, Vfo::A | Vfo::Current);
        let mut expected = Vec::new();
        if switches {
            expected.push(("V VFOB".to_string(), "RPRT 0".to_string()));
        }
        let reply = failure.map(str::to_owned).unwrap_or_else(|| {
            if matches!(operation, Operation::ReadFrequency) {
                if switches { B_FREQUENCY } else { A_FREQUENCY }.to_string()
            } else {
                "RPRT 0".into()
            }
        });
        let attempts = if reply.starts_with("RPRT -") {
            client.config.retry_count
        } else {
            1
        };
        for _ in 0..attempts {
            expected.push((operation.command(), reply.clone()));
        }
        if switches {
            for _ in 0..if restore_fails {
                client.config.retry_count
            } else {
                1
            } {
                expected.push((
                    "V VFOA".to_string(),
                    if restore_fails { "RPRT -2" } else { "RPRT 0" }.to_string(),
                ));
            }
        }
        expected.push(("f".to_string(), String::new()));
        let server_task = tokio::spawn(async move {
            let (reader, mut writer) = tokio::io::split(server);
            let mut reader = BufReader::new(reader);
            let mut selected_b = false;
            let mut frequencies = [A_FREQUENCY, B_FREQUENCY];
            for (command, mut reply) in expected {
                let mut line = String::new();
                timeout(Duration::from_secs(2), reader.read_line(&mut line))
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(line.trim(), command);
                if command == "V VFOB" && reply == "RPRT 0" {
                    selected_b = true;
                } else if command == "V VFOA" && reply == "RPRT 0" {
                    selected_b = false;
                } else if command.starts_with("F ") && reply == "RPRT 0" {
                    frequencies[usize::from(selected_b)] = B_FREQUENCY;
                }
                if reply.is_empty() || (command == "f" && failure.is_none()) {
                    reply = frequencies[usize::from(selected_b)].to_string();
                }
                writer
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .unwrap();
            }
        });
        let result = operation.run(&client, vfo).await;
        let cached = {
            let state = client.state.read().await;
            (state.last_frequency, state.last_mode)
        };
        let next_frequency = client.get_frequency(Vfo::Current).await;
        server_task.await.unwrap();
        if let Some(failure) = failure {
            let error = result.unwrap_err().to_string();
            if failure == "malformed" {
                assert!(error.contains("Failed to parse frequency"), "{error}");
            } else {
                assert!(
                    error.contains("-1"),
                    "original operation error lost: {error}"
                );
                assert!(
                    !error.contains("-2"),
                    "restore error replaced operation error: {error}"
                );
            }
            assert_eq!(cached, (A_FREQUENCY, Mode::USB));
        } else {
            result.unwrap();
            let frequency = match operation {
                Operation::WriteFrequency => B_FREQUENCY,
                Operation::ReadFrequency if switches => B_FREQUENCY,
                _ => A_FREQUENCY,
            };
            let mode = if matches!(operation, Operation::WriteMode) {
                Mode::CW
            } else {
                Mode::USB
            };
            assert_eq!(cached, (frequency, mode));
        }
        let expected_current = if restore_fails
            || (!switches && matches!(operation, Operation::WriteFrequency) && failure.is_none())
        {
            B_FREQUENCY
        } else {
            A_FREQUENCY
        };
        assert_eq!(next_frequency.unwrap(), expected_current);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn failed_frequency_write_restores_a_before_current_read() {
        exercise(Operation::WriteFrequency, Vfo::B, Some("RPRT -1"), false).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn failed_frequency_read_restores_a() {
        for reply in ["RPRT -1", "malformed"] {
            exercise(Operation::ReadFrequency, Vfo::B, Some(reply), false).await;
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn failed_mode_write_restores_a() {
        exercise(Operation::WriteMode, Vfo::B, Some("RPRT -1"), false).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn operation_error_survives_failed_restore() {
        for operation in [
            Operation::WriteFrequency,
            Operation::ReadFrequency,
            Operation::WriteMode,
        ] {
            exercise(operation, Vfo::B, Some("RPRT -1"), true).await;
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn successful_operations_preserve_vfo_sequences() {
        for operation in [
            Operation::WriteFrequency,
            Operation::ReadFrequency,
            Operation::WriteMode,
        ] {
            for vfo in [Vfo::B, Vfo::A, Vfo::Current] {
                exercise(operation, vfo, None, false).await;
            }
        }
    }
}

#[cfg(test)]
#[path = "rigctld/tests/ptt_refusal_tests.rs"]
mod ptt_refusal_tests;

#[cfg(test)]
#[path = "rigctld/tests/managed_ptt_authority_tests.rs"]
mod managed_ptt_authority_tests;

#[cfg(test)]
#[path = "rigctld/tests/set_frequency_once_tests.rs"]
mod set_frequency_once_tests;

#[cfg(test)]
#[path = "rigctld/tests/vox_data_mode_tests.rs"]
mod vox_data_mode_tests;
