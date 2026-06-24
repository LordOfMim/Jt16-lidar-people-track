use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::config::AppConfig;
use crate::counter::{CountEvent, CounterEngine};
use crate::geometry::LidarPoint;
use crate::mask::BackgroundMask;
use crate::recording::{PacketRecorder, RecordingStatus};
use crate::tracker::{Track, Tracker, TrackingDiagnostics};

#[derive(Clone)]
pub struct AppState {
    pub config_path: PathBuf,
    count_state_path: PathBuf,
    event_log_path: PathBuf,
    daily_archive_path: PathBuf,
    pub config: Arc<RwLock<AppConfig>>,
    runtime: Arc<RwLock<RuntimeSnapshot>>,
    accounting: Arc<Mutex<Accounting>>,
    upload: Arc<RwLock<UploadInfo>>,
    latest_mask_source_points: Arc<RwLock<Vec<LidarPoint>>>,
    source_generation: Arc<AtomicU64>,
    recorder: Arc<Mutex<Option<PacketRecorder>>>,
    engine: Arc<Mutex<ProcessingEngine>>,
    playback: Arc<Mutex<PlaybackControl>>,
}

/// Entry/exit tallies. `daily_*` reset at local midnight; `interval_*` reset
/// after a successful upload. All persisted alongside the occupancy count so a
/// restart never loses or re-sends counts.
#[derive(Debug, Clone, Default)]
struct Accounting {
    daily_entries: u64,
    daily_exits: u64,
    interval_entries: u64,
    interval_exits: u64,
    /// Local date (YYYY-MM-DD) the daily tallies belong to.
    day: String,
}

#[derive(Debug, Clone, Default)]
struct UploadInfo {
    last_upload_ms: u64,
    last_upload_ok: bool,
}

/// Lightweight summary for the production dashboard (`GET /api/counts`) — avoids
/// shipping the full point cloud just to render the headline numbers.
#[derive(Debug, Clone, Serialize)]
pub struct CountsSummary {
    pub occupancy: i32,
    pub entries_today: u64,
    pub exits_today: u64,
    pub last_upload_ms: u64,
    pub last_upload_ok: bool,
    pub reporting_enabled: bool,
    pub source_mode: String,
    pub source_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeSnapshot {
    pub mode: String,
    pub points: Vec<LidarPoint>,
    pub tracks: Vec<Track>,
    pub events: Vec<CountEvent>,
    pub count_events_total: u64,
    pub occupancy_count: i32,
    pub packets: u64,
    pub decoded_points: u64,
    pub last_update_ms: u64,
    pub source_done: bool,
    pub source_error: Option<String>,
    pub replay_paused: bool,
    pub recording_active: bool,
    pub recording_path: Option<String>,
    pub recorded_packets: u64,
    pub recording_error: Option<String>,
    pub tracking_diagnostics: TrackingDiagnostics,
}

pub struct ProcessingEngine {
    mask: BackgroundMask,
    tracker: Tracker,
    counter: CounterEngine,
}

#[derive(Debug, Default)]
pub struct PlaybackControl {
    paused: bool,
    stop_requested: bool,
    seek_to_s: Option<f64>,
}

impl AppState {
    pub fn new(config: AppConfig, config_path: PathBuf) -> Self {
        Self::with_count_state_path(config, config_path, PathBuf::from("state/count_state.json"))
    }

    pub(crate) fn with_count_state_path(config: AppConfig, config_path: PathBuf, count_state_path: PathBuf) -> Self {
        let persisted = load_count_state_full(&count_state_path).unwrap_or_default();
        let initial_count = persisted.occupancy_count;
        let accounting = Accounting {
            daily_entries: persisted.daily_entries,
            daily_exits: persisted.daily_exits,
            interval_entries: persisted.interval_entries,
            interval_exits: persisted.interval_exits,
            day: persisted.day,
        };
        let daily_archive_path = count_state_path
            .parent()
            .map(|parent| parent.join("daily_counts.jsonl"))
            .unwrap_or_else(|| PathBuf::from("daily_counts.jsonl"));
        let event_log_path = count_state_path.with_extension("events.jsonl");
        let initial_event_count = load_count_events(&event_log_path)
            .map(|events| events.len() as u64)
            .unwrap_or(0);
        let mask = BackgroundMask::new(
            config.mask.enabled,
            config.mask.cell_size_m,
            config.mask.tolerance_m,
            config.mask.cells.clone(),
        );
        let tracker = Tracker::new(config.tracking.clone());
        let counter = CounterEngine::new(
            config.zones.clone(),
            config.counters.clone(),
            initial_count,
            config.tracking.sequence_timeout_ms,
            config.tracking.counter_debounce_ms,
        );

        Self {
            config_path,
            count_state_path,
            event_log_path,
            daily_archive_path,
            config: Arc::new(RwLock::new(config)),
            accounting: Arc::new(Mutex::new(accounting)),
            upload: Arc::new(RwLock::new(UploadInfo::default())),
            latest_mask_source_points: Arc::new(RwLock::new(Vec::new())),
            source_generation: Arc::new(AtomicU64::new(0)),
            recorder: Arc::new(Mutex::new(None)),
            runtime: Arc::new(RwLock::new(RuntimeSnapshot {
                mode: "idle".to_string(),
                points: Vec::new(),
                tracks: Vec::new(),
                events: Vec::new(),
                count_events_total: initial_event_count,
                occupancy_count: initial_count,
                packets: 0,
                decoded_points: 0,
                last_update_ms: 0,
                source_done: false,
                source_error: None,
                replay_paused: false,
                recording_active: false,
                recording_path: None,
                recorded_packets: 0,
                recording_error: None,
                tracking_diagnostics: TrackingDiagnostics::default(),
            })),
            engine: Arc::new(Mutex::new(ProcessingEngine {
                mask,
                tracker,
                counter,
            })),
            playback: Arc::new(Mutex::new(PlaybackControl::default())),
        }
    }

