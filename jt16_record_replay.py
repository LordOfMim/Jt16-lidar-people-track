#!/usr/bin/env python3
import argparse
import gzip
import json
import math
import os
import serial
import struct
import threading
import time
from collections import deque
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlparse, parse_qs


# -----------------------------
# JT16 CONFIG
# -----------------------------

PORT = "/dev/ttyUSB0"
BAUD = 3_000_000

POINT_PACKET_LEN = 80
POINT_PREHEADER = bytes([0xEE, 0xFF, 0x01, 0x08, 0x00, 0x00])

MAX_POINTS = 250_000
MIN_DISTANCE_M = 0.20

WEB_HOST = "0.0.0.0"
WEB_PORT = 8080


# JT16 design angles.
# Replace with calibration/correction file later if available.
CHANNELS = [
    (1,   3.20, -0.15),
    (2,   3.20,  2.63),
    (3,   3.20,  5.35),
    (4,   3.22,  8.02),
    (5,   3.25, 10.64),
    (6,   3.30, 13.27),
    (7,   3.36, 15.91),
    (8,   3.43, 18.59),
    (9,  -2.60, 21.32),
    (10, -2.63, 24.01),
    (11, -2.67, 26.67),
    (12, -2.70, 29.30),
    (13, -2.76, 31.92),
    (14, -2.82, 34.58),
    (15, -2.91, 37.30),
    (16, -3.03, 40.08),
]


# -----------------------------
# SHARED REPLAY STATE
# -----------------------------

points_lock = threading.Lock()
points = deque(maxlen=MAX_POINTS)

stats_lock = threading.Lock()
stats = {
    "mode": "idle",
    "bytes_read": 0,
    "packets": 0,
    "points": 0,
    "bad_skips": 0,
    "last_packet_time": 0.0,
    "replay_time": 0.0,
    "replay_done": False,
}


# -----------------------------
# DECODER
# -----------------------------

def spherical_to_xyz(distance_m: float, azimuth_deg: float, vertical_deg: float):
    az = math.radians(azimuth_deg)
    el = math.radians(vertical_deg)

    horizontal = distance_m * math.cos(el)
    x = horizontal * math.sin(az)
    y = horizontal * math.cos(az)
    z = distance_m * math.sin(el)

    return x, y, z


def parse_point_packet(packet: bytes):
    if len(packet) != POINT_PACKET_LEN:
        return []

    if packet[:6] != POINT_PREHEADER:
        return []

    azimuth_raw = struct.unpack_from("<H", packet, 16)[0]
    base_azimuth_deg = azimuth_raw * 0.01

    decoded = []
    offset = 18

    for channel_no, horiz_offset_deg, vertical_deg in CHANNELS:
        dist_raw = struct.unpack_from("<H", packet, offset)[0]
        reflectivity = packet[offset + 2]
        offset += 3

        if dist_raw == 0:
            continue

        distance_m = dist_raw * 0.004

        if distance_m < MIN_DISTANCE_M:
            continue

        azimuth_deg = (base_azimuth_deg + horiz_offset_deg) % 360.0
        x, y, z = spherical_to_xyz(distance_m, azimuth_deg, vertical_deg)

        decoded.append({
            "x": round(x, 3),
            "y": round(y, 3),
            "z": round(z, 3),
            "d": round(distance_m, 3),
            "r": int(reflectivity),
            "c": int(channel_no),
        })

    return decoded


# -----------------------------
# RECORDING
# -----------------------------

def open_record_file(path: str):
    if path.endswith(".gz"):
        return gzip.open(path, "wt", encoding="utf-8")
    return open(path, "w", encoding="utf-8")


def open_read_file(path: str):
    if path.endswith(".gz"):
        return gzip.open(path, "rt", encoding="utf-8")
    return open(path, "r", encoding="utf-8")


