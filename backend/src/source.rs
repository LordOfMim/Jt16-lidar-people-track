use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context;
use tracing::{debug, error, info, warn};

use crate::app::{now_ms, AppState};
use crate::config::SourceKind;
use crate::geometry::LidarPoint;
use crate::jt16::{scan_raw_point_packets, FrameAssembler};
use crate::recording;

/// Upper bound on points buffered for a single live frame. If processing ever
/// stalls, older points within the frame are discarded so the live view always
/// reflects the newest data.
const MAX_PENDING_POINTS: usize = 50_000;

/// Reconnect rather than spin when the lidar stops streaming.
const SERIAL_STARVATION_TIMEOUT: Duration = Duration::from_secs(5);

pub fn start_source(state: AppState) -> anyhow::Result<()> {
    let cfg = state.config.read().expect("config lock").clone();

    match cfg.source.kind {
        SourceKind::Replay => {
            let path = cfg
                .source
                .path
                .clone()
                .context("source.path is required for replay mode")?;
            let speed = cfg.source.speed.max(0.001);
            let loop_replay = cfg.source.loop_replay;
            let min_distance_m = cfg.sensor.min_distance_m;
            let frame_ms = cfg.sensor.frame_ms;
            let generation = state.begin_source();
            thread::spawn(move || {
                if let Err(err) = replay_loop(
                    &state,
                    generation,
                    Path::new(&path),
                    speed,
                    loop_replay,
                    min_distance_m,
                    frame_ms,
                ) {
                    error!(?err, "replay source failed");
                    state.mark_source_error_if_current(generation, err.to_string());
                }
            });
        }
        SourceKind::Serial => {
            let port = cfg.source.serial_port.clone();
            let baud = cfg.source.baud;
            let min_distance_m = cfg.sensor.min_distance_m;
            let frame_ms = cfg.sensor.frame_ms;
            let generation = state.begin_source();
            thread::spawn(move || {
                if let Err(err) = serial_loop(&state, generation, &port, baud, min_distance_m, frame_ms) {
                    error!(?err, "serial source failed");
                    state.mark_source_error_if_current(generation, err.to_string());
                }
            });
        }
    }

    Ok(())
}

fn replay_loop(
    state: &AppState,
    generation: u64,
    path: &Path,
    speed: f64,
    loop_replay: bool,
    min_distance_m: f32,
    frame_ms: u64,
) -> anyhow::Result<()> {
    state.set_mode_if_current(generation, "replay");
    let packets = recording::load_recording(path)?;
    info!(packets = packets.len(), path = %path.display(), "loaded replay recording");

    loop {
        if !state.source_is_current(generation) {
            return Ok(());
        }

        let first_t = packets.first().map(|p| p.t).unwrap_or_default();
        let mut previous_t = first_t;
        let mut idx = 0;
        let mut frame_start_t = first_t;
        let fallback_seconds = fallback_flush_interval(frame_ms).as_secs_f64();
        let mut assembler = FrameAssembler::new();

        while idx < packets.len() {
            if !state.source_is_current(generation) {
                return Ok(());
            }
            if state.replay_should_stop() {
                state.mark_source_done_if_current(generation);
                return Ok(());
            }

            while state.replay_is_paused() {
                thread::sleep(Duration::from_millis(50));
                if !state.source_is_current(generation) {
                    return Ok(());
                }
                if state.replay_should_stop() {
                    state.mark_source_done_if_current(generation);
                    return Ok(());
                }
            }

            if let Some(seek_to_s) = state.take_replay_seek() {
                let target_t = first_t + seek_to_s;
                idx = packets
                    .iter()
                    .position(|packet| packet.t >= target_t)
                    .unwrap_or_else(|| packets.len().saturating_sub(1));
                previous_t = packets[idx].t;
                frame_start_t = packets[idx].t;
                assembler.clear();
            }

            let record = &packets[idx];
            let delay = (record.t - previous_t).max(0.0) / speed;
            previous_t = record.t;
            if delay > 0.0 {
                thread::sleep(Duration::from_secs_f64(delay));
            }

            state.record_packet(&record.packet);
            if let Some(frame) = assembler.push(&record.packet, min_distance_m) {
                state.ingest_points(frame.points, frame.packet_count, now_ms());
                frame_start_t = record.t;
            } else if record.t - frame_start_t >= fallback_seconds && !assembler.is_empty() {
                let frame = assembler.take_frame();
                state.ingest_points(frame.points, frame.packet_count, now_ms());
                frame_start_t = record.t;
            }
            idx += 1;
        }

        if !assembler.is_empty() {
            let frame = assembler.take_frame();
            state.ingest_points(frame.points, frame.packet_count, now_ms());
        }

        if !loop_replay {
            state.mark_source_done_if_current(generation);
            break;
        }
    }

    Ok(())
}