    pub fn snapshot(&self) -> RuntimeSnapshot {
        self.runtime.read().expect("runtime lock").clone()
    }

    pub fn set_mode(&self, mode: impl Into<String>) {
        self.runtime.write().expect("runtime lock").mode = mode.into();
    }

    pub fn mark_source_done(&self) {
        self.runtime.write().expect("runtime lock").source_done = true;
    }

    pub fn begin_source(&self) -> u64 {
        let generation = self.source_generation.fetch_add(1, Ordering::SeqCst) + 1;
        {
            let mut playback = self.playback.lock().expect("playback lock");
            playback.paused = false;
            playback.stop_requested = false;
            playback.seek_to_s = None;
        }
        *self.latest_mask_source_points.write().expect("mask source lock") = Vec::new();

        let mut runtime = self.runtime.write().expect("runtime lock");
        runtime.mode = "starting".to_string();
        runtime.points.clear();
        runtime.tracks.clear();
        runtime.events.clear();
        runtime.packets = 0;
        runtime.decoded_points = 0;
        runtime.last_update_ms = 0;
        runtime.source_done = false;
        runtime.source_error = None;
        runtime.replay_paused = false;
        runtime.tracking_diagnostics = TrackingDiagnostics::default();
        generation
    }

    pub fn source_is_current(&self, generation: u64) -> bool {
        self.source_generation.load(Ordering::SeqCst) == generation
    }

    pub fn set_mode_if_current(&self, generation: u64, mode: impl Into<String>) {
        if self.source_is_current(generation) {
            self.set_mode(mode);
        }
    }

    pub fn mark_source_done_if_current(&self, generation: u64) {
        if self.source_is_current(generation) {
            self.mark_source_done();
        }
    }

    pub fn mark_source_error_if_current(&self, generation: u64, error: impl Into<String>) {
        if self.source_is_current(generation) {
            let mut runtime = self.runtime.write().expect("runtime lock");
            runtime.source_done = true;
            runtime.source_error = Some(error.into());
        }
    }

    /// Transient source status (e.g. serial reconnecting) that does not end the
    /// source: shown like an error in the UI but cleared on recovery.
    pub fn set_source_note_if_current(&self, generation: u64, note: Option<String>) {
        if self.source_is_current(generation) {
            self.runtime.write().expect("runtime lock").source_error = note;
        }
    }

    pub fn ingest_points(&self, points: Vec<LidarPoint>, packet_count: u64, now_ms: u64) {
        // Clone only the sensor section: the full config carries the room
        // snapshot and mask cells, which is far too heavy to copy per frame.
        let sensor = self.config.read().expect("config lock").sensor.clone();
        let decoded_point_count = points.len() as u64;
        let filtered: Vec<LidarPoint> = points
            .into_iter()
            .filter(|point| {
                point.distance_m >= sensor.min_distance_m
                    && point.distance_m <= sensor.max_distance_m
                    && point.z >= sensor.min_z_m
                    && point.z <= sensor.max_z_m
            })
            .collect();

        *self.latest_mask_source_points.write().expect("mask source lock") = filtered.clone();

        let mut engine = self.engine.lock().expect("engine lock");
        let foreground = engine.mask.filter(&filtered);
        let mut tracks = engine.tracker.update(&foreground, now_ms);
        let tracking_diagnostics = engine.tracker.diagnostics();
        let events = engine.counter.update_tracks(&mut tracks, now_ms);
        let count_changed = !events.is_empty();
        let occupancy_count = engine.counter.count();
        drop(engine);

        if count_changed {
            // Real counter events are entries (delta > 0) or exits (delta < 0).
            // Accumulate both the daily tallies and the per-upload-interval
            // deltas; manual count overrides are excluded (they don't pass here).
            let mut acc = self.accounting.lock().expect("accounting lock");
            for event in &events {
                if event.delta > 0 {
                    let n = event.delta as u64;
                    acc.daily_entries += n;
                    acc.interval_entries += n;
                } else if event.delta < 0 {
                    let n = event.delta.unsigned_abs() as u64;
                    acc.daily_exits += n;
                    acc.interval_exits += n;
                }
            }
            drop(acc);

            let appended_events = self.append_count_events(&events);
            if appended_events > 0 {
                self.increment_count_events_total(appended_events as u64);
            }
        }

        let mut runtime = self.runtime.write().expect("runtime lock");
        runtime.points = foreground;
        runtime.tracks = tracks;
        runtime.tracking_diagnostics = tracking_diagnostics;
        runtime.events.extend(events);
        if runtime.events.len() > 100 {
            let trim = runtime.events.len() - 100;
            runtime.events.drain(..trim);
        }
        runtime.occupancy_count = occupancy_count;
        runtime.packets += packet_count;
        runtime.decoded_points += decoded_point_count;
        runtime.last_update_ms = now_ms;
        drop(runtime);

        if count_changed {
            self.persist_state(occupancy_count);
        }
    }

    pub fn replace_config(&self, config: AppConfig) -> anyhow::Result<()> {
        config.validate()?;
        config.save(&self.config_path)?;

        let mut cfg_guard = self.config.write().expect("config lock");
        *cfg_guard = config.clone();
        drop(cfg_guard);

        let mut engine = self.engine.lock().expect("engine lock");
        engine.mask = BackgroundMask::new(
            config.mask.enabled,
            config.mask.cell_size_m,
            config.mask.tolerance_m,
            config.mask.cells.clone(),
        );
        engine.tracker = Tracker::new(config.tracking.clone());
        engine.counter = CounterEngine::new(
            config.zones.clone(),
            config.counters.clone(),
            self.snapshot().occupancy_count,
            config.tracking.sequence_timeout_ms,
            config.tracking.counter_debounce_ms,
        );
        Ok(())
    }