def record_packets(out_path: str, minutes: float | None, port: str, baud: int):
    print(f"[record] Opening {port} @ {baud}")
    print(f"[record] Writing to: {out_path}")

    ser = serial.Serial(
        port=port,
        baudrate=baud,
        bytesize=serial.EIGHTBITS,
        parity=serial.PARITY_NONE,
        stopbits=serial.STOPBITS_ONE,
        timeout=0.05,
        rtscts=False,
        dsrdtr=False,
        xonxoff=False,
    )

    start_wall = time.time()
    stop_after_seconds = None if minutes is None else minutes * 60.0

    buf = bytearray()
    packets_written = 0
    points_decoded = 0
    bytes_read = 0
    bad_skips = 0
    last_print = time.time()

    metadata = {
        "type": "metadata",
        "format": "jt16-jsonl-raw-packets-v1",
        "created_unix": start_wall,
        "port": port,
        "baud": baud,
        "packet_len": POINT_PACKET_LEN,
        "preheader_hex": POINT_PREHEADER.hex(),
        "min_distance_m": MIN_DISTANCE_M,
        "channels": CHANNELS,
    }

    try:
        with open_record_file(out_path) as f:
            f.write(json.dumps(metadata) + "\n")
            f.flush()

            while True:
                now = time.time()
                elapsed = now - start_wall

                if stop_after_seconds is not None and elapsed >= stop_after_seconds:
                    print("[record] Duration reached. Stopping.")
                    break

                chunk = ser.read(65536)

                if chunk:
                    buf.extend(chunk)
                    bytes_read += len(chunk)

                if len(buf) > 1_000_000:
                    bad_skips += len(buf) - POINT_PACKET_LEN
                    del buf[:-POINT_PACKET_LEN]

                while True:
                    idx = buf.find(POINT_PREHEADER)

                    if idx < 0:
                        if len(buf) > 16:
                            bad_skips += len(buf) - 16
                            del buf[:-16]
                        break

                    if idx > 0:
                        bad_skips += idx
                        del buf[:idx]

                    if len(buf) < POINT_PACKET_LEN:
                        break

                    packet = bytes(buf[:POINT_PACKET_LEN])
                    del buf[:POINT_PACKET_LEN]

                    decoded = parse_point_packet(packet)
                    if not decoded:
                        continue

                    rel_time = time.time() - start_wall

                    row = {
                        "type": "packet",
                        "t": round(rel_time, 6),
                        "packet_hex": packet.hex(),
                    }

                    f.write(json.dumps(row) + "\n")

                    packets_written += 1
                    points_decoded += len(decoded)

                if now - last_print >= 1.0:
                    mb = bytes_read / 1_000_000
                    print(
                        f"[record] {elapsed:7.1f}s | "
                        f"packets={packets_written} | "
                        f"points={points_decoded} | "
                        f"read={mb:.1f} MB | "
                        f"bad_skips={bad_skips}"
                    )
                    f.flush()
                    last_print = now

    except KeyboardInterrupt:
        print("\n[record] Ctrl+C received. Stopping.")
    finally:
        ser.close()

    print("[record] Done.")
    print(f"[record] File: {out_path}")
    print(f"[record] Packets: {packets_written}")
    print(f"[record] Points decoded during record: {points_decoded}")
    print(f"[record] Bytes read from serial: {bytes_read}")
    print(f"[record] Bad skipped bytes: {bad_skips}")


# -----------------------------
# REPLAY
# -----------------------------

def load_recording(path: str):
    packets = []
    metadata = None

    print(f"[replay] Loading: {path}")

    with open_read_file(path) as f:
        for line_no, line in enumerate(f, start=1):
            line = line.strip()
            if not line:
                continue

            try:
                row = json.loads(line)
            except json.JSONDecodeError:
                print(f"[replay] Skipping invalid JSON line {line_no}")
                continue

            row_type = row.get("type")

            if row_type == "metadata":
                metadata = row
                continue

            if row_type == "packet":
                t = float(row["t"])
                packet = bytes.fromhex(row["packet_hex"])
                packets.append((t, packet))

    if not packets:
        raise RuntimeError("No packets found in recording.")

    duration = packets[-1][0] - packets[0][0]
    print(f"[replay] Loaded packets: {len(packets)}")
    print(f"[replay] Duration: {duration:.2f}s")

    return metadata, packets


def replay_worker(path: str, speed: float, loop: bool, clear_on_loop: bool):
    metadata, packets = load_recording(path)

    with stats_lock:
        stats["mode"] = "replay"
        stats["replay_done"] = False
        stats["packets"] = 0
        stats["points"] = 0
        stats["last_packet_time"] = time.time()
        stats["replay_time"] = 0.0

    print(f"[replay] Speed: {speed}x")
    print(f"[replay] Loop: {loop}")

    while True:
        replay_start_wall = time.time()
        first_packet_t = packets[0][0]
        previous_packet_t = first_packet_t

        if clear_on_loop:
            with points_lock:
                points.clear()

        for packet_t, packet in packets:
            delay = (packet_t - previous_packet_t) / max(speed, 0.001)
            previous_packet_t = packet_t

            if delay > 0:
                time.sleep(delay)

            decoded = parse_point_packet(packet)

            if decoded:
                with points_lock:
                    points.extend(decoded)

                with stats_lock:
                    stats["packets"] += 1
                    stats["points"] += len(decoded)
                    stats["last_packet_time"] = time.time()
                    stats["replay_time"] = packet_t - first_packet_t

        if not loop:
            break

        print("[replay] Loop restart.")

    with stats_lock:
        stats["replay_done"] = True

    print("[replay] Done.")


