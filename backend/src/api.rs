use std::net::SocketAddr;
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use tokio_stream::{wrappers::IntervalStream, Stream, StreamExt};
use tower_http::cors::CorsLayer;
use tower_http::services::ServeDir;
use tower_http::trace::TraceLayer;
use tracing::info;

use chrono::{Duration as ChronoDuration, TimeZone, Utc};
use chrono_tz::Tz;
use tracing::warn;

use crate::analyze;
use crate::app::{now_ms, AppState, CountsSummary, RuntimeSnapshot};
use crate::config::AppConfig;
use crate::source;

pub async fn serve(addr: SocketAddr, state: AppState) -> anyhow::Result<()> {
    source::start_source(state.clone())?;

    // Background workers: midnight reset and periodic upload to the server.
    tokio::spawn(daily_reset_task(state.clone()));
    tokio::spawn(upload_task(state.clone()));

    let static_dir = state.config.read().expect("config lock").web.static_dir.clone();

    let api = Router::new()
        .route("/status", get(status))
        .route("/counts", get(counts))
        .route("/live", get(live_stream))
        .route("/config", get(get_config).put(put_config))
        .route("/config/export", get(get_config))
        .route("/config/import", post(put_config))
        .route("/mask/capture", post(capture_mask))
        .route("/mask/clear", post(clear_mask))
        .route("/room-snapshot/capture", post(capture_room_snapshot))
        .route("/room-snapshot/clear", post(clear_room_snapshot))
        .route("/count/set", post(set_count))
        .route("/source/restart", post(restart_source))
        .route("/recording/start", post(start_recording))
        .route("/recording/stop", post(stop_recording))
        .route("/events/export", get(export_events))
        .route("/events/clear", post(clear_events))
        .route("/replay/pause", post(replay_pause))
        .route("/replay/resume", post(replay_resume))
        .route("/replay/stop", post(replay_stop))
        .route("/replay/seek", post(replay_seek))
        .route("/analyze/replay", post(analyze_replay))
        .route("/snapshot", get(snapshot))
        .with_state(state);

    let app = Router::new()
        .nest("/api", api)
        .fallback_service(ServeDir::new(static_dir))
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http());

    info!(%addr, "starting HTTP server");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

async fn status(State(state): State<AppState>) -> Json<RuntimeSnapshot> {
    Json(state.snapshot())
}

async fn counts(State(state): State<AppState>) -> Json<CountsSummary> {
    Json(state.counts_summary())
}