    pub fn capture_mask_from_current_frame(&self) -> anyhow::Result<usize> {
        let points = self.latest_mask_source_points.read().expect("mask source lock").clone();
        if points.is_empty() {
            anyhow::bail!("no sensor points available to capture a mask");
        }
        let mut cfg = self.config.read().expect("config lock").clone();
        cfg.mask.cells = BackgroundMask::capture(&points, cfg.mask.cell_size_m);
        cfg.mask.enabled = true;
        let cell_count = cfg.mask.cells.len();
        self.replace_config(cfg)?;
        Ok(cell_count)
    }

    pub fn clear_mask(&self) -> anyhow::Result<()> {
        let mut cfg = self.config.read().expect("config lock").clone();
        cfg.mask.cells.clear();
        cfg.mask.enabled = false;
        self.replace_config(cfg)
    }

    pub fn capture_room_snapshot_from_current_frame(&self) -> anyhow::Result<usize> {
        let points = self.latest_mask_source_points.read().expect("mask source lock").clone();
        if points.is_empty() {
            anyhow::bail!("no sensor points available to capture a room snapshot");
        }
        let mut cfg = self.config.read().expect("config lock").clone();
        cfg.calibration.room_snapshot = points;
        let point_count = cfg.calibration.room_snapshot.len();
        self.replace_config(cfg)?;
        Ok(point_count)
    }

    pub fn clear_room_snapshot(&self) -> anyhow::Result<()> {
        let mut cfg = self.config.read().expect("config lock").clone();
        cfg.calibration.room_snapshot.clear();
        self.replace_config(cfg)
    }

    pub fn set_count(&self, count: i32) {
        let count = count.max(0);
        let previous_count = {
            let mut engine = self.engine.lock().expect("engine lock");
            let previous_count = engine.counter.count();
            engine.counter.set_count(count);
            previous_count
        };
        let event = CountEvent {
            track_id: 0,
            counter_id: "manual_set".to_string(),
            delta: count - previous_count,
            count_after: count,
            at_ms: now_ms(),
            source: "manual".to_string(),
        };
        let appended_events = self.append_count_events(std::slice::from_ref(&event));

        let mut runtime = self.runtime.write().expect("runtime lock");
        runtime.occupancy_count = count;
        runtime.events.push(event);
        if appended_events > 0 {
            runtime.count_events_total += appended_events as u64;
        }
        if runtime.events.len() > 100 {
            let trim = runtime.events.len() - 100;
            runtime.events.drain(..trim);
        }
        drop(runtime);
        self.persist_state(count);
    }

    pub fn event_log(&self) -> anyhow::Result<Vec<CountEvent>> {
        load_count_events(&self.event_log_path)
    }