# -----------------------------
# WEB UI
# -----------------------------

HTML = r"""
<!doctype html>
<html>
<head>
  <meta charset="utf-8">
  <title>JT16 Replay Point Cloud</title>
  <style>
    body {
      margin: 0;
      background: #101216;
      color: #e8e8e8;
      font-family: system-ui, -apple-system, BlinkMacSystemFont, sans-serif;
      overflow: hidden;
    }

    #bar {
      height: 48px;
      display: flex;
      align-items: center;
      gap: 24px;
      padding: 0 16px;
      background: #181b21;
      border-bottom: 1px solid #2a2e38;
      font-size: 14px;
    }

    #canvas {
      display: block;
      width: 100vw;
      height: calc(100vh - 48px);
      background: #0b0d11;
    }

    .muted {
      color: #999;
    }

    input {
      width: 80px;
      background: #0b0d11;
      color: #e8e8e8;
      border: 1px solid #444;
      border-radius: 4px;
      padding: 4px;
    }
  </style>
</head>
<body>
  <div id="bar">
    <strong>JT16 Replay</strong>
    <span id="status" class="muted">connecting...</span>
    <span>Shown: <span id="shown">0</span></span>
    <span>Total decoded: <span id="total">0</span></span>
    <span>Packets: <span id="packets">0</span></span>
    <span>Replay t: <span id="replayTime">0.0</span>s</span>
    <span>Range ±<input id="range" value="20"> m</span>
    <span>Refresh <input id="refresh" value="100"> ms</span>
  </div>

  <canvas id="canvas"></canvas>

<script>
const canvas = document.getElementById("canvas");
const ctx = canvas.getContext("2d");

const statusEl = document.getElementById("status");
const shownEl = document.getElementById("shown");
const totalEl = document.getElementById("total");
const packetsEl = document.getElementById("packets");
const replayTimeEl = document.getElementById("replayTime");
const rangeInput = document.getElementById("range");
const refreshInput = document.getElementById("refresh");

let currentPoints = [];

function resize() {
  const dpr = window.devicePixelRatio || 1;
  canvas.width = Math.floor(window.innerWidth * dpr);
  canvas.height = Math.floor((window.innerHeight - 48) * dpr);
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
}
window.addEventListener("resize", resize);
resize();

function drawGrid(cx, cy, scale, rangeM, width, height) {
  ctx.strokeStyle = "#20242d";
  ctx.lineWidth = 1;

  const step = 1;
  for (let m = -rangeM; m <= rangeM; m += step) {
    const x = cx + m * scale;
    ctx.beginPath();
    ctx.moveTo(x, 0);
    ctx.lineTo(x, height);
    ctx.stroke();

    const y = cy + m * scale;
    ctx.beginPath();
    ctx.moveTo(0, y);
    ctx.lineTo(width, y);
    ctx.stroke();
  }

  ctx.strokeStyle = "#3c4250";

  ctx.beginPath();
  ctx.moveTo(0, cy);
  ctx.lineTo(width, cy);
  ctx.stroke();

  ctx.beginPath();
  ctx.moveTo(cx, 0);
  ctx.lineTo(cx, height);
  ctx.stroke();

  ctx.fillStyle = "#ffffff";
  ctx.beginPath();
  ctx.arc(cx, cy, 4, 0, Math.PI * 2);
  ctx.fill();
}

function colorForReflectivity(r) {
  const v = Math.max(0, Math.min(255, r * 2));
  return `rgb(${v}, ${180}, ${255 - v})`;
}

function draw() {
  const width = window.innerWidth;
  const height = window.innerHeight - 48;

  ctx.clearRect(0, 0, width, height);

  const rangeM = Math.max(1, Number(rangeInput.value) || 20);
  const scale = Math.min(width, height) / (rangeM * 2.2);

  const cx = width / 2;
  const cy = height / 2;

  drawGrid(cx, cy, scale, rangeM, width, height);

  for (const p of currentPoints) {
    const sx = cx + p.x * scale;
    const sy = cy - p.y * scale;

    if (sx < 0 || sx > width || sy < 0 || sy > height) continue;

    ctx.fillStyle = colorForReflectivity(p.r || 0);
    ctx.fillRect(sx, sy, 1.5, 1.5);
  }

  shownEl.textContent = currentPoints.length;
}

async function fetchPoints() {
  try {
    const res = await fetch("/points?limit=60000");
    const payload = await res.json();

    currentPoints = payload.points || [];

    totalEl.textContent = payload.stats.points;
    packetsEl.textContent = payload.stats.packets;
    replayTimeEl.textContent = Number(payload.stats.replay_time || 0).toFixed(1);

    if (payload.stats.replay_done) {
      statusEl.textContent = "replay done";
      statusEl.style.color = "#FFCC66";
    } else {
      const age = Date.now() / 1000 - payload.stats.last_packet_time;
      if (age < 1.0) {
        statusEl.textContent = "replaying";
        statusEl.style.color = "#7CFF9B";
      } else {
        statusEl.textContent = "waiting";
        statusEl.style.color = "#FFCC66";
      }
    }

    draw();
  } catch (e) {
    statusEl.textContent = "connection error";
    statusEl.style.color = "#FF6666";
  }

  const refresh = Math.max(50, Number(refreshInput.value) || 100);
  setTimeout(fetchPoints, refresh);
}

fetchPoints();
</script>
</body>
</html>
"""


