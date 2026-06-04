# JT16 Lidar People Counter

Edge app for viewing JT16 lidar data and building toward room occupancy
counting on a Jetson Orin Nano.

The production direction is a Rust backend with a React/Vite frontend. The old
Python scripts are kept as reference tools for live viewing and recording
format compatibility.

## Current Production App

Install Rust on the target machine, then run:

```bash
cargo run -p jt16-counter -- serve --config config/default.json
```

This workspace also supports a local Rust install under `.cargo/` and
`.rustup/`. If you use that, prefix commands with:

```bash
RUSTUP_HOME=$PWD/.rustup CARGO_HOME=$PWD/.cargo .cargo/bin/cargo test
```

The backend serves API routes under `/api` and the built frontend from
`frontend/dist`.

Frontend development:

```bash
cd frontend
npm install
npm run dev
```

Build the frontend for the backend to serve:

```bash
cd frontend
npm run build
```

Useful backend checks:

```bash
cargo run -p jt16-counter -- check-config --config config/default.json
cargo run -p jt16-counter -- analyze-replay --config config/default.json --recording recording_5m.jt16.jsonl.gz
cargo test
```

`analyze-replay` runs a recording through the same mask, tracking, and counter
pipeline used by the web service, without sleeping in real time. It prints JSON
with decoded point volume, frame count, final tracks, uncapped count-event
totals, final occupancy, and effective replay speed, which makes it useful for tuning configs
and comparing tracking parameters.

Build a release binary for Jetson:

```bash
cargo build --release -p jt16-counter
```

Install as a systemd service on the Orin:

```bash
sudo bash deploy/install-jetson.sh
sudo systemctl restart jt16-counter
sudo journalctl -u jt16-counter -f
```

The service user is added to `dialout` so it can open USB serial devices such
as `/dev/ttyUSB0`.

Important API routes:

- `GET /api/status`: live runtime snapshot with count, points, tracks, events, source errors, and recording errors.
- `GET /api/config`: current import/exportable config JSON.
- `PUT /api/config`: validate, replace, and persist config JSON.
- `POST /api/mask/capture`: capture the current frame as the zero/background mask.
- `POST /api/mask/clear`: disable and remove the saved zero/background mask.
- `POST /api/room-snapshot/capture`, `/clear`: save or remove a persisted room snapshot for zone editing.
- `POST /api/count/set`: manually set persisted non-negative room occupancy count.
- `POST /api/source/restart`: restart live serial or replay input after source config changes.
- `POST /api/recording/start`, `/stop`: write compatible `.jt16.jsonl.gz` packet recordings.
- `GET /api/events/export`: export persisted count events for audit and tuning.
- `POST /api/events/clear`: clear persisted and live count-event history before a new calibration run.
- `POST /api/replay/pause`, `/resume`, `/stop`, `/seek`: replay test-run controls.
- `POST /api/analyze/replay`: run the configured recording through the counting pipeline and return tuning metrics.

The frontend includes:

- Live occupancy dashboard and lidar canvas.
- Canvas-click polygon drafting for zones from live or frozen room snapshots.
- Persisted room snapshot capture for repeatable zone editing after reloads or config import/export.
- Ordered counter creation by clicking named zones; stable zone IDs are stored internally.
- Config JSON import/export through the backend endpoints and browser file controls.
- Live serial/replay source setup with explicit source restart.
- Mask enable, cell size, tolerance, capture, and clear controls.
- Sensor distance/height/frame filters and full tracking parameter controls.
- Tracking diagnostics for cluster count, foreground volume, and track churn.
- Packet recording controls for collecting doorway tuning runs from the web app.
- Persisted count-event export and clearing for auditing entry/exit decisions and manual corrections.
- Replay pause/resume/stop/seek controls.
- Replay analysis metrics and tracking diagnostics for config tuning directly in the browser.

## Reference Python Tools

```bash
python3 -m venv .venv
source .venv/bin/activate
python -m pip install -r requirements.txt
```

Live sensor view:

```bash
python live_jt16_web.py --port /dev/ttyUSB0
```

Open `http://127.0.0.1:8080`.

Use `--port`, `--baud`, `--host`, and `--web-port` if your local machine needs
different settings.

Replay a recording:

```bash
python jt16_record_replay.py replay --in recording_5m.jt16.jsonl.gz --speed 1
```

Open `http://127.0.0.1:8080`.

Record a new capture:

```bash
python jt16_record_replay.py record --out recording_new.jt16.jsonl.gz --minutes 5 --port /dev/ttyUSB0
```

Recordings use compressed JSONL files ending in `.jt16.jsonl.gz`.