    pub fn clear_event_log(&self) -> anyhow::Result<()> {
        match fs::remove_file(&self.event_log_path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        let mut runtime = self.runtime.write().expect("runtime lock");
        runtime.events.clear();
        runtime.count_events_total = 0;
        Ok(())
    }

    pub fn start_recording(&self, path: PathBuf) -> anyhow::Result<RecordingStatus> {
        if path.as_os_str().is_empty() {
            anyhow::bail!("recording path must not be empty");
        }

        {
            let guard = self.recorder.lock().expect("recorder lock");
            if guard.is_some() {
                anyhow::bail!("a recording is already active");
            }
        }

        let recorder = PacketRecorder::create(path)?;
        let status = recorder.status();

        {
            let mut guard = self.recorder.lock().expect("recorder lock");
            *guard = Some(recorder);
        }

        let mut runtime = self.runtime.write().expect("runtime lock");
        runtime.recording_active = true;
        runtime.recording_path = Some(status.path.clone());
        runtime.recorded_packets = 0;
        runtime.recording_error = None;
        Ok(status)
    }

    pub fn stop_recording(&self) -> anyhow::Result<Option<RecordingStatus>> {
        let recorder = self.recorder.lock().expect("recorder lock").take();
        let status = match recorder {
            Some(recorder) => match recorder.finish() {
                Ok(status) => Some(status),
                Err(err) => {
                    let message = format!("failed to finish recording: {err}");
                    let mut runtime = self.runtime.write().expect("runtime lock");
                    runtime.recording_active = false;
                    runtime.recording_error = Some(message);
                    return Err(err);
                }
            },
            None => None,
        };

        let mut runtime = self.runtime.write().expect("runtime lock");
        runtime.recording_active = false;
        runtime.recording_error = None;
        if let Some(status) = &status {
            runtime.recording_path = Some(status.path.clone());
            runtime.recorded_packets = status.packets;
        }
        Ok(status)
    }

    pub fn record_packet(&self, packet: &[u8]) {
        let result = {
            let mut guard = self.recorder.lock().expect("recorder lock");
            let Some(recorder) = guard.as_mut() else {
                return;
            };
            match recorder.write_packet(packet) {
                Ok(()) => {
                    let status = recorder.status();
                    // Packets arrive thousands of times per second; only
                    // refresh the shared runtime status occasionally so the
                    // serial thread doesn't fight over the runtime lock.
                    if status.packets % 200 != 0 {
                        return;
                    }
                    Ok(status)
                }
                Err(err) => {
                    let status = recorder.status();
                    let message = format!("failed to write recording packet: {err}");
                    warn!(?err, path = %status.path, "failed to write recording packet");
                    *guard = None;
                    Err((status, message))
                }
            }
        };

        let mut runtime = self.runtime.write().expect("runtime lock");
        match result {
            Ok(status) => {
                runtime.recording_active = true;
                runtime.recording_path = Some(status.path);
                runtime.recorded_packets = status.packets;
                runtime.recording_error = None;
            }
            Err((status, message)) => {
                runtime.recording_active = false;
                runtime.recording_path = Some(status.path);
                runtime.recorded_packets = status.packets;
                runtime.recording_error = Some(message);
            }
        }
    }

    pub fn pause_replay(&self) {
        self.playback.lock().expect("playback lock").paused = true;
        self.runtime.write().expect("runtime lock").replay_paused = true;
    }

    pub fn resume_replay(&self) {
        self.playback.lock().expect("playback lock").paused = false;
        self.runtime.write().expect("runtime lock").replay_paused = false;
    }

    pub fn stop_replay(&self) {
        self.playback.lock().expect("playback lock").stop_requested = true;
    }

    pub fn seek_replay(&self, seconds: f64) {
        self.playback.lock().expect("playback lock").seek_to_s = Some(seconds.max(0.0));
    }

    pub fn replay_should_stop(&self) -> bool {
        self.playback.lock().expect("playback lock").stop_requested
    }

    pub fn replay_is_paused(&self) -> bool {
        self.playback.lock().expect("playback lock").paused
    }

    pub fn take_replay_seek(&self) -> Option<f64> {
        self.playback.lock().expect("playback lock").seek_to_s.take()
    }

    fn persist_state(&self, count: i32) {
        if let Some(parent) = self.count_state_path.parent() {
            if let Err(err) = fs::create_dir_all(parent) {
                warn!(?err, "failed to create count state directory");
                return;
            }
        }

        let acc = self.accounting.lock().expect("accounting lock").clone();
        let state = CountState {
            occupancy_count: count,
            daily_entries: acc.daily_entries,
            daily_exits: acc.daily_exits,
            interval_entries: acc.interval_entries,
            interval_exits: acc.interval_exits,
            day: acc.day,
        };
        match serde_json::to_string_pretty(&state) {
            Ok(raw) => {
                if let Err(err) = fs::write(&self.count_state_path, raw) {
                    warn!(?err, path = %self.count_state_path.display(), "failed to persist count state");
                }
            }
            Err(err) => warn!(?err, "failed to serialize count state"),
        }
    }

    fn current_occupancy(&self) -> i32 {
        self.runtime.read().expect("runtime lock").occupancy_count
    }

    /// Snapshot for the production dashboard.
    pub fn counts_summary(&self) -> CountsSummary {
        let (occupancy, source_mode, source_error) = {
            let runtime = self.runtime.read().expect("runtime lock");
            (runtime.occupancy_count, runtime.mode.clone(), runtime.source_error.clone())
        };
        let acc = self.accounting.lock().expect("accounting lock").clone();
        let upload = self.upload.read().expect("upload lock").clone();
        let reporting_enabled = self.config.read().expect("config lock").reporting.enabled;
        CountsSummary {
            occupancy,
            entries_today: acc.daily_entries,
            exits_today: acc.daily_exits,
            last_upload_ms: upload.last_upload_ms,
            last_upload_ok: upload.last_upload_ok,
            reporting_enabled,
            source_mode,
            source_error,
        }
    }

    /// Atomically read and clear the per-interval deltas (for an upload attempt).
    pub fn take_interval_counts(&self) -> (u64, u64) {
        let (entries, exits) = {
            let mut acc = self.accounting.lock().expect("accounting lock");
            let entries = acc.interval_entries;
            let exits = acc.interval_exits;
            acc.interval_entries = 0;
            acc.interval_exits = 0;
            (entries, exits)
        };
        self.persist_state(self.current_occupancy());
        (entries, exits)
    }

    /// Put deltas back after a failed upload so they are retried next interval.
    pub fn restore_interval_counts(&self, entries: u64, exits: u64) {
        {
            let mut acc = self.accounting.lock().expect("accounting lock");
            acc.interval_entries += entries;
            acc.interval_exits += exits;
        }
        self.persist_state(self.current_occupancy());
    }

    pub fn record_upload(&self, ok: bool, at_ms: u64) {
        let mut upload = self.upload.write().expect("upload lock");
        upload.last_upload_ms = at_ms;
        upload.last_upload_ok = ok;
    }

    /// Stamp the current local date on the daily tallies if not yet set (called
    /// once at startup so the first midnight archive is labelled correctly).
    pub fn ensure_day(&self, today: &str) {
        let mut acc = self.accounting.lock().expect("accounting lock");
        if acc.day.is_empty() {
            acc.day = today.to_string();
        }
    }

    /// Local-midnight rollover: archive the closing day's totals, then reset
    /// occupancy and the daily tallies to zero. Interval (upload) deltas are
    /// left untouched — they belong to the upload cadence.
    pub fn rollover_day(&self, new_day: &str) {
        let (closing_day, entries, exits) = {
            let acc = self.accounting.lock().expect("accounting lock");
            (acc.day.clone(), acc.daily_entries, acc.daily_exits)
        };
        let label = if closing_day.is_empty() { new_day } else { closing_day.as_str() };
        if let Err(err) = self.append_daily_archive(label, entries, exits) {
            warn!(?err, "failed to archive daily counts");
        }

        let previous_occupancy = {
            let mut engine = self.engine.lock().expect("engine lock");
            let previous = engine.counter.count();
            engine.counter.set_count(0);
            previous
        };
        {
            let mut acc = self.accounting.lock().expect("accounting lock");
            acc.daily_entries = 0;
            acc.daily_exits = 0;
            acc.day = new_day.to_string();
        }

        let event = CountEvent {
            track_id: 0,
            counter_id: "daily_reset".to_string(),
            delta: -previous_occupancy,
            count_after: 0,
            at_ms: now_ms(),
            source: "reset".to_string(),
        };
        let appended_events = self.append_count_events(std::slice::from_ref(&event));
        {
            let mut runtime = self.runtime.write().expect("runtime lock");
            runtime.occupancy_count = 0;
            runtime.events.push(event);
            if appended_events > 0 {
                runtime.count_events_total += appended_events as u64;
            }
            if runtime.events.len() > 100 {
                let trim = runtime.events.len() - 100;
                runtime.events.drain(..trim);
            }
        }
        self.persist_state(0);
    }

    fn append_daily_archive(&self, day: &str, entries: u64, exits: u64) -> anyhow::Result<()> {
        if let Some(parent) = self.daily_archive_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.daily_archive_path)?;
        let record = serde_json::json!({
            "date": day,
            "entries": entries,
            "exits": exits,
        });
        serde_json::to_writer(&mut file, &record)?;
        file.write_all(b"\n")?;
        Ok(())
    }

