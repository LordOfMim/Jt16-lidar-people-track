#!/usr/bin/env bash
set -euo pipefail

APP_HOME="${APP_HOME:-/opt/jt16-counter}"
SERVICE_USER="${SERVICE_USER:-jt16}"
BIN_SRC="${BIN_SRC:-target/release/jt16-counter}"

if [[ ! -x "$BIN_SRC" ]]; then
  echo "missing release binary: $BIN_SRC" >&2
  echo "run: cargo build --release -p jt16-counter" >&2
  exit 1
fi

sudo useradd --system --home "$APP_HOME" --shell /usr/sbin/nologin "$SERVICE_USER" 2>/dev/null || true
sudo usermod -a -G dialout "$SERVICE_USER"

sudo install -d -o "$SERVICE_USER" -g "$SERVICE_USER" "$APP_HOME/bin" "$APP_HOME/config" "$APP_HOME/frontend"
sudo install -m 0755 "$BIN_SRC" "$APP_HOME/bin/jt16-counter"
sudo cp -R frontend/dist "$APP_HOME/frontend/"
sudo install -m 0644 config/default.json "$APP_HOME/config/default.json"
sudo chown -R "$SERVICE_USER:$SERVICE_USER" "$APP_HOME"

if [[ ! -f /etc/jt16-counter.env ]]; then
  sudo install -m 0644 deploy/jt16-counter.env.example /etc/jt16-counter.env
fi

sudo install -m 0644 deploy/jt16-counter.service /etc/systemd/system/jt16-counter.service
sudo systemctl daemon-reload
sudo systemctl enable jt16-counter.service

echo "Installed JT16 counter to $APP_HOME"
echo "Edit /etc/jt16-counter.env and $APP_HOME/config/default.json, then run:"
echo "  sudo systemctl restart jt16-counter"
