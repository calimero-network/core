//! The WASI side of the world: which interfaces come from wasmtime-wasi
//! and which the engine serves itself over `HostCore`.
//!
//! - wasmtime-wasi: `io/{error, poll, streams}`, `cli/*` (empty environment, empty stdin,
//!   no terminals, stdout and stderr captured into the app log, `exit` traps) and
//!   `filesystem/{types, preopens}` with no preopened directory, so no descriptor ever
//!   exists and nothing reaches the node's file system.
//! - wasmtime-wasi: `sockets/*` with TCP, UDP and name lookups denied (`StoreData::new`), so
//!   creating a socket fails `access-denied` before the host opens one and a lookup fails;
//!   nothing reaches the node's network.
//! - this module: `clocks/wall-clock` and `clocks/monotonic-clock` (fixed per invocation;
//!   a sleep is ready at once and never blocks a node thread), `random/random` and
//!   `random/insecure-seed` (the host core's RNG).
//! - `http/types` and `http/outgoing-handler`: `http.rs`, buffered bodies that never block,
//!   requests sent only from actions, calls, timers and deliveries. wasmtime-wasi-http is not
//!   linked: its body streams can block a node thread past the epoch deadline.
//!
//! `wasi:random/insecure` is never linked, and `prepare` refuses any component importing it.
//!
//! Spec: [Time and randomness](https://calimero-network.github.io/core/protocol/execution/#time-and-randomness).

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::task::Context;
use std::task::Poll;

use bytes::Bytes;
use calimero_app_host::{HostDenied, MAX_LOG_BYTES};
use tokio::io::AsyncWrite;
use wasmtime::component::HasData;
use wasmtime::component::HasSelf;
use wasmtime::component::Linker;
use wasmtime::component::Resource;
use wasmtime::component::ResourceTable;
use wasmtime::Result;
use wasmtime_wasi::cli::IsTerminal;
use wasmtime_wasi::cli::StdoutStream;
use wasmtime_wasi::cli::WasiCli;
use wasmtime_wasi::cli::WasiCliView;
use wasmtime_wasi::filesystem::WasiFilesystem;
use wasmtime_wasi::filesystem::WasiFilesystemView;
use wasmtime_wasi::p2::bindings::clocks::monotonic_clock;
use wasmtime_wasi::p2::bindings::clocks::wall_clock;
use wasmtime_wasi::p2::bindings::random::{insecure_seed, random};
use wasmtime_wasi::p2::bindings::sync as wasi_sync;
use wasmtime_wasi::p2::bindings::{cli, filesystem, sockets};
use wasmtime_wasi::p2::DynPollable;
use wasmtime_wasi::p2::OutputStream;
use wasmtime_wasi::p2::Pollable;
use wasmtime_wasi::p2::StreamResult;
use wasmtime_wasi::sockets::WasiSockets;
use wasmtime_wasi::sockets::WasiSocketsView;

use crate::errors::denied;
use crate::store::StoreData;
use crate::MAX_RANDOM_BYTES_PER_CALL;

/// The most random bytes one call of an attempt (`HostCore::with_attempt`) may draw.
const LIGHT_RANDOM_BYTES: usize = 64 * 1024;

const NANOS_PER_MILLI: u64 = 1_000_000;
const MILLIS_PER_SECOND: u64 = 1_000;
/// The clocks report this resolution; they never tick inside an invocation.
const CLOCK_RESOLUTION_NS: u64 = 1_000_000;
/// The most bytes one stdout or stderr write may hand over; later bytes are dropped once
/// the run's log is full, never refused (a full log must not fail the app).
const LOG_WRITE_PERMIT: usize = 64 * 1024;

