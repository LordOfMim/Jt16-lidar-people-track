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

use crate::analyze;
use crate::app::{AppState, RuntimeSnapshot};
use crate::config::AppConfig;
use crate::source;

pub async fn serve(addr: SocketAddr, state: AppState) -> anyhow::Result<()> {
    source::start_source(state.clone())?;
    let static_dir = state.config.read().expect("config lock").web.static_dir.clone();

    let api = Router::new()
        .route("/status", get(status))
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