class Handler(BaseHTTPRequestHandler):
    def _send(self, content, content_type="text/plain", status=200):
        if isinstance(content, str):
            content = content.encode("utf-8")

        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(content)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(content)

    def do_GET(self):
        parsed = urlparse(self.path)

        if parsed.path == "/":
            self._send(HTML, "text/html")
            return

        if parsed.path == "/points":
            query = parse_qs(parsed.query)
            limit = int(query.get("limit", ["60000"])[0])

            with points_lock:
                pts = list(points)[-limit:]

            with stats_lock:
                st = dict(stats)

            payload = {
                "points": pts,
                "stats": st,
            }

            self._send(json.dumps(payload), "application/json")
            return

        self._send("not found", "text/plain", status=404)

    def log_message(self, fmt, *args):
        return


def start_web_server(host: str, port: int):
    server = ThreadingHTTPServer((host, port), Handler)

    print(f"[web] Open locally: http://127.0.0.1:{port}")
    print(f"[web] Bound to: {host}:{port}")
    print("[web] Ctrl+C to stop")

    try:
        server.serve_forever()
    except KeyboardInterrupt:
        print("\n[web] stopping")


# -----------------------------
# CLI
# -----------------------------

def main():
    parser = argparse.ArgumentParser(
        description="JT16 recorder/replay tool. Records raw packets and replays them through a browser viewer."
    )

    sub = parser.add_subparsers(dest="command", required=True)

    rec = sub.add_parser("record", help="Record raw JT16 packets from serial.")
    rec.add_argument("--out", required=True, help="Output file, recommended: recording.jt16.jsonl.gz")
    rec.add_argument("--minutes", type=float, default=None, help="Optional recording duration in minutes.")
    rec.add_argument("--port", default=PORT, help=f"Serial port. Default: {PORT}")
    rec.add_argument("--baud", type=int, default=BAUD, help=f"Serial baud rate. Default: {BAUD}")

    rep = sub.add_parser("replay", help="Replay recorded JT16 packets in browser viewer.")
    rep.add_argument("--in", dest="infile", required=True, help="Input recording file.")
    rep.add_argument("--speed", type=float, default=1.0, help="Replay speed. Example: 1.0, 2.0, 0.5")
    rep.add_argument("--loop", action="store_true", help="Loop replay forever.")
    rep.add_argument("--keep-points-on-loop", action="store_true", help="Do not clear point buffer when looping.")
    rep.add_argument("--host", default=WEB_HOST, help=f"Web bind host. Default: {WEB_HOST}")
    rep.add_argument("--web-port", type=int, default=WEB_PORT, help=f"Web port. Default: {WEB_PORT}")

    args = parser.parse_args()

    if args.command == "record":
        record_packets(args.out, args.minutes, args.port, args.baud)

    elif args.command == "replay":
        if not os.path.exists(args.infile):
            raise FileNotFoundError(args.infile)

        t = threading.Thread(
            target=replay_worker,
            args=(args.infile, args.speed, args.loop, not args.keep_points_on_loop),
            daemon=True,
        )
        t.start()

        start_web_server(args.host, args.web_port)


if __name__ == "__main__":
    main()