/// Links every WASI interface the world imports, plus the stubs that refuse
/// (`calimero_app_wit::stubbed_imports`).
pub(crate) fn add_to_linker(linker: &mut Linker<StoreData>) -> Result<()> {
    let l = linker;
    wasi_sync::io::error::add_to_linker::<StoreData, HasTable>(l, |d| &mut d.table)?;
    wasi_sync::io::poll::add_to_linker::<StoreData, HasTable>(l, |d| &mut d.table)?;
    wasi_sync::io::streams::add_to_linker::<StoreData, HasTable>(l, |d| &mut d.table)?;

    wall_clock::add_to_linker::<StoreData, HasSelf<StoreData>>(l, |d| d)?;
    monotonic_clock::add_to_linker::<StoreData, HasSelf<StoreData>>(l, |d| d)?;
    random::add_to_linker::<StoreData, HasSelf<StoreData>>(l, |d| d)?;
    insecure_seed::add_to_linker::<StoreData, HasSelf<StoreData>>(l, |d| d)?;

    cli::environment::add_to_linker::<StoreData, WasiCli>(l, StoreData::cli)?;
    cli::stdout::add_to_linker::<StoreData, WasiCli>(l, StoreData::cli)?;
    cli::stderr::add_to_linker::<StoreData, WasiCli>(l, StoreData::cli)?;
    cli::stdin::add_to_linker::<StoreData, WasiCli>(l, StoreData::cli)?;
    cli::exit::add_to_linker::<StoreData, WasiCli>(l, StoreData::cli)?;
    cli::terminal_input::add_to_linker::<StoreData, WasiCli>(l, StoreData::cli)?;
    cli::terminal_output::add_to_linker::<StoreData, WasiCli>(l, StoreData::cli)?;
    cli::terminal_stdin::add_to_linker::<StoreData, WasiCli>(l, StoreData::cli)?;
    cli::terminal_stdout::add_to_linker::<StoreData, WasiCli>(l, StoreData::cli)?;
    cli::terminal_stderr::add_to_linker::<StoreData, WasiCli>(l, StoreData::cli)?;
    wasi_sync::filesystem::types::add_to_linker::<StoreData, WasiFilesystem>(
        l,
        StoreData::filesystem,
    )?;
    filesystem::preopens::add_to_linker::<StoreData, WasiFilesystem>(l, StoreData::filesystem)?;
    sockets::network::add_to_linker::<StoreData, WasiSockets>(
        l,
        &sockets::network::LinkOptions::default(),
        StoreData::sockets,
    )?;
    sockets::instance_network::add_to_linker::<StoreData, WasiSockets>(l, StoreData::sockets)?;
    sockets::tcp_create_socket::add_to_linker::<StoreData, WasiSockets>(l, StoreData::sockets)?;
    wasi_sync::sockets::tcp::add_to_linker::<StoreData, WasiSockets>(l, StoreData::sockets)?;
    wasi_sync::sockets::udp::add_to_linker::<StoreData, WasiSockets>(l, StoreData::sockets)?;
    wasi_sync::sockets::udp_create_socket::add_to_linker::<StoreData, WasiSockets>(
        l,
        StoreData::sockets,
    )?;
    wasi_sync::sockets::ip_name_lookup::add_to_linker::<StoreData, WasiSockets>(
        l,
        StoreData::sockets,
    )?;

    Ok(())
}

struct HasTable;

impl HasData for HasTable {
    type Data<'a> = &'a mut ResourceTable;
}

// --- clocks and randomness -------------------------------------------------------------

impl wall_clock::Host for StoreData {
    fn now(&mut self) -> Result<wall_clock::Datetime> {
        let ms = self.host.wall_ms();
        Ok(wall_clock::Datetime {
            seconds: ms / MILLIS_PER_SECOND,
            // Below 1,000,000,000, so it fits a u32.
            nanoseconds: u32::try_from((ms % MILLIS_PER_SECOND) * NANOS_PER_MILLI)
                .unwrap_or(u32::MAX),
        })
    }

    fn resolution(&mut self) -> Result<wall_clock::Datetime> {
        Ok(wall_clock::Datetime {
            seconds: 0,
            nanoseconds: u32::try_from(CLOCK_RESOLUTION_NS).unwrap_or(u32::MAX),
        })
    }
}

/// A pollable that is ready at once. Nothing a guest waits on ever blocks: the monotonic
/// clock never moves inside an invocation (a sleep ends immediately) and every `wasi:http`
/// value is complete when it is handed over, so no guest holds a node thread.
struct Ready;

#[async_trait::async_trait]
impl Pollable for Ready {
    async fn ready(&mut self) {}
}

impl StoreData {
    /// A new pollable that is ready at once.
    pub(crate) fn ready_pollable(&mut self) -> Result<Resource<DynPollable>> {
        // The guest waits on it through the runtime, as a blocking stream call does.
        self.host.begin_heavy_call().map_err(denied)?;
        let ready = self.table.push(Ready)?;
        wasmtime_wasi::p2::subscribe(&mut self.table, ready)
    }
}

impl monotonic_clock::Host for StoreData {
    fn now(&mut self) -> Result<u64> {
        Ok(self.host.monotonic_ns())
    }

    fn resolution(&mut self) -> Result<u64> {
        Ok(CLOCK_RESOLUTION_NS)
    }

    fn subscribe_instant(&mut self, _when: u64) -> Result<Resource<DynPollable>> {
        self.ready_pollable()
    }

    fn subscribe_duration(&mut self, _duration: u64) -> Result<Resource<DynPollable>> {
        self.ready_pollable()
    }
}

