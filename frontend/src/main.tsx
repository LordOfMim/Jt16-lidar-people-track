import React, { useEffect, useMemo, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import "./styles.css";

type Point = {
  x: number;
  y: number;
  z: number;
  reflectivity: number;
  channel: number;
};

type Track = {
  id: number;
  centroid: { x: number; y: number };
  point_count: number;
  last_seen_ms: number;
};

type CountEvent = {
  track_id: number;
  counter_id: string;
  delta: number;
  count_after: number;
  at_ms: number;
  source: string;
};

type TrackingDiagnostics = {
  frames: number;
  foreground_points_last: number;
  clusters_last: number;
  tracks_last: number;
  tracks_created_total: number;
  tracks_matched_total: number;
  tracks_expired_total: number;
};

type RuntimeSnapshot = {
  mode: string;
  points: Point[];
  tracks: Track[];
  events: CountEvent[];
  count_events_total: number;
  occupancy_count: number;
  packets: number;
  decoded_points: number;
  last_update_ms: number;
  source_done: boolean;
  source_error: string | null;
  replay_paused: boolean;
  recording_active: boolean;
  recording_path: string | null;
  recorded_packets: number;
  recording_error: string | null;
  tracking_diagnostics: TrackingDiagnostics;
};

type Counts = {
  occupancy: number;
  entries_today: number;
  exits_today: number;
  last_upload_ms: number;
  last_upload_ok: boolean;
  reporting_enabled: boolean;
  source_mode: string;
  source_error: string | null;
};

type ReportingConfig = {
  enabled: boolean;
  url: string;
  api_key: string;
  device_id: string;
  interval_minutes: number;
  timezone: string;
};

type Zone = {
  id: string;
  name: string;
  polygon: Array<{ x: number; y: number }>;
};

type Counter = {
  id: string;
  name: string;
  sequence: string[];
  delta: number;
};

type SourceConfig = {
  kind: "serial" | "replay";
  path: string | null;
  speed: number;
  loop_replay: boolean;
  serial_port: string;
  baud: number;
};

type Config = {
  source: SourceConfig;
  sensor: {
    min_distance_m: number;
    max_distance_m: number;
    min_z_m: number;
    max_z_m: number;
    frame_ms: number;
  };
  mask: { enabled: boolean; cell_size_m: number; tolerance_m: number; cells: unknown[] };
  tracking: {
    algorithm: string;
    cluster_radius_m: number;
    grid_cell_size_m: number;
    min_points: number;
    max_points: number;
    max_association_distance_m: number;
    track_timeout_ms: number;
    sequence_timeout_ms: number;
    counter_debounce_ms: number;
  };
  calibration: { room_snapshot: Point[] };
  zones: Zone[];
  counters: Counter[];
  reporting: ReportingConfig;
};

type MaskConfig = Config["mask"];
type SensorConfig = Config["sensor"];

type ReplayAnalysis = {
  recording: string;
  packets_in_recording: number;
  packets_ingested: number;
  frames: number;
  decoded_points: number;
  foreground_points_last: number;
  tracks_last: number;
  events: number;
  occupancy_count: number;
  recording_duration_s: number;
  elapsed_ms: number;
  effective_replay_x: number;
  tracking_diagnostics: TrackingDiagnostics;
};

const emptySnapshot: RuntimeSnapshot = {
  mode: "idle",
  points: [],
  tracks: [],
  events: [],
  count_events_total: 0,
  occupancy_count: 0,
  packets: 0,
  decoded_points: 0,
  last_update_ms: 0,
  source_done: false,
  source_error: null,
  replay_paused: false,
  recording_active: false,
  recording_path: null,
  recorded_packets: 0,
  recording_error: null,
  tracking_diagnostics: {
    frames: 0,
    foreground_points_last: 0,
    clusters_last: 0,
    tracks_last: 0,
    tracks_created_total: 0,
    tracks_matched_total: 0,
    tracks_expired_total: 0,
  },
};

function App() {
  const [snapshot, setSnapshot] = useState<RuntimeSnapshot>(emptySnapshot);
  const [editorSnapshot, setEditorSnapshot] = useState<RuntimeSnapshot | null>(null);
  const [config, setConfig] = useState<Config | null>(null);
  const [selectedZone, setSelectedZone] = useState<string | null>(null);
  const [configText, setConfigText] = useState("");
  const [notice, setNotice] = useState("");
  const [draftZoneName, setDraftZoneName] = useState("Zone A");
  const [draftPolygon, setDraftPolygon] = useState<Array<{ x: number; y: number }>>([]);
  const [counterName, setCounterName] = useState("Entry");
  const [counterSequence, setCounterSequence] = useState<string[]>([]);
  const [counterDelta, setCounterDelta] = useState(1);
  const [editorMode, setEditorMode] = useState<"live" | "frozen" | "room">("live");
  const [seekSeconds, setSeekSeconds] = useState(0);
  const [recordingPath, setRecordingPath] = useState("recordings/doorway.jt16.jsonl.gz");
  const [analysis, setAnalysis] = useState<ReplayAnalysis | null>(null);
  const [analysisRunning, setAnalysisRunning] = useState(false);
  const [tab, setTab] = useState<"dashboard" | "diagnostics" | "config">("dashboard");
  const [counts, setCounts] = useState<Counts | null>(null);
  const importInputRef = useRef<HTMLInputElement | null>(null);

  // Load the config once on mount (used by Diagnostics + Configuration tabs).
  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const res = await fetch("/api/config");
        if (!cancelled && res.ok) {
          const next = await res.json();
          setConfig(next);
          setConfigText(JSON.stringify(next, null, 2));
        }
      } catch {
        if (!cancelled) setNotice("Backend connection lost");
      }
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  // Lightweight counts poll (always on) — the clean dashboard headline. This
  // does NOT pull the point cloud, so the UI no longer flickers with raw dots.
  useEffect(() => {
    let cancelled = false;
    async function poll() {
      const controller = new AbortController();
      const abortTimer = window.setTimeout(() => controller.abort(), 4000);
      try {
        const res = await fetch("/api/counts", { signal: controller.signal });
        if (!cancelled && res.ok) setCounts(await res.json());
      } catch {
        /* a missed dashboard tick is harmless */
      } finally {
        window.clearTimeout(abortTimer);
        if (!cancelled) window.setTimeout(poll, 2000);
      }
    }
    poll();
    return () => {
      cancelled = true;
    };
  }, []);

  // Heavy live snapshot poll (point cloud + tracks) only while Diagnostics is open.
  useEffect(() => {
    if (tab !== "diagnostics") return;
    let cancelled = false;
    let lastStatusText = "";
    async function poll() {
      const controller = new AbortController();
      const abortTimer = window.setTimeout(() => controller.abort(), 4000);
      try {
        const statusRes = await fetch("/api/status", { signal: controller.signal });
        if (!cancelled && statusRes.ok) {
          const text = await statusRes.text();
          if (text !== lastStatusText) {
            lastStatusText = text;
            setSnapshot(JSON.parse(text));
          }
        }
      } catch {
        if (!cancelled) setNotice("Backend connection lost");
      } finally {
        window.clearTimeout(abortTimer);
        if (!cancelled) window.setTimeout(poll, 250);
      }
    }
    poll();
    return () => {
      cancelled = true;
    };
  }, [tab]);

  async function captureMask() {
    const res = await fetch("/api/mask/capture", { method: "POST" });
    setNotice(res.ok ? "Background mask captured" : await res.text());
    await reloadConfig();
  }

  async function clearMask() {
    const res = await fetch("/api/mask/clear", { method: "POST" });
    setNotice(res.ok ? "Background mask cleared" : await res.text());
    await reloadConfig();
  }

  async function saveConfig() {
    try {
      const parsed = JSON.parse(configText);
      const res = await fetch("/api/config", {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(parsed),
      });
      setNotice(res.ok ? "Config saved" : await res.text());
      await reloadConfig();
    } catch (err) {
      setNotice(err instanceof Error ? err.message : "Invalid config JSON");
    }
  }

  function exportConfig() {
    if (!config) return;
    const blob = new Blob([JSON.stringify(config, null, 2)], { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const link = document.createElement("a");
    link.href = url;
    link.download = "jt16-counter-config.json";
    link.click();
    URL.revokeObjectURL(url);
    setNotice("Config exported");
  }

  async function exportEvents() {
    const res = await fetch("/api/events/export");
    if (!res.ok) {
      setNotice(await res.text());
      return;
    }
    const events = await res.json();
    const blob = new Blob([JSON.stringify(events, null, 2)], { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const link = document.createElement("a");
    link.href = url;
    link.download = "jt16-count-events.json";
    link.click();
    URL.revokeObjectURL(url);
    setNotice(`Exported ${events.length ?? 0} count events`);
  }

  async function clearEvents() {
    const res = await fetch("/api/events/clear", { method: "POST" });
    setNotice(res.ok ? "Count events cleared" : await res.text());
  }

  async function importConfigFile(file: File | null | undefined) {
    if (!file) return;
    try {
      const parsed = JSON.parse(await file.text());
      const res = await fetch("/api/config/import", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(parsed),
      });
      setNotice(res.ok ? "Config imported" : await res.text());
      await reloadConfig();
    } catch (err) {
      setNotice(err instanceof Error ? err.message : "Invalid config file");
    } finally {
      if (importInputRef.current) importInputRef.current.value = "";
    }
  }

  function editSource(patch: Partial<SourceConfig>) {
    if (!config) return;
    const nextConfig = {
      ...config,
      source: {
        ...config.source,
        ...patch,
      },
    };
    setConfig(nextConfig);
    setConfigText(JSON.stringify(nextConfig, null, 2));
  }

  async function saveSource() {
    if (!config) return;
    const configRes = await fetch("/api/config", {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(config),
    });
    if (!configRes.ok) {
      setNotice(await configRes.text());
      return;
    }

    const restartRes = await fetch("/api/source/restart", { method: "POST" });
    setNotice(restartRes.ok ? "Source restarted" : await restartRes.text());
    await reloadConfig();
  }

  async function updateMask(patch: Partial<MaskConfig>) {
    if (!config) return;
    await persistConfig(
      {
        ...config,
        mask: {
          ...config.mask,
          ...patch,
        },
      },
      "Mask config saved",
    );
  }

  async function updateSensor(patch: Partial<SensorConfig>) {
    if (!config) return;
    await persistConfig(
      {
        ...config,
        sensor: {
          ...config.sensor,
          ...patch,
        },
      },
      "Sensor config saved",
    );
  }

  async function persistConfig(nextConfig: Config, message: string) {
    setConfig(nextConfig);
    setConfigText(JSON.stringify(nextConfig, null, 2));
    const res = await fetch("/api/config", {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(nextConfig),
    });
    setNotice(res.ok ? message : await res.text());
    if (res.ok) await reloadConfig();
  }

  async function reloadConfig() {
    const res = await fetch("/api/config");
    if (res.ok) {
      const next = await res.json();
      setConfig(next);
      setConfigText(JSON.stringify(next, null, 2));
    }
  }

  async function setCount(count: number) {
    const res = await fetch("/api/count/set", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ count }),
    });
    setNotice(res.ok ? "Count updated" : await res.text());
  }

  async function replayCommand(path: string, body?: unknown) {
    const res = await fetch(`/api/replay/${path}`, {
      method: "POST",
      headers: body ? { "Content-Type": "application/json" } : undefined,
      body: body ? JSON.stringify(body) : undefined,
    });
    setNotice(res.ok ? `Replay ${path}` : await res.text());
  }

  async function captureRoomSnapshot() {
    const res = await fetch("/api/room-snapshot/capture", { method: "POST" });
    if (!res.ok) {
      setNotice(await res.text());
      return;
    }
    const result = await res.json();
    setNotice(`Room snapshot captured: ${result.points ?? 0} points`);
    await reloadConfig();
  }

  async function clearRoomSnapshot() {
    const res = await fetch("/api/room-snapshot/clear", { method: "POST" });
    setNotice(res.ok ? "Room snapshot cleared" : await res.text());
    if (res.ok) {
      setEditorSnapshot(null);
      setEditorMode("live");
      await reloadConfig();
    }
  }

  async function startRecording() {
    const path = recordingPath.trim();
    if (!path) {
      setNotice("Recording path is required");
      return;
    }

    const res = await fetch("/api/recording/start", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ path }),
    });
    setNotice(res.ok ? "Recording started" : await res.text());
    if (res.ok) {
      const status = await res.json();
      if (status?.path) setRecordingPath(status.path);
    }
  }

  async function stopRecording() {
    const res = await fetch("/api/recording/stop", { method: "POST" });
    setNotice(res.ok ? "Recording stopped" : await res.text());
  }

  async function runReplayAnalysis() {
    setAnalysisRunning(true);
    setNotice("Running replay analysis");
    try {
      const res = await fetch("/api/analyze/replay", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({}),
      });
      if (!res.ok) {
        setNotice(await res.text());
        return;
      }
      setAnalysis(await res.json());
      setNotice("Replay analysis complete");
    } catch (err) {
      setNotice(err instanceof Error ? err.message : "Replay analysis failed");
    } finally {
      setAnalysisRunning(false);
    }
  }

  function addDraftPoint(point: { x: number; y: number }) {
    setDraftPolygon((current) => [...current, point]);
  }

  async function saveDraftZone() {
    if (!config) return;
    if (draftPolygon.length < 3) {
      setNotice("A zone needs at least 3 points");
      return;
    }

    const id = slugify(draftZoneName || `zone-${config.zones.length + 1}`);
    const uniqueId = uniqueZoneId(id, config.zones);
    const nextConfig = {
      ...config,
      zones: [
        ...config.zones,
        {
          id: uniqueId,
          name: draftZoneName || uniqueId,
          polygon: draftPolygon.map((point) => ({
            x: round2(point.x),
            y: round2(point.y),
          })),
        },
      ],
    };

    setDraftPolygon([]);
    setSelectedZone(uniqueId);
    await persistConfig(nextConfig, "Zone saved");
  }

  async function deleteSelectedZone() {
    if (!config || !selectedZone) return;
    const nextConfig = {
      ...config,
      zones: config.zones.filter((zone) => zone.id !== selectedZone),
      counters: config.counters.filter((counter) => !counter.sequence.includes(selectedZone)),
    };
    setCounterSequence((sequence) => sequence.filter((zoneId) => zoneId !== selectedZone));
    setSelectedZone(null);
    await persistConfig(nextConfig, "Zone deleted");
  }

  async function saveCounter() {
    if (!config) return;
    const sequence = counterSequence;

    if (sequence.length < 2) {
      setNotice("Counter sequence needs at least 2 zones");
      return;
    }

    const known = new Set(config.zones.map((zone) => zone.id));
    const missing = sequence.filter((zoneId) => !known.has(zoneId));
    if (missing.length) {
      setNotice(`Unknown zone IDs: ${missing.join(", ")}`);
      return;
    }

    const id = uniqueCounterId(slugify(counterName || "counter"), config.counters);
    const nextConfig = {
      ...config,
      counters: [
        ...config.counters,
        {
          id,
          name: counterName || id,
          sequence,
          delta: counterDelta >= 0 ? 1 : -1,
        },
      ],
    };
    setCounterSequence([]);
    await persistConfig(nextConfig, "Counter saved");
  }

  function addCounterZone(zoneId: string) {
    setCounterSequence((sequence) => [...sequence, zoneId]);
  }

  function undoCounterZone() {
    setCounterSequence((sequence) => sequence.slice(0, -1));
  }

  async function deleteCounter(counterId: string) {
    if (!config) return;
    await persistConfig(
      { ...config, counters: config.counters.filter((counter) => counter.id !== counterId) },
      "Counter deleted",
    );
  }

  async function updateTracking(patch: Partial<Config["tracking"]>) {
    if (!config) return;
    await persistConfig(
      {
        ...config,
        tracking: {
          ...config.tracking,
          ...patch,
        },
      },
      "Tracking config saved",
    );
  }

  async function updateReporting(patch: Partial<ReportingConfig>) {
    if (!config) return;
    await persistConfig(
      {
        ...config,
        reporting: {
          ...config.reporting,
          ...patch,
        },
      },
      "Reporting config saved",
    );
  }

  const activeZone = useMemo(
    () => config?.zones.find((zone) => zone.id === selectedZone) ?? null,
    [config, selectedZone],
  );
  const zoneNameById = useMemo(
    () => new Map((config?.zones ?? []).map((zone) => [zone.id, zone.name || zone.id])),
    [config],
  );
  const counterSequenceLabels = counterSequence.map((zoneId) => zoneNameById.get(zoneId) ?? zoneId);
  const roomSnapshot = useMemo(
    () => config && config.calibration.room_snapshot.length > 0
      ? snapshotFromPoints(config.calibration.room_snapshot)
      : null,
    [config],
  );
  const displaySnapshot = editorSnapshot ?? snapshot;
  const canvasMode = editorSnapshot ? editorMode : "live";

  return (
    <div className="app-shell">
      <aside className="sidebar">
        <div className="brand">
          <span className="mark" />
          <div>
            <strong>JT16 Counter</strong>
            <small>Edge occupancy</small>
          </div>
        </div>
        <nav className="app-tabs" aria-label="Views">
          <button className={tab === "dashboard" ? "active" : ""} onClick={() => setTab("dashboard")}>Dashboard</button>
          <button className={tab === "diagnostics" ? "active" : ""} onClick={() => setTab("diagnostics")}>Diagnostics</button>
          <button className={tab === "config" ? "active" : ""} onClick={() => setTab("config")}>Configuration</button>
        </nav>
        <div className="sidebar-status">
          <div>
            <span>Source</span>
            <strong>{counts?.source_mode ?? snapshot.mode}</strong>
          </div>
          <div>
            <span>Occupancy</span>
            <strong>{counts?.occupancy ?? snapshot.occupancy_count}</strong>
          </div>
          <div>
            <span>Upload</span>
            <strong>{counts ? (counts.reporting_enabled ? (counts.last_upload_ms ? (counts.last_upload_ok ? "OK" : "Fail") : "Pending") : "Off") : "—"}</strong>
          </div>
        </div>
      </aside>

      <main className="workspace">
        <header className="topbar">
          <div className="title-stack">
            <h1>{tab === "dashboard" ? "Live Occupancy" : tab === "diagnostics" ? "Diagnostics" : "Configuration"}</h1>
            <p>{(counts?.source_mode ?? snapshot.mode)} source · {(counts?.source_error ?? snapshot.source_error) ? "error" : "running"}</p>
            {counts?.source_error && <p className="source-error">{counts.source_error}</p>}
          </div>
          <div className="top-metrics" aria-label="Current count summary">
            <div>
              <span>Occupancy</span>
              <strong>{counts?.occupancy ?? snapshot.occupancy_count}</strong>
            </div>
            <div>
              <span>Entries today</span>
              <strong>{(counts?.entries_today ?? 0).toLocaleString()}</strong>
            </div>
            <div>
              <span>Exits today</span>
              <strong>{(counts?.exits_today ?? 0).toLocaleString()}</strong>
            </div>
          </div>
        </header>

        {tab === "dashboard" && (
          <section className="dashboard-tab" aria-label="Occupancy dashboard">
            <div className="kpi-grid">
              <div className="kpi primary">
                <span>Occupancy now</span>
                <strong>{counts ? counts.occupancy : "—"}</strong>
              </div>
              <div className="kpi">
                <span>Entries today</span>
                <strong>{counts ? counts.entries_today.toLocaleString() : "—"}</strong>
              </div>
              <div className="kpi">
                <span>Exits today</span>
                <strong>{counts ? counts.exits_today.toLocaleString() : "—"}</strong>
              </div>
            </div>
            <div className="dashboard-meta">
              <Param label="Source" value={counts?.source_mode ?? "—"} />
              <Param
                label="Server upload"
                value={
                  counts
                    ? counts.reporting_enabled
                      ? counts.last_upload_ms
                        ? counts.last_upload_ok
                          ? "OK"
                          : "Failed"
                        : "Pending"
                      : "Disabled"
                    : "—"
                }
              />
              <Param
                label="Last upload"
                value={counts?.last_upload_ms ? new Date(counts.last_upload_ms).toLocaleTimeString() : "Never"}
              />
              {counts?.source_error && <p className="source-error">{counts.source_error}</p>}
              <p className="muted">Counts reset daily at local midnight. Open Diagnostics for the live sensor view.</p>
            </div>
          </section>
        )}

        {tab === "diagnostics" && (
        <>
        <section className="command-bar" aria-label="Primary controls">
          <div className="actions">
            <div className="action-group">
              <strong>Live</strong>
              <button onClick={() => setCount(0)}>Set Count 0</button>
              <button disabled={!editorSnapshot} onClick={() => { setEditorSnapshot(null); setEditorMode("live"); }}>Live View</button>
            </div>
            <div className="action-group">
              <strong>Setup</strong>
              <button onClick={captureMask}><ResponsiveLabel full="Zero Mask" short="Zero Mask" /></button>
              <button onClick={captureRoomSnapshot}><ResponsiveLabel full="Capture Room" short="Capture Room" /></button>
              <button disabled={!roomSnapshot} onClick={() => { if (roomSnapshot) { setEditorSnapshot(roomSnapshot); setEditorMode("room"); } }}><ResponsiveLabel full="Use Room" short="Use Room" /></button>
              <button onClick={() => { setEditorSnapshot(snapshot); setEditorMode("frozen"); }}><ResponsiveLabel full="Freeze Frame" short="Freeze Frame" /></button>
              <button onClick={() => setDraftPolygon([])}>Clear Draft</button>
              <button disabled={!roomSnapshot} onClick={clearRoomSnapshot}><ResponsiveLabel full="Clear Room" short="Clear Room" /></button>
            </div>
            <input
              ref={importInputRef}
              className="hidden-file"
              type="file"
              accept="application/json,.json"
              onChange={(event) => importConfigFile(event.target.files?.[0])}
            />
          </div>
        </section>

        <section className="dashboard-grid">
          <div className="canvas-panel">
            <div className="canvas-head">
              <div>
                <h2>Top-down lidar view</h2>
                <p>Click the canvas to draft zone polygons.</p>
              </div>
              <div className="canvas-legend" aria-label="Canvas legend">
                <span><i className="legend-dot points" />Points</span>
                <span><i className="legend-dot zones" />Zones</span>
                <span><i className="legend-dot tracks" />Tracks</span>
              </div>
            </div>
            <div className="canvas-stage">
            <LidarCanvas
              snapshot={displaySnapshot}
              zones={config?.zones ?? []}
              selectedZone={activeZone?.id ?? null}
              draftPolygon={draftPolygon}
              onCanvasClick={addDraftPoint}
            />
              {displaySnapshot.points.length === 0 && displaySnapshot.tracks.length === 0 && (
                <div className="canvas-empty" aria-hidden="true">
                  <strong>No lidar points yet</strong>
                  <span>Waiting for replay or serial input.</span>
                </div>
              )}
            </div>
          </div>

          <aside className="inspector">
            <div className="metric primary">
              <span>Room Occupancy</span>
              <strong>{snapshot.occupancy_count}</strong>
            </div>
            <div className="metric-row">
              <div className="metric"><span>Tracks</span><strong>{snapshot.tracks.length}</strong></div>
              <div className="metric"><span>Packets</span><strong>{snapshot.packets}</strong></div>
            </div>
            <div className="panel-section">
              <h2>Tracking</h2>
              <Param label="Algorithm" value={config?.tracking.algorithm ?? "euclidean_cluster"} />
              <Param label="Cluster radius" value={`${config?.tracking.cluster_radius_m ?? 0} m`} />
              <Param label="Grid cell" value={`${config?.tracking.grid_cell_size_m ?? 0} m`} />
              <Param label="Min points" value={config?.tracking.min_points ?? 0} />
              <Param label="Association" value={`${config?.tracking.max_association_distance_m ?? 0} m`} />
              <Param label="Clusters" value={snapshot.tracking_diagnostics.clusters_last} />
              <Param label="Foreground" value={snapshot.tracking_diagnostics.foreground_points_last} />
              <Param label="Created tracks" value={snapshot.tracking_diagnostics.tracks_created_total} />
              <Param label="Expired tracks" value={snapshot.tracking_diagnostics.tracks_expired_total} />
            </div>
            <div className="panel-section">
              <h2>Replay</h2>
              <div className="replay-controls">
                <button onClick={() => replayCommand(snapshot.replay_paused ? "resume" : "pause")}>
                  {snapshot.replay_paused ? "Resume" : "Pause"}
                </button>
                <button onClick={() => replayCommand("stop")}>Stop</button>
                <label>
                  Seek s
                  <input
                    type="number"
                    min="0"
                    value={seekSeconds}
                    onChange={(event) => setSeekSeconds(Number(event.target.value))}
                  />
                </label>
                <button onClick={() => replayCommand("seek", { seconds: seekSeconds })}>Seek</button>
                <button className="wide" disabled={analysisRunning} onClick={runReplayAnalysis}>
                  {analysisRunning ? "Analyzing..." : "Analyze Replay"}
                </button>
              </div>
              {analysis && (
                <div className="analysis-grid">
                  <Param label="Frames" value={analysis.frames} />
                  <Param label="Events" value={analysis.events} />
                  <Param label="Final count" value={analysis.occupancy_count} />
                  <Param label="Speed" value={`${analysis.effective_replay_x.toFixed(1)}x`} />
                  <Param label="Last tracks" value={analysis.tracks_last} />
                  <Param label="Decoded points" value={analysis.decoded_points.toLocaleString()} />
                  <Param label="Clusters last" value={analysis.tracking_diagnostics.clusters_last} />
                  <Param label="Created tracks" value={analysis.tracking_diagnostics.tracks_created_total} />
                  <Param label="Expired tracks" value={analysis.tracking_diagnostics.tracks_expired_total} />
                </div>
              )}
            </div>
            <div className="panel-section">
              <h2>Recording</h2>
              <div className="recording-controls">
                <label>
                  Output file
                  <input value={recordingPath} onChange={(event) => setRecordingPath(event.target.value)} />
                </label>
                <button disabled={snapshot.recording_active || !recordingPath.trim()} onClick={startRecording}>Start</button>
                <button disabled={!snapshot.recording_active} onClick={stopRecording}>Stop</button>
              </div>
              <div className="param">
                <span>{snapshot.recording_active ? "Active" : "Idle"}</span>
                <strong>{snapshot.recorded_packets.toLocaleString()} packets</strong>
              </div>
              {snapshot.recording_error && <p className="source-error">{snapshot.recording_error}</p>}
              {snapshot.recording_path && <p className="muted">{snapshot.recording_path}</p>}
            </div>
            <div className="panel-section">
              <h2>Recent Events</h2>
              <div className="param">
                <span>Total</span>
                <strong>{snapshot.count_events_total.toLocaleString()}</strong>
              </div>
              <button className="wide" onClick={exportEvents}>Export Events</button>
              <button className="wide" onClick={clearEvents}>Clear Events</button>
              <div className="events">
                {snapshot.events.slice(-8).reverse().map((event) => {
                  const manual = event.source === "manual";
                  return (
                    <div className="event" key={`${event.track_id}-${event.counter_id}-${event.at_ms}`}>
                      <span>{manual ? "SET" : event.delta > 0 ? "IN" : "OUT"}</span>
                      <strong>{event.count_after}</strong>
                      <small>{manual ? `manual ${event.delta >= 0 ? "+" : ""}${event.delta}` : `track ${event.track_id}`}</small>
                    </div>
                  );
                })}
                {snapshot.events.length === 0 && <p className="muted">No counter events yet</p>}
              </div>
            </div>
          </aside>
        </section>
        </>
        )}

        {tab === "config" && (
        <section className="lower-grid">
          <div className="tool-panel">
            <div className="panel-title">
              <h2>Zones</h2>
              <button onClick={() => setSelectedZone(null)}>Clear Selection</button>
            </div>
            <div className="setup-state">
              <span>Canvas</span>
              <strong>{canvasMode === "room" ? "Room Snapshot" : canvasMode === "frozen" ? "Frozen Frame" : "Live"}</strong>
            </div>
            <div className="zone-editor">
              <label>
                Zone name
                <input value={draftZoneName} onChange={(event) => setDraftZoneName(event.target.value)} />
              </label>
              <div className="button-row">
                <button onClick={() => setDraftPolygon((points) => points.slice(0, -1))}>Undo Point</button>
                <button onClick={saveDraftZone}>Save Polygon</button>
              </div>
              <p className="muted">{draftPolygon.length} draft points. Click the canvas to add points.</p>
            </div>
            <div className="zone-list">
              {(config?.zones ?? []).map((zone) => (
                <button
                  className={selectedZone === zone.id ? "selected" : ""}
                  key={zone.id}
                  onClick={() => setSelectedZone(zone.id)}
                >
                  <strong>{zone.name}</strong>
                  <span>{zone.polygon.length} points</span>
                </button>
              ))}
              {(config?.zones.length ?? 0) === 0 && <p className="muted">No zones configured yet.</p>}
            </div>
            <button className="danger" disabled={!selectedZone} onClick={deleteSelectedZone}>Delete Selected Zone</button>
          </div>

          <div className="tool-panel">
            <div className="panel-title">
              <h2>Counters</h2>
            </div>
            <div className="counter-editor">
              <label>
                Counter name
                <input value={counterName} onChange={(event) => setCounterName(event.target.value)} />
              </label>
              <label>
                Sequence
                <div className="sequence-preview">
                  {counterSequenceLabels.length > 0
                    ? counterSequenceLabels.map((name, idx) => (
                      <span key={`${counterSequence[idx]}-${idx}`}>{name}</span>
                    ))
                    : <em>No zones selected</em>}
                </div>
              </label>
              <div className="zone-palette">
                {(config?.zones ?? []).map((zone) => (
                  <button key={zone.id} type="button" onClick={() => addCounterZone(zone.id)}>
                    {zone.name || zone.id}
                  </button>
                ))}
              </div>
              <div className="button-row">
                <button disabled={counterSequence.length === 0} onClick={undoCounterZone}>Undo Step</button>
                <button disabled={counterSequence.length === 0} onClick={() => setCounterSequence([])}>Clear Sequence</button>
              </div>
              <label>
                Delta
                <select value={counterDelta} onChange={(event) => setCounterDelta(Number(event.target.value))}>
                  <option value={1}>+1 enter</option>
                  <option value={-1}>-1 exit</option>
                </select>
              </label>
              <button onClick={saveCounter}>Save Counter</button>
            </div>
            <div className="counter-list">
              {(config?.counters ?? []).map((counter) => (
                <div className="counter-item" key={counter.id}>
                  <span>{counter.name}</span>
                  <strong>{counter.sequence.map((zoneId) => zoneNameById.get(zoneId) ?? zoneId).join(" -> ")} = {counter.delta > 0 ? "+1" : "-1"}</strong>
                  <button onClick={() => deleteCounter(counter.id)}>Delete</button>
                </div>
              ))}
              {(config?.counters.length ?? 0) === 0 && <p className="muted">No counters configured yet.</p>}
            </div>
          </div>

          <div className="tool-panel">
            <div className="panel-title">
              <h2>Source Setup</h2>
            </div>
            {config && (
              <div className="source-editor">
                <label>
                  Mode
                  <select
                    value={config.source.kind}
                    onChange={(event) => editSource({ kind: event.target.value as SourceConfig["kind"] })}
                  >
                    <option value="replay">Replay file</option>
                    <option value="serial">Live serial</option>
                  </select>
                </label>
                <label>
                  Replay file
                  <input
                    value={config.source.path ?? ""}
                    onChange={(event) => editSource({ path: event.target.value || null })}
                  />
                </label>
                <label>
                  Replay speed
                  <input
                    type="number"
                    min="0.01"
                    step="0.1"
                    value={config.source.speed}
                    onChange={(event) => editSource({ speed: Number(event.target.value) })}
                  />
                </label>
                <label>
                  Serial port
                  <input
                    value={config.source.serial_port}
                    onChange={(event) => editSource({ serial_port: event.target.value })}
                  />
                </label>
                <label>
                  Baud
                  <input
                    type="number"
                    min="9600"
                    step="1"
                    value={config.source.baud}
                    onChange={(event) => editSource({ baud: Number(event.target.value) })}
                  />
                </label>
                <label className="checkbox-row">
                  <input
                    type="checkbox"
                    checked={config.source.loop_replay}
                    onChange={(event) => editSource({ loop_replay: event.target.checked })}
                  />
                  Loop replay
                </label>
                <button onClick={saveSource}>Save & Restart Source</button>
              </div>
            )}
          </div>

          <div className="tool-panel">
            <div className="panel-title">
              <h2>Mask Setup</h2>
              <span className="cell-count">{config?.mask.cells.length ?? 0} cells</span>
            </div>
            {config && (
              <div className="mask-editor">
                <label className="checkbox-row">
                  <input
                    type="checkbox"
                    checked={config.mask.enabled}
                    onChange={(event) => updateMask({ enabled: event.target.checked })}
                  />
                  Enabled
                </label>
                <label>
                  Cell size m
                  <input
                    type="number"
                    min="0.02"
                    step="0.01"
                    value={config.mask.cell_size_m}
                    onChange={(event) => updateMask({ cell_size_m: Number(event.target.value) })}
                  />
                </label>
                <label>
                  Tolerance m
                  <input
                    type="number"
                    min="0"
                    step="0.01"
                    value={config.mask.tolerance_m}
                    onChange={(event) => updateMask({ tolerance_m: Number(event.target.value) })}
                  />
                </label>
                <div className="button-row">
                  <button onClick={captureMask}>Capture Mask</button>
                  <button onClick={clearMask}>Clear Mask</button>
                </div>
              </div>
            )}
          </div>

          <div className="tool-panel">
            <div className="panel-title">
              <h2>Sensor Filter</h2>
            </div>
            {config && (
              <div className="sensor-editor">
                <label>
                  Min distance m
                  <input
                    type="number"
                    min="0"
                    step="0.05"
                    value={config.sensor.min_distance_m}
                    onChange={(event) => updateSensor({ min_distance_m: Number(event.target.value) })}
                  />
                </label>
                <label>
                  Max distance m
                  <input
                    type="number"
                    min="0.1"
                    step="0.1"
                    value={config.sensor.max_distance_m}
                    onChange={(event) => updateSensor({ max_distance_m: Number(event.target.value) })}
                  />
                </label>
                <label>
                  Min height m
                  <input
                    type="number"
                    step="0.05"
                    value={config.sensor.min_z_m}
                    onChange={(event) => updateSensor({ min_z_m: Number(event.target.value) })}
                  />
                </label>
                <label>
                  Max height m
                  <input
                    type="number"
                    step="0.05"
                    value={config.sensor.max_z_m}
                    onChange={(event) => updateSensor({ max_z_m: Number(event.target.value) })}
                  />
                </label>
                <label>
                  Frame ms
                  <input
                    type="number"
                    min="1"
                    step="10"
                    value={config.sensor.frame_ms}
                    onChange={(event) => updateSensor({ frame_ms: Number(event.target.value) })}
                  />
                </label>
              </div>
            )}
          </div>

          <div className="tool-panel">
            <div className="panel-title">
              <h2>Tracking Setup</h2>
            </div>
            {config && (
              <div className="tracking-editor">
                <label>
                  Algorithm
                  <select
                    value={config.tracking.algorithm}
                    onChange={(event) => updateTracking({ algorithm: event.target.value })}
                  >
                    <option value="euclidean_cluster">Euclidean cluster</option>
                    <option value="grid_occupancy">Grid occupancy</option>
                  </select>
                </label>
                <label>
                  Cluster radius m
                  <input
                    type="number"
                    min="0.05"
                    step="0.05"
                    value={config.tracking.cluster_radius_m}
                    onChange={(event) => updateTracking({ cluster_radius_m: Number(event.target.value) })}
                  />
                </label>
                <label>
                  Grid cell m
                  <input
                    type="number"
                    min="0.05"
                    step="0.05"
                    value={config.tracking.grid_cell_size_m}
                    onChange={(event) => updateTracking({ grid_cell_size_m: Number(event.target.value) })}
                  />
                </label>
                <label>
                  Min points
                  <input
                    type="number"
                    min="1"
                    step="1"
                    value={config.tracking.min_points}
                    onChange={(event) => updateTracking({ min_points: Number(event.target.value) })}
                  />
                </label>
                <label>
                  Max points
                  <input
                    type="number"
                    min="1"
                    step="1"
                    value={config.tracking.max_points}
                    onChange={(event) => updateTracking({ max_points: Number(event.target.value) })}
                  />
                </label>
                <label>
                  Association m
                  <input
                    type="number"
                    min="0.05"
                    step="0.05"
                    value={config.tracking.max_association_distance_m}
                    onChange={(event) => updateTracking({ max_association_distance_m: Number(event.target.value) })}
                  />
                </label>
                <label>
                  Track timeout ms
                  <input
                    type="number"
                    min="1"
                    step="50"
                    value={config.tracking.track_timeout_ms}
                    onChange={(event) => updateTracking({ track_timeout_ms: Number(event.target.value) })}
                  />
                </label>
                <label>
                  Sequence timeout ms
                  <input
                    type="number"
                    min="1"
                    step="100"
                    value={config.tracking.sequence_timeout_ms}
                    onChange={(event) => updateTracking({ sequence_timeout_ms: Number(event.target.value) })}
                  />
                </label>
                <label>
                  Counter debounce ms
                  <input
                    type="number"
                    min="0"
                    step="100"
                    value={config.tracking.counter_debounce_ms}
                    onChange={(event) => updateTracking({ counter_debounce_ms: Number(event.target.value) })}
                  />
                </label>
              </div>
            )}
          </div>

          <div className="tool-panel">
            <div className="panel-title">
              <h2>Server Reporting</h2>
            </div>
            {config && (
              <div className="reporting-editor">
                <label className="checkbox-row">
                  <input
                    type="checkbox"
                    checked={config.reporting.enabled}
                    onChange={(event) => updateReporting({ enabled: event.target.checked })}
                  />
                  Enabled (upload entries/exits to server)
                </label>
                <label>
                  Server URL
                  <input
                    value={config.reporting.url}
                    onChange={(event) => updateReporting({ url: event.target.value })}
                  />
                </label>
                <label>
                  API key (Bearer)
                  <input
                    type="password"
                    value={config.reporting.api_key}
                    onChange={(event) => updateReporting({ api_key: event.target.value })}
                  />
                </label>
                <label>
                  Device ID
                  <input
                    value={config.reporting.device_id}
                    onChange={(event) => updateReporting({ device_id: event.target.value })}
                  />
                </label>
                <label>
                  Upload interval (minutes)
                  <input
                    type="number"
                    min="1"
                    step="1"
                    value={config.reporting.interval_minutes}
                    onChange={(event) => updateReporting({ interval_minutes: Number(event.target.value) })}
                  />
                </label>
                <label>
                  Timezone (IANA, used for midnight reset)
                  <input
                    value={config.reporting.timezone}
                    onChange={(event) => updateReporting({ timezone: event.target.value })}
                  />
                </label>
              </div>
            )}
          </div>

          <div className="tool-panel config-panel">
            <div className="panel-title">
              <h2>Config JSON</h2>
              <div className="config-buttons">
                <button onClick={reloadConfig}>Reload</button>
                <button onClick={saveConfig}>Save</button>
                <button onClick={exportConfig}>Export</button>
                <button onClick={() => importInputRef.current?.click()}>Import</button>
              </div>
            </div>
            <textarea value={configText} onChange={(event) => setConfigText(event.target.value)} spellCheck={false} />
          </div>
        </section>
        )}

        {notice && <div className="toast" role="status" aria-live="polite">{notice}</div>}
      </main>
    </div>
  );
}