/// Hand-off cell between the serial reader and the processing thread. It holds
/// at most one frame: publishing a new frame before the previous one was
/// consumed replaces it, so live mode always processes the newest scan and a
/// slow tracking pipeline can never make the serial port back up.
#[derive(Default)]
struct FrameSlot {
    state: Mutex<FrameSlotState>,
    ready: Condvar,
}

#[derive(Default)]
struct FrameSlotState {
    frame: Option<Frame>,
    closed: bool,
}

struct Frame {
    points: Vec<LidarPoint>,
    packet_count: u64,
    at_ms: u64,
}

impl FrameSlot {
    fn publish(&self, frame: Frame) {
        {
            let mut guard = self.state.lock().expect("frame slot lock");
            if guard.frame.is_some() {
                debug!("processing behind live input, dropping stale frame");
            }
            guard.frame = Some(frame);
        }
        self.ready.notify_one();
    }

    fn close(&self) {
        self.state.lock().expect("frame slot lock").closed = true;
        self.ready.notify_all();
    }

    /// Blocks until a frame is available or the slot is closed.
    fn take(&self) -> Option<Frame> {
        let mut guard = self.state.lock().expect("frame slot lock");
        loop {
            if let Some(frame) = guard.frame.take() {
                return Some(frame);
            }
            if guard.closed {
                return None;
            }
            guard = self
                .ready
                .wait_timeout(guard, Duration::from_millis(200))
                .expect("frame slot lock")
                .0;
        }
    }
}

fn serial_loop(
    state: &AppState,
    generation: u64,
    port: &str,
    baud: u32,
    min_distance_m: f32,
    frame_ms: u64,
) -> anyhow::Result<()> {
    state.set_mode_if_current(generation, "serial");

    let slot = Arc::new(FrameSlot::default());
    let processor = {
        let state = state.clone();
        let slot = Arc::clone(&slot);
        thread::spawn(move || {
            while let Some(frame) = slot.take() {
                if !state.source_is_current(generation) {
                    return;
                }
                state.ingest_points(frame.points, frame.packet_count, frame.at_ms);
            }
        })
    };

    let result = serial_reconnect_loop(state, generation, port, baud, min_distance_m, frame_ms, &slot);
    slot.close();
    let _ = processor.join();
    result
}