impl random::Host for StoreData {
    fn get_random_bytes(&mut self, len: u64) -> Result<Vec<u8>> {
        let len = usize::try_from(len)
            .ok()
            .filter(|len| *len <= MAX_RANDOM_BYTES_PER_CALL)
            .ok_or_else(|| denied(HostDenied("random request over the per-call limit".into())))?;
        if len > LIGHT_RANDOM_BYTES {
            self.host.begin_heavy_call().map_err(denied)?;
        }
        let mut buf = vec![0; len];
        self.host.random_fill(&mut buf);
        Ok(buf)
    }

    fn get_random_u64(&mut self) -> Result<u64> {
        let mut buf = [0; 8];
        self.host.random_fill(&mut buf);
        Ok(u64::from_le_bytes(buf))
    }
}

impl insecure_seed::Host for StoreData {
    // Drawn from the seeded stream, never the OS, so a rerun hashes and iterates alike.
    fn insecure_seed(&mut self) -> Result<(u64, u64)> {
        let mut buf = [0; 16];
        self.host.random_fill(&mut buf);
        let (a, b) = buf.split_at(8);
        Ok((
            u64::from_le_bytes(a.try_into()?),
            u64::from_le_bytes(b.try_into()?),
        ))
    }
}

// --- stdout and stderr into the owner-only app log -------------------------------------

/// Bytes written to stdout and stderr, split into lines. Bounded: once the run has
/// written more than `MAX_LOG_BYTES`, later bytes are dropped (the host core then caps
/// the log and adds its marker).
#[derive(Default)]
pub(crate) struct LogBuffer {
    /// Complete lines, in the order they were ended.
    lines: Vec<String>,
    /// The unterminated tail of stdout and of stderr.
    partial: [Vec<u8>; 2],
    /// Bytes accepted so far, up to just over `MAX_LOG_BYTES`.
    taken: usize,
}

/// The index of stdout and of stderr in [`LogBuffer::partial`].
const STDOUT: usize = 0;
const STDERR: usize = 1;

impl LogBuffer {
    fn write(&mut self, stream: usize, bytes: &[u8]) {
        let room = (MAX_LOG_BYTES + 1).saturating_sub(self.taken);
        let bytes = &bytes[..bytes.len().min(room)];
        self.taken += bytes.len();
        let mut rest = bytes;
        while let Some(end) = rest.iter().position(|b| *b == b'\n') {
            let partial = &mut self.partial[stream];
            partial.extend_from_slice(&rest[..end]);
            self.lines
                .push(String::from_utf8_lossy(&std::mem::take(partial)).into_owned());
            rest = &rest[end + 1..];
        }
        self.partial[stream].extend_from_slice(rest);
    }

    /// Every line written, unterminated ones last.
    fn drain(&mut self) -> Vec<String> {
        let mut lines = std::mem::take(&mut self.lines);
        for partial in &mut self.partial {
            if !partial.is_empty() {
                lines.push(String::from_utf8_lossy(&std::mem::take(partial)).into_owned());
            }
        }
        lines
    }
}

/// The log buffer one run's stdout and stderr share.
pub(crate) type SharedLog = Arc<Mutex<LogBuffer>>;

/// Every line `log` holds, unterminated ones last; the buffer is left empty.
pub(crate) fn drain(log: &SharedLog) -> Vec<String> {
    log.lock().unwrap_or_else(PoisonError::into_inner).drain()
}

/// stdout or stderr of one invocation.
#[derive(Clone)]
pub(crate) struct LogPipe {
    log: SharedLog,
    stream: usize,
}

impl LogPipe {
    pub(crate) fn stdout(log: &SharedLog) -> Self {
        Self {
            log: Arc::clone(log),
            stream: STDOUT,
        }
    }

    pub(crate) fn stderr(log: &SharedLog) -> Self {
        Self {
            log: Arc::clone(log),
            stream: STDERR,
        }
    }

    fn append(&self, bytes: &[u8]) {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .write(self.stream, bytes);
    }
}

impl IsTerminal for LogPipe {
    fn is_terminal(&self) -> bool {
        false
    }
}

impl StdoutStream for LogPipe {
    fn p2_stream(&self) -> Box<dyn OutputStream> {
        Box::new(self.clone())
    }

    fn async_stream(&self) -> Box<dyn AsyncWrite + Send + Sync> {
        Box::new(self.clone())
    }
}

#[async_trait::async_trait]
impl OutputStream for LogPipe {
    fn write(&mut self, bytes: Bytes) -> StreamResult<()> {
        self.append(&bytes);
        Ok(())
    }

    fn flush(&mut self) -> StreamResult<()> {
        Ok(())
    }

    fn check_write(&mut self) -> StreamResult<usize> {
        Ok(LOG_WRITE_PERMIT)
    }
}

#[async_trait::async_trait]
impl Pollable for LogPipe {
    async fn ready(&mut self) {}
}

impl AsyncWrite for LogPipe {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.append(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}