async fn live_stream(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, std::convert::Infallible>>> {
    let interval = tokio::time::interval(Duration::from_millis(250));
    let stream = IntervalStream::new(interval).map(move |_| {
        let payload = serde_json::to_string(&state.snapshot()).expect("runtime snapshot serializes");
        Ok(Event::default().event("snapshot").data(payload))
    });

    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn snapshot(State(state): State<AppState>) -> Json<RuntimeSnapshot> {
    Json(state.snapshot())
}

async fn get_config(State(state): State<AppState>) -> Json<AppConfig> {
    Json(state.config.read().expect("config lock").clone())
}

async fn put_config(State(state): State<AppState>, Json(config): Json<AppConfig>) -> impl IntoResponse {
    match state.replace_config(config) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => (StatusCode::BAD_REQUEST, err.to_string()).into_response(),
    }
}

async fn capture_mask(State(state): State<AppState>) -> impl IntoResponse {
    match state.capture_mask_from_current_frame() {
        Ok(cell_count) => Json(serde_json::json!({ "cells": cell_count })).into_response(),
        Err(err) => (StatusCode::BAD_REQUEST, err.to_string()).into_response(),
    }
}

async fn clear_mask(State(state): State<AppState>) -> impl IntoResponse {
    match state.clear_mask() {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => (StatusCode::BAD_REQUEST, err.to_string()).into_response(),
    }
}

async fn capture_room_snapshot(State(state): State<AppState>) -> impl IntoResponse {
    match state.capture_room_snapshot_from_current_frame() {
        Ok(point_count) => Json(serde_json::json!({ "points": point_count })).into_response(),
        Err(err) => (StatusCode::BAD_REQUEST, err.to_string()).into_response(),
    }
}

async fn clear_room_snapshot(State(state): State<AppState>) -> impl IntoResponse {
    match state.clear_room_snapshot() {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => (StatusCode::BAD_REQUEST, err.to_string()).into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct SetCountRequest {
    count: i32,
}

async fn set_count(
    State(state): State<AppState>,
    Json(request): Json<SetCountRequest>,
) -> impl IntoResponse {
    state.set_count(request.count);
    StatusCode::NO_CONTENT
}

async fn restart_source(State(state): State<AppState>) -> impl IntoResponse {
    match source::start_source(state) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => (StatusCode::BAD_REQUEST, err.to_string()).into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct StartRecordingRequest {
    path: std::path::PathBuf,
}

async fn start_recording(
    State(state): State<AppState>,
    Json(request): Json<StartRecordingRequest>,
) -> impl IntoResponse {
    match state.start_recording(request.path) {
        Ok(status) => Json(status).into_response(),
        Err(err) => (StatusCode::BAD_REQUEST, err.to_string()).into_response(),
    }
}

async fn stop_recording(State(state): State<AppState>) -> impl IntoResponse {
    match state.stop_recording() {
        Ok(status) => Json(status).into_response(),
        Err(err) => (StatusCode::BAD_REQUEST, err.to_string()).into_response(),
    }
}

async fn export_events(State(state): State<AppState>) -> impl IntoResponse {
    match state.event_log() {
        Ok(events) => Json(events).into_response(),
        Err(err) => (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response(),
    }
}

async fn clear_events(State(state): State<AppState>) -> impl IntoResponse {
    match state.clear_event_log() {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response(),
    }
}

async fn replay_pause(State(state): State<AppState>) -> impl IntoResponse {
    state.pause_replay();
    StatusCode::NO_CONTENT
}

async fn replay_resume(State(state): State<AppState>) -> impl IntoResponse {
    state.resume_replay();
    StatusCode::NO_CONTENT
}

async fn replay_stop(State(state): State<AppState>) -> impl IntoResponse {
    state.stop_replay();
    StatusCode::NO_CONTENT
}

#[derive(Debug, Deserialize)]
struct SeekRequest {
    seconds: f64,
}

async fn replay_seek(State(state): State<AppState>, Json(request): Json<SeekRequest>) -> impl IntoResponse {
    state.seek_replay(request.seconds);
    StatusCode::NO_CONTENT
}

#[derive(Debug, Deserialize)]
struct AnalyzeReplayRequest {
    recording: Option<std::path::PathBuf>,
}

async fn analyze_replay(
    State(state): State<AppState>,
    Json(request): Json<AnalyzeReplayRequest>,
) -> impl IntoResponse {
    let config_path = state.config_path.clone();
    match tokio::task::spawn_blocking(move || analyze::analyze_replay(config_path, request.recording)).await {
        Ok(Ok(result)) => Json(result).into_response(),
        Ok(Err(err)) => (StatusCode::BAD_REQUEST, err.to_string()).into_response(),
        Err(err) => (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response(),
    }
}

fn resolve_timezone(state: &AppState) -> Tz {
    let name = state
        .config
        .read()
        .expect("config lock")
        .reporting
        .timezone
        .clone();
    name.parse::<Tz>().unwrap_or(chrono_tz::Europe::Berlin)
}

fn duration_until_next_midnight(tz: &Tz) -> Duration {
    let now = Utc::now().with_timezone(tz);
    let next_date = now.date_naive() + ChronoDuration::days(1);
    let next_midnight_naive = match next_date.and_hms_opt(0, 0, 0) {
        Some(dt) => dt,
        None => return Duration::from_secs(60),
    };
    let next_local = match tz.from_local_datetime(&next_midnight_naive).earliest() {
        Some(dt) => dt,
        // Midnight skipped by a DST gap (extremely rare); re-check shortly.
        None => return Duration::from_secs(60),
    };
    (next_local.with_timezone(&Utc) - Utc::now())
        .to_std()
        .unwrap_or(Duration::from_secs(60))
}

/// Reset occupancy + daily tallies at local midnight and archive the closing
/// day's totals. The timezone is re-read each cycle so config edits apply
/// without restarting the service.
async fn daily_reset_task(state: AppState) {
    loop {
        let tz = resolve_timezone(&state);
        let today = Utc::now().with_timezone(&tz).format("%Y-%m-%d").to_string();
        state.ensure_day(&today);

        tokio::time::sleep(duration_until_next_midnight(&tz)).await;

        let new_day = Utc::now().with_timezone(&tz).format("%Y-%m-%d").to_string();
        state.rollover_day(&new_day);
        info!(day = %new_day, "daily counters reset at local midnight");
    }
}

/// Periodically POST entry/exit deltas to the central server. Deltas are cleared
/// only on a 2xx response; on any failure they are restored and retried, so no
/// counts are lost across outages or restarts.
async fn upload_task(state: AppState) {
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
    {
        Ok(client) => client,
        Err(err) => {
            warn!(?err, "failed to build HTTP client; server uploads disabled");
            return;
        }
    };

    loop {
        let reporting = state.config.read().expect("config lock").reporting.clone();
        if !reporting.enabled {
            tokio::time::sleep(Duration::from_secs(60)).await;
            continue;
        }

        let interval = Duration::from_secs(reporting.interval_minutes.max(1) * 60);
        tokio::time::sleep(interval).await;

        // Re-read in case config changed during the sleep.
        let reporting = state.config.read().expect("config lock").reporting.clone();
        if !reporting.enabled {
            continue;
        }

        let (entries, exits) = state.take_interval_counts();
        if entries == 0 && exits == 0 {
            continue;
        }

        let payload = serde_json::json!({
            "device_id": reporting.device_id,
            "event_time": Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
            "entries": entries,
            "exits": exits,
        });

        match client
            .post(&reporting.url)
            .bearer_auth(&reporting.api_key)
            .json(&payload)
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                state.record_upload(true, now_ms());
                info!(entries, exits, "uploaded occupancy deltas to server");
            }
            Ok(resp) => {
                let status = resp.status();
                state.restore_interval_counts(entries, exits);
                state.record_upload(false, now_ms());
                warn!(%status, "occupancy upload rejected; will retry next interval");
            }
            Err(err) => {
                state.restore_interval_counts(entries, exits);
                state.record_upload(false, now_ms());
                warn!(?err, "occupancy upload failed; will retry next interval");
            }
        }
    }
}
