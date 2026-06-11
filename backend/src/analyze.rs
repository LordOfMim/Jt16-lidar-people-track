use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::Context;
use serde::Serialize;

use crate::app::AppState;
use crate::config::AppConfig;
use crate::jt16::FrameAssembler;
use crate::recording;
use crate::tracker::TrackingDiagnostics;

#[derive(Debug, Serialize)]
pub struct ReplayAnalysis {
    pub recording: String,
    pub packets_in_recording: usize,
    pub packets_ingested: u64,
    pub frames: u64,
    pub decoded_points: u64,
    pub foreground_points_last: usize,
    pub tracks_last: usize,
    pub events: usize,
    pub occupancy_count: i32,
    pub recording_duration_s: f64,
    pub elapsed_ms: u128,
    pub effective_replay_x: f64,
    pub tracking_diagnostics: TrackingDiagnostics,
}

pub fn analyze_replay(config_path: PathBuf, recording_path: Option<PathBuf>) -> anyhow::Result<ReplayAnalysis> {
    let cfg = AppConfig::load(&config_path)
        .with_context(|| format!("loading {}", config_path.display()))?;
    let recording_path = recording_path
        .or_else(|| cfg.source.path.clone().map(PathBuf::from))
        .context("recording path is required; pass --recording or set source.path in config")?;

    run_analysis(cfg, config_path, &recording_path)
}

fn run_analysis(cfg: AppConfig, config_path: PathBuf, recording_path: &Path) -> anyhow::Result<ReplayAnalysis> {
    let records = recording::load_recording(recording_path)?;
    let first_t = records.first().map(|record| record.t).unwrap_or_default();
    let last_t = records.last().map(|record| record.t).unwrap_or(first_t);
    let recording_duration_s = (last_t - first_t).max(0.0);
    // Match the live pipeline: frames are full rotations, the timer is only a
    // fallback when azimuth wrap detection stalls.
    let fallback_seconds = ((cfg.sensor.frame_ms.max(1) * 4).max(1_000)) as f64 / 1000.0;
    let min_distance_m = cfg.sensor.min_distance_m;
    let count_path = temporary_count_state_path();
    let state = AppState::with_count_state_path(cfg, config_path, count_path.clone());
    state.set_mode("analysis");

    let started = Instant::now();
    let mut frame_start_t = first_t;
    let mut assembler = FrameAssembler::new();
    let mut frames = 0_u64;

    for record in &records {
        let completed = assembler.push(&record.packet, min_distance_m).or_else(|| {
            if record.t - frame_start_t >= fallback_seconds && !assembler.is_empty() {
                Some(assembler.take_frame())
            } else {
                None
            }
        });

        if let Some(frame) = completed {
            let now_ms = ((record.t - first_t).max(0.0) * 1000.0) as u64;
            state.ingest_points(frame.points, frame.packet_count, now_ms);
            frame_start_t = record.t;
            frames += 1;
        }
    }

    if !assembler.is_empty() {
        let frame = assembler.take_frame();
        let now_ms = (recording_duration_s * 1000.0) as u64;
        state.ingest_points(frame.points, frame.packet_count, now_ms);
        frames += 1;
    }

    state.mark_source_done();
    let elapsed_ms = started.elapsed().as_millis();
    let snapshot = state.snapshot();
    let event_log_path = count_path.with_extension("events.jsonl");
    let _ = std::fs::remove_file(count_path);
    let _ = std::fs::remove_file(event_log_path);

    Ok(ReplayAnalysis {
        recording: recording_path.display().to_string(),
        packets_in_recording: records.len(),
        packets_ingested: snapshot.packets,
        frames,
        decoded_points: snapshot.decoded_points,
        foreground_points_last: snapshot.points.len(),
        tracks_last: snapshot.tracks.len(),
        events: snapshot.count_events_total as usize,
        occupancy_count: snapshot.occupancy_count,
        recording_duration_s,
        elapsed_ms,
        tracking_diagnostics: snapshot.tracking_diagnostics,
        effective_replay_x: if elapsed_ms == 0 {
            0.0
        } else {
            recording_duration_s / (elapsed_ms as f64 / 1000.0)
        },
    })
}

fn temporary_count_state_path() -> PathBuf {
    std::env::temp_dir().join(format!(
        "jt16-counter-analyze-count-{}-{}.json",
        std::process::id(),
        crate::app::now_ms()
    ))
}
