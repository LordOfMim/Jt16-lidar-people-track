# JT16 Counter — Jetson Orin Nano Production Setup

This is the step-by-step runbook to take a Jetson Orin Nano from a fresh dev
install to an unattended production counter that:

- boots straight into the counter (no GUI), restarts on crash/reboot, and resumes the count;
- sends its IP to a Telegram bot on every boot;
- is reachable for remote diagnostics **only over Tailscale**, behind a single login;
- shows a clean 3-tab UI (Dashboard / Diagnostics / Configuration);
- resets all counts at local midnight and uploads entry/exit deltas to the central server.

Everything here is run **on the Jetson** unless noted. You are not on the
machine yet — this document is the checklist for when you are. The repo already
contains the scripts and unit files referenced below.

---

## 0. Prerequisites (one time)

```bash
# On the Jetson, in the repo checkout:
cargo build --release -p jt16-counter
cd frontend && npm install && npm run build && cd ..
```

You need:
- a **Telegram bot token** (`@BotFather` → /newbot) and your **chat id**
  (message the bot, then open `https://api.telegram.org/bot<TOKEN>/getUpdates`
  and read `chat.id`);
- the central server's **ingest URL** and **JETSON_API_KEY** (datenwurstServer);
- a **Tailscale** account.

---

## 1. Install the app + systemd service

```bash
sudo bash deploy/install-jetson.sh
```

This installs the binary, frontend, and config under `/opt/jt16-counter`,
creates the `jt16` service user, and enables the `jt16-counter` systemd service
(auto-start on boot, auto-restart on failure). It also installs the Telegram
notifier unit.

Then fill in secrets:

```bash
sudo nano /etc/jt16-counter.env
```

Set at least:

```ini
JT16_COUNTER_CONFIG=/opt/jt16-counter/config/default.json
TELEGRAM_TOKEN=123456:abc...
TELEGRAM_CHAT_ID=987654321
```

The server URL / API key / device id / upload interval / timezone live in the
**config file** (`reporting` block), not the env file — see step 5.

---

## 2. Make the Jetson production-ready (auto-restart, autostart, headless)

```bash
# Show current state first:
sudo bash deploy/setup-production.sh --status

# Apply everything (headless + always-restart + enable on boot + notifier):
sudo bash deploy/setup-production.sh --all
```

Or apply pieces individually (all reversible — see `--help`):

```bash
sudo bash deploy/setup-production.sh --headless        # boot to console, free the GPU
sudo bash deploy/setup-production.sh --restore-gui      # undo headless, bring the desktop back
sudo bash deploy/setup-production.sh --restart-policy always
sudo bash deploy/setup-production.sh --enable           # start on boot + start now
```

**About the GPU / desktop question:** yes — Ubuntu's GNOME desktop keeps the GPU
compositor busy and holds ~700MB–1GB RAM even with nothing plugged in. The
counter is CPU-only (no CUDA), so the desktop buys you nothing. `--headless`
switches the boot target to `multi-user.target` and disables the display
manager. It is fully reversible with `--restore-gui` (you can also just plug in
a monitor + keyboard and run that over SSH).

---

## 3. Tailscale (private remote access)

```bash
sudo bash deploy/setup-production.sh --tailscale   # installs tailscale if missing
sudo tailscale up                                  # authenticate once in the browser
tailscale ip -4                                    # note the 100.x.y.z address
```

Enable **MagicDNS** in the Tailscale admin console so the device gets a stable
`*.ts.net` name. Install Tailscale on your diagnostics laptop and log into the
same tailnet. Nothing is exposed to the public internet; all traffic is
WireGuard-encrypted.

---

## 4. Login screen + reverse proxy (Caddy)

The backend is bound to `127.0.0.1` (see step 5), so it is unreachable except
through Caddy. Caddy adds the **login prompt** (HTTP Basic-Auth, one hardcoded
credential) and proxies to the backend, listening only on the Tailscale
interface.

```bash
# Generate the password hash (you'll paste it into the Caddyfile):
caddy hash-password           # prompts for the password, prints a bcrypt hash

# Install Caddy + the Caddyfile template:
sudo bash deploy/setup-production.sh --install-caddy

# Edit the Caddyfile: set your *.ts.net hostname, the username, and the hash:
sudo nano /etc/caddy/Caddyfile
sudo systemctl reload caddy
```

