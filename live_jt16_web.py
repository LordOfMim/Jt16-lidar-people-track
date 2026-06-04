#!/usr/bin/env python3
import argparse
import json
import math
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

# Keep last N decoded points in memory.
MAX_POINTS = 250_000

# Ignore very close noise.
MIN_DISTANCE_M = 0.20

# Browser server.
WEB_HOST = "0.0.0.0"
WEB_PORT = 8080


# JT16 design angles.
# Replace later with your actual angle correction file for better accuracy.
CHANNELS = [
    # channel, horizontal offset deg, vertical angle deg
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
# SHARED STATE
# -----------------------------

points_lock = threading.Lock()
points = deque(maxlen=MAX_POINTS)

stats_lock = threading.Lock()
stats = {
    "bytes_read": 0,
    "packets": 0,
    "points": 0,
    "bad_skips": 0,
    "last_packet_time": 0.0,
}


# -----------------------------
# DECODER
# -----------------------------

def spherical_to_xyz(distance_m: float, azimuth_deg: float, vertical_deg: float):
    """
    JT16 top view:
    Y axis is forward.
    X axis is side.
    Z axis is height.
    """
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


def serial_reader(port: str, baud: int):
    print(f"[serial] Opening {port} @ {baud}")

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

    buf = bytearray()

    while True:
        chunk = ser.read(65536)

        if chunk:
            buf.extend(chunk)
            with stats_lock:
                stats["bytes_read"] += len(chunk)

        # Keep buffer from growing forever if alignment is bad.
        if len(buf) > 1_000_000:
            del buf[:-POINT_PACKET_LEN]

        while True:
            idx = buf.find(POINT_PREHEADER)

            if idx < 0:
                # Keep possible partial header.
                if len(buf) > 16:
                    with stats_lock:
                        stats["bad_skips"] += len(buf) - 16
                    del buf[:-16]
                break

            if idx > 0:
                with stats_lock:
                    stats["bad_skips"] += idx
                del buf[:idx]

            if len(buf) < POINT_PACKET_LEN:
                break

            packet = bytes(buf[:POINT_PACKET_LEN])
            del buf[:POINT_PACKET_LEN]

            decoded = parse_point_packet(packet)

            if decoded:
                with points_lock:
                    points.extend(decoded)

                with stats_lock:
                    stats["packets"] += 1
                    stats["points"] += len(decoded)
                    stats["last_packet_time"] = time.time()


# -----------------------------
# WEB UI
# -----------------------------

HTML = r"""
<!doctype html>
<html>
<head>
  <meta charset="utf-8">
  <title>JT16 Live Top-down Point Cloud</title>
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
    <strong>JT16 Live Top-down</strong>
    <span id="status" class="muted">connecting...</span>
    <span>Points shown: <span id="shown">0</span></span>
    <span>Total decoded: <span id="total">0</span></span>
    <span>Packets: <span id="packets">0</span></span>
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

function drawGrid(cx, cy, scale, rangeM) {
  ctx.strokeStyle = "#20242d";
  ctx.lineWidth = 1;

  const step = 1;
  for (let m = -rangeM; m <= rangeM; m += step) {
    const x = cx + m * scale;
    ctx.beginPath();
    ctx.moveTo(x, 0);
    ctx.lineTo(x, canvas.height);
    ctx.stroke();

    const y = cy + m * scale;
    ctx.beginPath();
    ctx.moveTo(0, y);
    ctx.lineTo(canvas.width, y);
    ctx.stroke();
  }

  // X axis
  ctx.strokeStyle = "#3c4250";
  ctx.beginPath();
  ctx.moveTo(0, cy);
  ctx.lineTo(canvas.width, cy);
  ctx.stroke();

  // Y axis
  ctx.beginPath();
  ctx.moveTo(cx, 0);
  ctx.lineTo(cx, canvas.height);
  ctx.stroke();

  // Sensor origin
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

  drawGrid(cx, cy, scale, rangeM);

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

    const age = Date.now() / 1000 - payload.stats.last_packet_time;
    if (age < 1.0) {
      statusEl.textContent = "live";
      statusEl.style.color = "#7CFF9B";
    } else {
      statusEl.textContent = "no recent packets";
      statusEl.style.color = "#FFCC66";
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
        # Silence HTTP access logs.
        return


def main():
    parser = argparse.ArgumentParser(
        description="JT16 live browser viewer backed by a serial-connected lidar."
    )
    parser.add_argument("--port", default=PORT, help=f"Serial port. Default: {PORT}")
    parser.add_argument("--baud", type=int, default=BAUD, help=f"Serial baud rate. Default: {BAUD}")
    parser.add_argument("--host", default=WEB_HOST, help=f"Web bind host. Default: {WEB_HOST}")
    parser.add_argument("--web-port", type=int, default=WEB_PORT, help=f"Web port. Default: {WEB_PORT}")
    args = parser.parse_args()

    t = threading.Thread(target=serial_reader, args=(args.port, args.baud), daemon=True)
    t.start()

    server = ThreadingHTTPServer((args.host, args.web_port), Handler)

    print(f"[web] Open locally: http://127.0.0.1:{args.web_port}")
    print(f"[web] Bound to: {args.host}:{args.web_port}")
    print("[main] Ctrl+C to stop")

    try:
        server.serve_forever()
    except KeyboardInterrupt:
        print("\n[main] stopping")


if __name__ == "__main__":
    main()