    fn increment_count_events_total(&self, amount: u64) {
        self.runtime.write().expect("runtime lock").count_events_total += amount;
    }

    fn append_count_events(&self, events: &[CountEvent]) -> usize {
        if events.is_empty() {
            return 0;
        }

        if let Some(parent) = self.event_log_path.parent() {
            if let Err(err) = fs::create_dir_all(parent) {
                warn!(?err, "failed to create count event log directory");
                return 0;
            }
        }

        let mut file = match OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.event_log_path)
        {
            Ok(file) => file,
            Err(err) => {
                warn!(?err, path = %self.event_log_path.display(), "failed to open count event log");
                return 0;
            }
        };

        let mut written = 0;
        for event in events {
            if let Err(err) = serde_json::to_writer(&mut file, event)
                .and_then(|()| file.write_all(b"\n").map_err(serde_json::Error::io))
            {
                warn!(?err, path = %self.event_log_path.display(), "failed to append count event");
                return written;
            }
            written += 1;
        }
        written
    }
}

pub fn now_ms() -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock before unix epoch");
    now.as_millis() as u64
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct CountState {
    occupancy_count: i32,
    #[serde(default)]
    daily_entries: u64,
    #[serde(default)]
    daily_exits: u64,
    #[serde(default)]
    interval_entries: u64,
    #[serde(default)]
    interval_exits: u64,
    #[serde(default)]
    day: String,
}

pub(crate) fn load_count_state(path: &PathBuf) -> anyhow::Result<i32> {
    Ok(load_count_state_full(path)?.occupancy_count)
}

fn load_count_state_full(path: &PathBuf) -> anyhow::Result<CountState> {
    if !path.exists() {
        return Ok(CountState::default());
    }
    let raw = fs::read_to_string(path)?;
    let state: CountState = serde_json::from_str(&raw)?;
    Ok(state)
}