Now browse from the laptop to `http://<jetson>.<tailnet>.ts.net` — you get a
login prompt, then the dashboard. Two layers protect it: you must be on the
tailnet **and** know the login.

> Optional HTTPS (browser lock icon): `sudo tailscale cert <name>.ts.net`, then
> uncomment the `tls` line in the Caddyfile and switch the site address to
> `https://…`. Not required — the Tailscale tunnel already encrypts traffic.

---

## 5. Configure counting, upload, and binding

Edit the production config:

```bash
sudo nano /opt/jt16-counter/config/default.json
```

Set, at minimum:

```jsonc
{
  "web": { "host": "127.0.0.1", "port": 8080, ... },   // 127.0.0.1 = only Caddy reaches it
  "source": { "kind": "serial", "serial_port": "/dev/ttyUSB0", "baud": 3000000, ... },
  "reporting": {
    "enabled": true,
    "url": "https://your-server/api/v1/ingest/jetson/occupancy",
    "api_key": "<JETSON_API_KEY>",
    "device_id": "jetson-orin-01",
    "interval_minutes": 30,
    "timezone": "Europe/Berlin"
  }
}
```

Most of this (source, zones, counters, mask, sensor, reporting) can also be set
from the **Configuration tab** in the web UI once you're connected. Zones and
counters define what an "entry" (+1) and "exit" (−1) are.

Apply changes:

```bash
sudo systemctl restart jt16-counter
journalctl -u jt16-counter -f
```

---

## 6. How counting / reset / upload behave in production

- **Continue counting:** occupancy and the daily/interval tallies are persisted
  to `/opt/jt16-counter/state/count_state.json` and restored on start, so a
  crash or reboot mid-day loses nothing.
- **Daily reset:** at local midnight (the configured `timezone`) the day's
  totals are appended to `/opt/jt16-counter/state/daily_counts.jsonl`, then
  **occupancy and the daily entry/exit tallies reset to 0**.
- **Upload:** every `interval_minutes` the counter POSTs
  `{device_id, event_time, entries, exits}` (the entries/exits accumulated since
  the last successful upload) with `Authorization: Bearer <api_key>`. On network
  failure the deltas are kept and retried next interval — counts are never lost.
- **The UI no longer streams the noisy "dots" by default.** The Dashboard tab
  shows stable Occupancy / Entries today / Exits today. The live point cloud and
  tracking diagnostics live in the Diagnostics tab (only polled while open).

---

## 7. Verification checklist

```bash
sudo bash deploy/setup-production.sh --status     # headless? service enabled? caddy? tailscale?
systemctl status jt16-counter                     # active (running)
systemctl get-default                             # multi-user.target  (headless)
journalctl -u jt16-counter -f                     # watch counting + uploads
tegrastats                                         # confirm GPU/RAM dropped after --headless
```

1. **Reboot** the Jetson → a Telegram message with the Tailscale + LAN IPs arrives.
2. From the laptop (on the tailnet) open the `*.ts.net` URL → login prompt → dashboard.
3. From a machine on the **LAN** try `http://<lan-ip>:8080` → should **fail**
   (backend is bound to `127.0.0.1`; only Caddy/tailnet can reach it).
4. Trigger a few entries/exits → Dashboard counts move; after the upload interval
   the server receives the deltas (check server logs / `journalctl`).
5. (Optional) temporarily set `interval_minutes: 1` and a short
   `timezone`/clock test to confirm upload + the midnight rollover archive line
   in `state/daily_counts.jsonl`.

---

## Files this setup uses

| Path | Purpose |
|---|---|
| `deploy/install-jetson.sh` | install binary/frontend/config + service + notifier |
| `deploy/setup-production.sh` | reversible system config (headless, restart, caddy, tailscale) |
| `deploy/jt16-counter.service` | main service (autostart, `Restart=always`) |
| `deploy/jt16-notify-ip.service` + `.sh` | Telegram "I'm up + IP" on boot |
| `deploy/Caddyfile` | reverse proxy + Basic-Auth login (template) |
| `/etc/jt16-counter.env` | secrets (Telegram token/chat id, config path) |
| `/opt/jt16-counter/config/default.json` | source, zones/counters, `reporting` block |
| `/opt/jt16-counter/state/` | persisted count + daily archive |