/// Keeps live mode running across unplugs, USB hiccups, and slow lidar boot:
/// open the port, stream until something goes wrong, then reopen with backoff.
fn serial_reconnect_loop(
    state: &AppState,
    generation: u64,
    port: &str,
    baud: u32,
    min_distance_m: f32,
    frame_ms: u64,
    slot: &FrameSlot,
) -> anyhow::Result<()> {
    let mut backoff = Duration::from_millis(250);

    loop {
        if !state.source_is_current(generation) {
            return Ok(());
        }

        let serial = match serialport::new(port, baud)
            .timeout(Duration::from_millis(50))
            .open()
            .with_context(|| format!("opening serial port {port}"))
        {
            Ok(serial) => serial,
            Err(err) => {
                warn!(%err, port, "serial open failed, retrying");
                state.set_source_note_if_current(generation, Some(format!("{err:#}, retrying")));
                sleep_while_current(state, generation, backoff);
                backoff = (backoff * 2).min(Duration::from_secs(5));
                continue;
            }
        };

        info!(port, baud, "serial port open");
        state.set_source_note_if_current(generation, None);
        backoff = Duration::from_millis(250);

        match read_serial_stream(state, generation, serial, min_distance_m, frame_ms, slot) {
            Ok(()) => return Ok(()),
            Err(err) => {
                warn!(%err, port, "serial stream interrupted, reconnecting");
                state.set_source_note_if_current(
                    generation,
                    Some(format!("serial stream interrupted ({err:#}), reconnecting")),
                );
                sleep_while_current(state, generation, Duration::from_millis(500));
            }
        }
    }
}

/// Reads and frames packets until the source is restarted (Ok) or the stream
/// fails and needs a reconnect (Err). This thread only reads, scans, and
/// parses; tracking runs on the processing thread so the port stays drained.
fn read_serial_stream(
    state: &AppState,
    generation: u64,
    mut serial: Box<dyn serialport::SerialPort>,
    min_distance_m: f32,
    frame_ms: u64,
    slot: &FrameSlot,
) -> anyhow::Result<()> {
    let mut raw = [0_u8; 65_536];
    let mut buf = Vec::new();
    let mut assembler = FrameAssembler::new();
    // Frames are cut on full rotations; the timer only flushes if azimuth
    // wrap detection ever stalls, so the UI cannot go fully dark.
    let fallback_flush = fallback_flush_interval(frame_ms);
    let mut last_flush = Instant::now();
    let mut last_data = Instant::now();

    loop {
        if !state.source_is_current(generation) {
            return Ok(());
        }

        match serial.read(&mut raw) {
            Ok(n) if n > 0 => {
                last_data = Instant::now();
                buf.extend_from_slice(&raw[..n]);
                for packet in scan_raw_point_packets(&mut buf) {
                    state.record_packet(&packet);
                    if let Some(frame) = assembler.push(&packet, min_distance_m) {
                        slot.publish(Frame {
                            points: frame.points,
                            packet_count: frame.packet_count,
                            at_ms: now_ms(),
                        });
                        last_flush = Instant::now();
                    }
                }
                assembler.enforce_point_cap(MAX_PENDING_POINTS);
            }
            Ok(_) => {
                if last_data.elapsed() >= SERIAL_STARVATION_TIMEOUT {
                    anyhow::bail!("no serial data for {}s", SERIAL_STARVATION_TIMEOUT.as_secs());
                }
                // A zero-length read returns immediately (e.g. USB EOF); avoid
                // spinning at 100% CPU until the starvation timeout trips.
                thread::sleep(Duration::from_millis(10));
            }
            Err(err) if err.kind() == std::io::ErrorKind::TimedOut => {
                if last_data.elapsed() >= SERIAL_STARVATION_TIMEOUT {
                    anyhow::bail!("no serial data for {}s", SERIAL_STARVATION_TIMEOUT.as_secs());
                }
            }
            Err(err) => return Err(err.into()),
        }

        if last_flush.elapsed() >= fallback_flush && !assembler.is_empty() {
            let frame = assembler.take_frame();
            slot.publish(Frame {
                points: frame.points,
                packet_count: frame.packet_count,
                at_ms: now_ms(),
            });
            last_flush = Instant::now();
        }
    }
}

/// Safety-net flush interval for when no rotation boundary is detected.
/// Generous on purpose: a full sweep must fit inside it even for slow spin
/// rates, otherwise frames would be cut mid-rotation again.
fn fallback_flush_interval(frame_ms: u64) -> Duration {
    Duration::from_millis((frame_ms.max(1) * 4).max(1_000))
}

fn sleep_while_current(state: &AppState, generation: u64, duration: Duration) {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        if !state.source_is_current(generation) {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
}