pub(crate) fn load_count_events(path: &PathBuf) -> anyhow::Result<Vec<CountEvent>> {
    if !path.exists() {
        return Ok(Vec::new());
    }

    let file = fs::File::open(path)?;
    let reader = BufReader::new(file);
    let mut events = Vec::new();
    for (line_no, line) in reader.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let event: CountEvent = serde_json::from_str(&line)
            .map_err(|err| anyhow::anyhow!("parsing count event line {}: {err}", line_no + 1))?;
        events.push(event);
    }
    Ok(events)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{Error, ErrorKind, Result as IoResult, Write};

    use super::*;
    use crate::config::{
        AppConfig, CalibrationConfig, CounterConfig, MaskConfig, ReportingConfig, SensorConfig, SourceConfig,
        SourceKind, TrackingAlgorithm, TrackingConfig, WebConfig, ZoneConfig,
    };
    use crate::geometry::{LidarPoint, Point2};

    #[test]
    fn count_state_round_trips_from_disk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("count_state.json");
        fs::write(&path, r#"{"occupancy_count":7}"#).expect("write count state");
        assert_eq!(load_count_state(&path).expect("load count"), 7);
    }

    #[test]
    fn processing_pipeline_counts_ordered_zone_sequence_across_frames() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_path = dir.path().join("config.json");
        let count_path = dir.path().join("count_state.json");
        let state = AppState::with_count_state_path(test_config(), config_path, count_path.clone());

        state.ingest_points(cluster_at(-2.5), 1, 100);
        assert_eq!(state.snapshot().occupancy_count, 0);
        assert_eq!(state.snapshot().tracks[0].zone_history.len(), 1);

        state.ingest_points(cluster_at(0.0), 1, 200);
        assert_eq!(state.snapshot().occupancy_count, 0);
        assert_eq!(state.snapshot().tracks[0].zone_history.len(), 2);

        state.ingest_points(cluster_at(2.5), 1, 300);
        let snapshot = state.snapshot();
        assert_eq!(snapshot.occupancy_count, 1);
        assert_eq!(snapshot.events.len(), 1);
        assert_eq!(snapshot.count_events_total, 1);
        assert_eq!(load_count_state(&count_path).expect("persisted count"), 1);

        let persisted_events = load_count_events(&state.event_log_path).expect("persisted events");
        assert_eq!(persisted_events.len(), 1);
        assert_eq!(persisted_events[0].counter_id, "in");
        assert_eq!(persisted_events[0].count_after, 1);
        assert_eq!(persisted_events[0].source, "counter");
    }

    #[test]
    fn daily_rollover_archives_totals_and_resets_everything() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_path = dir.path().join("config.json");
        let count_path = dir.path().join("count_state.json");
        let state = AppState::with_count_state_path(test_config(), config_path, count_path.clone());

        // Drive one full B->C->D entry so occupancy and daily entries are > 0.
        state.ingest_points(cluster_at(-2.5), 1, 100);
        state.ingest_points(cluster_at(0.0), 1, 200);
        state.ingest_points(cluster_at(2.5), 1, 300);
        assert_eq!(state.snapshot().occupancy_count, 1);
        assert_eq!(state.accounting.lock().expect("accounting").daily_entries, 1);

        state.ensure_day("2026-06-24");
        state.rollover_day("2026-06-25");

        // Occupancy and daily tallies are zeroed; the new day is stamped.
        assert_eq!(state.snapshot().occupancy_count, 0);
        {
            let acc = state.accounting.lock().expect("accounting");
            assert_eq!(acc.daily_entries, 0);
            assert_eq!(acc.daily_exits, 0);
            assert_eq!(acc.day, "2026-06-25");
        }

        // The reset is persisted so a restart doesn't resurrect the old count.
        let persisted = load_count_state_full(&count_path).expect("persisted state");
        assert_eq!(persisted.occupancy_count, 0);
        assert_eq!(persisted.daily_entries, 0);

        // The closing day's totals are appended to the archive.
        let archive = fs::read_to_string(dir.path().join("daily_counts.jsonl")).expect("archive");
        assert!(archive.contains("\"date\":\"2026-06-24\""), "archive: {archive}");
        assert!(archive.contains("\"entries\":1"), "archive: {archive}");

        // The rollover is recorded as an audit event.
        let events = state.event_log().expect("event log");
        assert!(events
            .iter()
            .any(|event| event.counter_id == "daily_reset" && event.source == "reset"));
    }

    #[test]
    fn interval_counts_survive_take_and_restore() {
        let dir = tempfile::tempdir().expect("tempdir");
        let count_path = dir.path().join("count_state.json");
        let state = AppState::with_count_state_path(
            test_config(),
            dir.path().join("config.json"),
            count_path.clone(),
        );

        state.ingest_points(cluster_at(-2.5), 1, 100);
        state.ingest_points(cluster_at(0.0), 1, 200);
        state.ingest_points(cluster_at(2.5), 1, 300);

        // A failed upload takes the deltas then restores them; nothing is lost.
        let (entries, exits) = state.take_interval_counts();
        assert_eq!((entries, exits), (1, 0));
        assert_eq!(state.take_interval_counts(), (0, 0));
        state.restore_interval_counts(entries, exits);

        let persisted = load_count_state_full(&count_path).expect("persisted state");
        assert_eq!(persisted.interval_entries, 1);
        assert_eq!(persisted.interval_exits, 0);
    }

    #[test]
    fn mask_capture_uses_unmasked_filtered_frame() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_path = dir.path().join("config.json");
        let count_path = dir.path().join("count_state.json");
        let mut cfg = test_config();
        cfg.mask.enabled = true;
        cfg.mask.cells = BackgroundMask::capture(&cluster_at(-2.5), cfg.mask.cell_size_m);
        let state = AppState::with_count_state_path(cfg, config_path, count_path);

        state.ingest_points(cluster_at(-2.5), 1, 100);
        assert!(state.snapshot().points.is_empty());

        let cell_count = state.capture_mask_from_current_frame().expect("capture mask");
        assert!(cell_count > 0);
        assert!(!state.config.read().expect("config lock").mask.cells.is_empty());
    }

    #[test]
    fn clear_mask_disables_and_removes_cells() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_path = dir.path().join("config.json");
        let count_path = dir.path().join("count_state.json");
        let mut cfg = test_config();
        cfg.mask.enabled = true;
        cfg.mask.cells = BackgroundMask::capture(&cluster_at(-2.5), cfg.mask.cell_size_m);
        let state = AppState::with_count_state_path(cfg, config_path, count_path);

        state.clear_mask().expect("clear mask");

        let cfg = state.config.read().expect("config lock");
        assert!(!cfg.mask.enabled);
        assert!(cfg.mask.cells.is_empty());
    }

    #[test]
    fn room_snapshot_capture_uses_unmasked_filtered_frame() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_path = dir.path().join("config.json");
        let count_path = dir.path().join("count_state.json");
        let mut cfg = test_config();
        cfg.mask.enabled = true;
        cfg.mask.cells = BackgroundMask::capture(&cluster_at(-2.5), cfg.mask.cell_size_m);
        let state = AppState::with_count_state_path(cfg, config_path, count_path);

        state.ingest_points(cluster_at(-2.5), 1, 100);
        assert!(state.snapshot().points.is_empty());

        let point_count = state.capture_room_snapshot_from_current_frame().expect("capture room snapshot");

        let cfg = state.config.read().expect("config lock");
        assert_eq!(point_count, cluster_at(-2.5).len());
        assert_eq!(cfg.calibration.room_snapshot.len(), point_count);
    }

    #[test]
    fn clear_room_snapshot_removes_persisted_snapshot() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_path = dir.path().join("config.json");
        let count_path = dir.path().join("count_state.json");
        let mut cfg = test_config();
        cfg.calibration.room_snapshot = cluster_at(0.0);
        let state = AppState::with_count_state_path(cfg, config_path, count_path);

        state.clear_room_snapshot().expect("clear room snapshot");

        assert!(state.config.read().expect("config lock").calibration.room_snapshot.is_empty());
    }

    #[test]
    fn source_generation_ignores_stale_worker_completion() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = AppState::with_count_state_path(
            test_config(),
            dir.path().join("config.json"),
            dir.path().join("count_state.json"),
        );

        let stale_generation = state.begin_source();
        let current_generation = state.begin_source();

        state.mark_source_done_if_current(stale_generation);
        assert!(!state.snapshot().source_done);

        state.mark_source_done_if_current(current_generation);
        assert!(state.snapshot().source_done);
    }

    #[test]
    fn source_error_is_only_recorded_for_current_generation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = AppState::with_count_state_path(
            test_config(),
            dir.path().join("config.json"),
            dir.path().join("count_state.json"),
        );

        let stale_generation = state.begin_source();
        let current_generation = state.begin_source();

        state.mark_source_error_if_current(stale_generation, "stale failed");
        assert_eq!(state.snapshot().source_error, None);

        state.mark_source_error_if_current(current_generation, "current failed");
        let snapshot = state.snapshot();
        assert!(snapshot.source_done);
        assert_eq!(snapshot.source_error.as_deref(), Some("current failed"));
    }

    #[test]
    fn source_restart_resets_transient_input_state_but_keeps_count() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = AppState::with_count_state_path(
            test_config(),
            dir.path().join("config.json"),
            dir.path().join("count_state.json"),
        );

        state.set_count(4);
        state.ingest_points(cluster_at(-2.5), 3, 100);
        let before = state.snapshot();
        assert_eq!(before.occupancy_count, 4);
        assert_eq!(before.packets, 3);
        assert!(!before.points.is_empty());

        state.begin_source();
        let after = state.snapshot();
        assert_eq!(after.occupancy_count, 4);
        assert_eq!(after.packets, 0);
        assert_eq!(after.decoded_points, 0);
        assert!(after.points.is_empty());
        assert!(after.tracks.is_empty());
        assert!(!after.source_done);
    }

    #[test]
    fn set_count_clamps_negative_values() {
        let dir = tempfile::tempdir().expect("tempdir");
        let count_path = dir.path().join("count_state.json");
        let state = AppState::with_count_state_path(test_config(), dir.path().join("config.json"), count_path.clone());

        state.set_count(-5);

        assert_eq!(state.snapshot().occupancy_count, 0);
        assert_eq!(load_count_state(&count_path).expect("persisted count"), 0);
    }

    #[test]
    fn manual_count_set_is_logged_as_audit_event() {
        let dir = tempfile::tempdir().expect("tempdir");
        let count_path = dir.path().join("count_state.json");
        let state = AppState::with_count_state_path(test_config(), dir.path().join("config.json"), count_path);

        state.set_count(3);
        state.set_count(1);

        let snapshot = state.snapshot();
        assert_eq!(snapshot.occupancy_count, 1);
        assert_eq!(snapshot.events.len(), 2);
        assert_eq!(snapshot.count_events_total, 2);
        assert_eq!(snapshot.events[0].source, "manual");
        assert_eq!(snapshot.events[0].delta, 3);
        assert_eq!(snapshot.events[1].delta, -2);

        let persisted_events = state.event_log().expect("event log");
        assert_eq!(persisted_events.len(), 2);
        assert_eq!(persisted_events[1].counter_id, "manual_set");
        assert_eq!(persisted_events[1].count_after, 1);
    }

    #[test]
    fn clear_event_log_removes_persisted_and_runtime_events() {
        let dir = tempfile::tempdir().expect("tempdir");
        let count_path = dir.path().join("count_state.json");
        let state = AppState::with_count_state_path(test_config(), dir.path().join("config.json"), count_path);

        state.set_count(3);
        assert_eq!(state.event_log().expect("event log").len(), 1);
        assert_eq!(state.snapshot().events.len(), 1);

        state.clear_event_log().expect("clear event log");

        assert!(state.event_log().expect("event log").is_empty());
        assert!(state.snapshot().events.is_empty());
        assert_eq!(state.snapshot().count_events_total, 0);
    }

    #[test]
    fn event_log_loader_defaults_missing_source_to_counter() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("events.jsonl");
        fs::write(
            &path,
            r#"{"track_id":9,"counter_id":"in","delta":1,"count_after":4,"at_ms":123}"#,
        )
        .expect("write event log");

        let events = load_count_events(&path).expect("load events");

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].source, "counter");
    }

    #[test]
    fn event_total_is_loaded_from_existing_log_and_not_capped_like_recent_events() {
        let dir = tempfile::tempdir().expect("tempdir");
        let count_path = dir.path().join("count_state.json");
        let event_path = count_path.with_extension("events.jsonl");
        fs::write(
            &event_path,
            [
                r#"{"track_id":1,"counter_id":"in","delta":1,"count_after":1,"at_ms":100,"source":"counter"}"#,
                r#"{"track_id":0,"counter_id":"manual_set","delta":2,"count_after":3,"at_ms":200,"source":"manual"}"#,
            ]
            .join("\n"),
        )
        .expect("write event log");
        let state = AppState::with_count_state_path(test_config(), dir.path().join("config.json"), count_path);

        assert_eq!(state.snapshot().count_events_total, 2);

        for count in 0..105 {
            state.set_count(count);
        }

        let snapshot = state.snapshot();
        assert_eq!(snapshot.events.len(), 100);
        assert_eq!(snapshot.count_events_total, 107);
    }

    #[test]
    fn recording_round_trips_through_loader() {
        let dir = tempfile::tempdir().expect("tempdir");
        let recording_path = dir.path().join("capture.jt16.jsonl.gz");
        let state = AppState::with_count_state_path(
            test_config(),
            dir.path().join("config.json"),
            dir.path().join("count_state.json"),
        );

        state.start_recording(recording_path.clone()).expect("start recording");
        state.record_packet(&[0xee, 0xff, 0x01, 0x08]);
        let status = state.stop_recording().expect("stop recording").expect("recording status");

        assert_eq!(status.packets, 1);
        let packets = crate::recording::load_recording(&recording_path).expect("load recording");
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].packet, vec![0xee, 0xff, 0x01, 0x08]);
    }

    #[test]
    fn recording_start_rejects_empty_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = AppState::with_count_state_path(
            test_config(),
            dir.path().join("config.json"),
            dir.path().join("count_state.json"),
        );

        let err = state.start_recording(PathBuf::new()).expect_err("empty path rejected");

        assert!(err.to_string().contains("must not be empty"));
        assert!(!state.snapshot().recording_active);
    }

    #[test]
    fn recording_start_rejects_already_active_recording() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = AppState::with_count_state_path(
            test_config(),
            dir.path().join("config.json"),
            dir.path().join("count_state.json"),
        );

        state
            .start_recording(dir.path().join("first.jt16.jsonl.gz"))
            .expect("start first recording");
        let err = state
            .start_recording(dir.path().join("second.jt16.jsonl.gz"))
            .expect_err("second recording rejected");

        assert!(err.to_string().contains("already active"));
        let status = state.stop_recording().expect("stop recording").expect("status");
        assert!(status.path.ends_with("first.jt16.jsonl.gz"));
    }

    #[test]
    fn recording_write_error_stops_recorder_and_surfaces_status() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("failing.jt16.jsonl.gz");
        let state = AppState::with_count_state_path(
            test_config(),
            dir.path().join("config.json"),
            dir.path().join("count_state.json"),
        );
        *state.recorder.lock().expect("recorder lock") = Some(crate::recording::PacketRecorder::from_writer_for_test(
            path.clone(),
            Box::new(FailingWriter),
        ));
        {
            let mut runtime = state.runtime.write().expect("runtime lock");
            runtime.recording_active = true;
            runtime.recording_path = Some(path.display().to_string());
        }

        state.record_packet(&vec![0xee; 20_000]);

        let snapshot = state.snapshot();
        assert!(!snapshot.recording_active);
        assert_eq!(snapshot.recorded_packets, 0);
        assert!(snapshot.recording_error.expect("recording error").contains("failed to write"));
        assert!(state.recorder.lock().expect("recorder lock").is_none());
    }

    #[test]
    fn recording_finish_error_stops_recorder_and_surfaces_status() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("failing-finish.jt16.jsonl.gz");
        let state = AppState::with_count_state_path(
            test_config(),
            dir.path().join("config.json"),
            dir.path().join("count_state.json"),
        );
        *state.recorder.lock().expect("recorder lock") = Some(crate::recording::PacketRecorder::from_writer_for_test(
            path.clone(),
            Box::new(FailingWriter),
        ));
        {
            let mut runtime = state.runtime.write().expect("runtime lock");
            runtime.recording_active = true;
            runtime.recording_path = Some(path.display().to_string());
        }

        let err = state.stop_recording().expect_err("finish failure");

        let snapshot = state.snapshot();
        assert!(err.to_string().contains("simulated write failure"));
        assert!(!snapshot.recording_active);
        assert!(snapshot.recording_error.expect("recording error").contains("failed to finish"));
        assert!(state.recorder.lock().expect("recorder lock").is_none());
    }

    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> IoResult<usize> {
            Err(Error::new(ErrorKind::Other, "simulated write failure"))
        }

        fn flush(&mut self) -> IoResult<()> {
            Err(Error::new(ErrorKind::Other, "simulated write failure"))
        }
    }

    fn test_config() -> AppConfig {
        AppConfig {
            version: 1,
            source: SourceConfig {
                kind: SourceKind::Replay,
                path: Some("recording.jt16.jsonl.gz".to_string()),
                speed: 1.0,
                loop_replay: false,
                serial_port: "/dev/ttyUSB0".to_string(),
                baud: 3_000_000,
            },
            web: WebConfig {
                host: "127.0.0.1".to_string(),
                port: 8080,
                static_dir: "frontend/dist".to_string(),
            },
            sensor: SensorConfig {
                min_distance_m: 0.2,
                max_distance_m: 25.0,
                min_z_m: -0.5,
                max_z_m: 2.5,
                frame_ms: 100,
            },
            mask: MaskConfig {
                enabled: false,
                cell_size_m: 0.1,
                tolerance_m: 0.18,
                cells: Vec::new(),
            },
            tracking: TrackingConfig {
                algorithm: TrackingAlgorithm::EuclideanCluster,
                cluster_radius_m: 0.4,
                grid_cell_size_m: 0.35,
                min_points: 3,
                max_points: 50,
                max_association_distance_m: 5.0,
                track_timeout_ms: 10_000,
                sequence_timeout_ms: 3_000,
                counter_debounce_ms: 1_000,
            },
            calibration: CalibrationConfig::default(),
            zones: vec![zone("B", -3.0, -2.0), zone("C", -1.0, 1.0), zone("D", 2.0, 3.0)],
            counters: vec![CounterConfig {
                id: "in".to_string(),
                name: "In".to_string(),
                sequence: vec!["B".to_string(), "C".to_string(), "D".to_string()],
                delta: 1,
            }],
            reporting: ReportingConfig::default(),
        }
    }

    fn zone(id: &str, x_min: f32, x_max: f32) -> ZoneConfig {
        ZoneConfig {
            id: id.to_string(),
            name: id.to_string(),
            polygon: vec![
                Point2 { x: x_min, y: -1.0 },
                Point2 { x: x_max, y: -1.0 },
                Point2 { x: x_max, y: 1.0 },
                Point2 { x: x_min, y: 1.0 },
            ],
        }
    }

    fn cluster_at(x: f32) -> Vec<LidarPoint> {
        (0..8)
            .map(|idx| LidarPoint {
                x: x + idx as f32 * 0.02,
                y: 0.0,
                z: 1.0,
                distance_m: 3.0,
                reflectivity: 100,
                channel: 1,
            })
            .collect()
    }
}