function Param({ label, value }: { label: string; value: React.ReactNode }) {
  return (
    <div className="param">
      <span>{label}</span>
      <strong>{value}</strong>
    </div>
  );
}

function ResponsiveLabel({ full, short }: { full: string; short: string }) {
  return (
    <>
      <span className="label-full">{full}</span>
      <span className="label-short">{short}</span>
    </>
  );
}

function LidarCanvas({
  snapshot,
  zones,
  selectedZone,
  draftPolygon,
  onCanvasClick,
}: {
  snapshot: RuntimeSnapshot;
  zones: Zone[];
  selectedZone: string | null;
  draftPolygon: Array<{ x: number; y: number }>;
  onCanvasClick: (point: { x: number; y: number }) => void;
}) {
  const ref = useRef<HTMLCanvasElement | null>(null);
  const viewRef = useRef({ width: 1, height: 1, cx: 0, cy: 0, scale: 1 });

  useEffect(() => {
    const canvas = ref.current;
    if (!canvas) return;

    const parent = canvas.parentElement;
    const width = parent?.clientWidth ?? 800;
    const height = parent?.clientHeight ?? 520;
    const dpr = window.devicePixelRatio || 1;
    canvas.width = Math.floor(width * dpr);
    canvas.height = Math.floor(height * dpr);
    canvas.style.width = `${width}px`;
    canvas.style.height = `${height}px`;

    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, width, height);
    ctx.fillStyle = "#071013";
    ctx.fillRect(0, 0, width, height);

    const range = 12;
    const scale = Math.min(width, height) / (range * 2.4);
    const cx = width / 2;
    const cy = height / 2;
    viewRef.current = { width, height, cx, cy, scale };

    ctx.strokeStyle = "#183138";
    ctx.lineWidth = 1;
    for (let m = -range; m <= range; m += 1) {
      ctx.beginPath();
      ctx.moveTo(cx + m * scale, 0);
      ctx.lineTo(cx + m * scale, height);
      ctx.stroke();
      ctx.beginPath();
      ctx.moveTo(0, cy + m * scale);
      ctx.lineTo(width, cy + m * scale);
      ctx.stroke();
    }

    ctx.strokeStyle = "#45c4b0";
    ctx.lineWidth = 1.5;
    ctx.beginPath();
    ctx.moveTo(cx - 10, cy);
    ctx.lineTo(cx + 10, cy);
    ctx.moveTo(cx, cy - 10);
    ctx.lineTo(cx, cy + 10);
    ctx.stroke();
    ctx.fillStyle = "#8aa0a6";
    ctx.font = "11px Inter, system-ui, sans-serif";
    ctx.textAlign = "left";
    ctx.fillText("lidar origin", cx + 12, cy - 8);
    ctx.fillText("+Y", cx + 8, Math.max(16, cy - 28));
    ctx.fillText("+X", Math.min(width - 28, cx + 28), cy - 8);

    for (const zone of zones) {
      if (zone.polygon.length < 2) continue;
      ctx.beginPath();
      zone.polygon.forEach((point, index) => {
        const sx = cx + point.x * scale;
        const sy = cy - point.y * scale;
        if (index === 0) ctx.moveTo(sx, sy);
        else ctx.lineTo(sx, sy);
      });
      ctx.closePath();
      ctx.fillStyle = zone.id === selectedZone ? "rgba(69, 196, 176, 0.22)" : "rgba(79, 124, 255, 0.14)";
      ctx.strokeStyle = zone.id === selectedZone ? "#45c4b0" : "#4f7cff";
      ctx.fill();
      ctx.stroke();
    }

    if (draftPolygon.length > 0) {
      ctx.beginPath();
      draftPolygon.forEach((point, index) => {
        const sx = cx + point.x * scale;
        const sy = cy - point.y * scale;
        if (index === 0) ctx.moveTo(sx, sy);
        else ctx.lineTo(sx, sy);
      });
      ctx.strokeStyle = "#f8d66d";
      ctx.lineWidth = 2;
      ctx.stroke();
      for (const point of draftPolygon) {
        ctx.fillStyle = "#f8d66d";
        ctx.beginPath();
        ctx.arc(cx + point.x * scale, cy - point.y * scale, 4, 0, Math.PI * 2);
        ctx.fill();
      }
    }

    for (const point of snapshot.points) {
      const sx = cx + point.x * scale;
      const sy = cy - point.y * scale;
      if (sx < 0 || sx > width || sy < 0 || sy > height) continue;
      const r = Math.max(0, Math.min(255, point.reflectivity * 2));
      ctx.fillStyle = `rgb(${r}, 196, ${255 - r})`;
      ctx.fillRect(sx, sy, 2, 2);
    }

    for (const track of snapshot.tracks) {
      const sx = cx + track.centroid.x * scale;
      const sy = cy - track.centroid.y * scale;
      ctx.fillStyle = "#f8d66d";
      ctx.beginPath();
      ctx.arc(sx, sy, 7, 0, Math.PI * 2);
      ctx.fill();
      ctx.fillStyle = "#10140f";
      ctx.font = "11px Inter, system-ui, sans-serif";
      ctx.textAlign = "center";
      ctx.fillText(String(track.id), sx, sy + 4);
    }
  }, [snapshot, zones, selectedZone, draftPolygon]);

  return (
    <canvas
      ref={ref}
      aria-label="Live lidar top-down view"
      onClick={(event) => {
        const rect = event.currentTarget.getBoundingClientRect();
        const { cx, cy, scale } = viewRef.current;
        onCanvasClick({
          x: (event.clientX - rect.left - cx) / scale,
          y: -(event.clientY - rect.top - cy) / scale,
        });
      }}
    />
  );
}

function snapshotFromPoints(points: Point[]): RuntimeSnapshot {
  return {
    ...emptySnapshot,
    mode: "room_snapshot",
    points,
    source_done: true,
    last_update_ms: Date.now(),
  };
}

function slugify(value: string) {
  return value
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-|-$/g, "") || "item";
}

function uniqueZoneId(base: string, zones: Zone[]) {
  const existing = new Set(zones.map((zone) => zone.id));
  if (!existing.has(base)) return base;
  for (let idx = 2; ; idx += 1) {
    const candidate = `${base}-${idx}`;
    if (!existing.has(candidate)) return candidate;
  }
}

function uniqueCounterId(base: string, counters: Counter[]) {
  const existing = new Set(counters.map((counter) => counter.id));
  if (!existing.has(base)) return base;
  for (let idx = 2; ; idx += 1) {
    const candidate = `${base}-${idx}`;
    if (!existing.has(candidate)) return candidate;
  }
}

function round2(value: number) {
  return Math.round(value * 100) / 100;
}

createRoot(document.getElementById("root")!).render(<App />);
