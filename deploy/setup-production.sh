#!/usr/bin/env bash
# Make a Jetson Orin Nano production-ready for the JT16 counter.
#
# Every action is opt-in via a flag and (where it changes the OS) reversible.
# Run with no flags to see --help. Run --status to inspect current state.
#
# Examples:
#   sudo bash deploy/setup-production.sh --status
#   sudo bash deploy/setup-production.sh --all
#   sudo bash deploy/setup-production.sh --headless
#   sudo bash deploy/setup-production.sh --restore-gui
#   sudo bash deploy/setup-production.sh --restart-policy always --enable
set -euo pipefail

SERVICE="${SERVICE:-jt16-counter}"
SERVICE_UNIT="/etc/systemd/system/${SERVICE}.service"
DISPLAY_MANAGER="${DISPLAY_MANAGER:-}"   # auto-detected if empty (gdm3 / lightdm)
REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# ---- helpers ---------------------------------------------------------------
log()  { printf '\033[1;36m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m[!]\033[0m %s\n' "$*" >&2; }
err()  { printf '\033[1;31m[x]\033[0m %s\n' "$*" >&2; }

need_root() {
  if [[ "${EUID}" -ne 0 ]]; then
    err "this action needs root; re-run with sudo"
    exit 1
  fi
}

detect_dm() {
  if [[ -n "${DISPLAY_MANAGER}" ]]; then echo "${DISPLAY_MANAGER}"; return; fi
  for dm in gdm3 gdm lightdm sddm; do
    if systemctl list-unit-files "${dm}.service" >/dev/null 2>&1 \
       && systemctl list-unit-files "${dm}.service" | grep -q "${dm}.service"; then
      echo "${dm}"; return
    fi
  done
  echo ""
}

# ---- actions ---------------------------------------------------------------
do_headless() {   # reversible: boot to console, stop the desktop, free the GPU
  need_root
  log "switching default boot target to multi-user.target (no GUI)"
  systemctl set-default multi-user.target
  local dm; dm="$(detect_dm)"
  if [[ -n "${dm}" ]]; then
    log "disabling and stopping display manager: ${dm}"
    systemctl disable "${dm}.service" || true
    systemctl stop "${dm}.service" || warn "could not stop ${dm} now (will stay down after reboot)"
  else
    warn "no known display manager detected; only the boot target was changed"
  fi
  log "headless enabled. Reverse anytime with: $0 --restore-gui"
}

do_restore_gui() {   # undo --headless
  need_root
  log "switching default boot target back to graphical.target"
  systemctl set-default graphical.target
  local dm; dm="$(detect_dm)"
  if [[ -n "${dm}" ]]; then
    log "enabling and starting display manager: ${dm}"
    systemctl enable "${dm}.service" || true
    systemctl start "${dm}.service" || warn "could not start ${dm} now; it will start on reboot"
  else
    warn "no known display manager detected; only the boot target was changed"
  fi
  log "desktop restored."
}

do_restart_policy() {   # set Restart= via a systemd drop-in (does not edit the unit file)
  need_root
  local policy="${1:-always}"
  case "${policy}" in always|on-failure|on-abnormal|no) ;; *) err "invalid restart policy: ${policy}"; exit 1;; esac
  local dir="/etc/systemd/system/${SERVICE}.service.d"
  log "setting ${SERVICE} Restart=${policy} (drop-in ${dir}/restart.conf)"
  mkdir -p "${dir}"
  cat > "${dir}/restart.conf" <<EOF
[Service]
Restart=${policy}
RestartSec=2
EOF
  systemctl daemon-reload
  log "restart policy applied. View with: systemctl show -p Restart ${SERVICE}"
}

do_enable() {   # autostart on boot + start now
  need_root
  if [[ ! -f "${SERVICE_UNIT}" ]]; then
    err "service unit not found: ${SERVICE_UNIT} — run deploy/install-jetson.sh first"
    exit 1
  fi
  log "enabling ${SERVICE} on boot and starting it now"
  systemctl enable "${SERVICE}.service"
  systemctl restart "${SERVICE}.service"
}

do_install_notify() {   # Telegram boot notifier (idempotent)
  need_root
  log "installing Telegram boot notifier"
  install -m 0755 "${REPO_DIR}/deploy/jt16-notify-ip.sh" /usr/local/bin/jt16-notify-ip.sh
  install -m 0644 "${REPO_DIR}/deploy/jt16-notify-ip.service" /etc/systemd/system/jt16-notify-ip.service
  if [[ ! -f /etc/jt16-counter.env ]]; then
    install -m 0644 "${REPO_DIR}/deploy/jt16-counter.env.example" /etc/jt16-counter.env
    warn "created /etc/jt16-counter.env — set TELEGRAM_TOKEN and TELEGRAM_CHAT_ID"
  fi
  systemctl daemon-reload
  systemctl enable jt16-notify-ip.service
  log "notifier installed. Test now with: sudo systemctl start jt16-notify-ip.service"
}

do_install_caddy() {   # reverse proxy + Basic-Auth login
  need_root
  if ! command -v caddy >/dev/null 2>&1; then
    log "installing Caddy from the official apt repo"
    apt-get install -y debian-keyring debian-archive-keyring apt-transport-https curl gnupg
    curl -1sLf 'https://dl.cloudsmith.io/public/caddy/stable/gpg.key' \
      | gpg --dearmor -o /usr/share/keyrings/caddy-stable-archive-keyring.gpg
    curl -1sLf 'https://dl.cloudsmith.io/public/caddy/stable/debian.deb.txt' \
      > /etc/apt/sources.list.d/caddy-stable.list
    apt-get update
    apt-get install -y caddy
  else
    log "Caddy already installed: $(caddy version | head -n1)"
  fi
  if [[ -f /etc/caddy/Caddyfile ]] && ! grep -q 'JT16 Counter' /etc/caddy/Caddyfile 2>/dev/null; then
    cp /etc/caddy/Caddyfile "/etc/caddy/Caddyfile.bak.$(date +%s 2>/dev/null || echo orig)" 2>/dev/null || true
    warn "backed up existing /etc/caddy/Caddyfile"
  fi
  install -m 0644 "${REPO_DIR}/deploy/Caddyfile" /etc/caddy/Caddyfile
  systemctl enable caddy >/dev/null 2>&1 || true
  warn "edit /etc/caddy/Caddyfile: set your *.ts.net host, username, and bcrypt hash"
  warn "generate the hash with:  caddy hash-password"
  warn "then run:  sudo systemctl reload caddy"
}

do_tailscale() {   # install tailscale if missing (you still run 'tailscale up')
  need_root
  if command -v tailscale >/dev/null 2>&1; then
    log "Tailscale already installed: $(tailscale version | head -n1)"
  else
    log "installing Tailscale"
    curl -fsSL https://tailscale.com/install.sh | sh
  fi
  warn "next: sudo tailscale up   (then note 'tailscale ip -4')"
}

do_status() {
  echo "JT16 production status"
  echo "----------------------"
  printf 'default boot target : %s\n' "$(systemctl get-default 2>/dev/null || echo '?')"
  local dm; dm="$(detect_dm)"
  if [[ -n "${dm}" ]]; then
    printf 'display manager     : %s (%s)\n' "${dm}" "$(systemctl is-enabled "${dm}.service" 2>/dev/null || echo n/a)"
  else
    printf 'display manager     : none detected\n'
  fi
  printf '%s service       : %s / %s\n' "${SERVICE}" \
    "$(systemctl is-enabled "${SERVICE}.service" 2>/dev/null || echo not-installed)" \
    "$(systemctl is-active "${SERVICE}.service" 2>/dev/null || echo inactive)"
  printf '  restart policy    : %s\n' "$(systemctl show -p Restart --value "${SERVICE}.service" 2>/dev/null || echo '?')"
  printf 'notifier service    : %s\n' "$(systemctl is-enabled jt16-notify-ip.service 2>/dev/null || echo not-installed)"
  printf 'caddy               : %s / %s\n' \
    "$(command -v caddy >/dev/null 2>&1 && echo installed || echo missing)" \
    "$(systemctl is-active caddy 2>/dev/null || echo inactive)"
  if command -v tailscale >/dev/null 2>&1; then
    printf 'tailscale           : installed, ip %s\n' "$(tailscale ip -4 2>/dev/null | head -n1 || echo '(not up)')"
  else
    printf 'tailscale           : missing\n'
  fi
}

usage() {
  cat <<EOF
JT16 Jetson production setup — reversible, opt-in actions.

Usage: sudo bash $0 [options]

System (reversible):
  --headless                Boot to console, stop the desktop, free the GPU/RAM
  --restore-gui             Undo --headless (bring the desktop back)

Service:
  --restart-policy <p>      Set Restart= (always|on-failure|on-abnormal|no). Default action uses 'always'
  --enable                  Enable ${SERVICE} on boot and (re)start it now

Add-ons (idempotent):
  --install-notify          Install the Telegram boot-IP notifier
  --install-caddy           Install Caddy + the reverse-proxy/login Caddyfile template
  --tailscale               Install Tailscale (you still run 'tailscale up')

Bundles / info:
  --all                     --headless --restart-policy always --enable --install-notify
  --status                  Show current production state (no changes)
  --help                    This help

Notes:
  * Run actions one at a time or combine them; order is fixed and safe.
  * --install-caddy and --tailscale need internet access on the Jetson.
  * Edit /etc/jt16-counter.env and /etc/caddy/Caddyfile after installing.
EOF
}

# ---- arg parsing -----------------------------------------------------------
[[ $# -eq 0 ]] && { usage; exit 0; }

WANT_HEADLESS=0 WANT_RESTORE=0 WANT_ENABLE=0 WANT_NOTIFY=0 WANT_CADDY=0 WANT_TS=0 WANT_STATUS=0
RESTART_POLICY=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --headless)        WANT_HEADLESS=1 ;;
    --restore-gui)     WANT_RESTORE=1 ;;
    --restart-policy)  RESTART_POLICY="${2:-}"; shift ;;
    --enable)          WANT_ENABLE=1 ;;
    --install-notify)  WANT_NOTIFY=1 ;;
    --install-caddy)   WANT_CADDY=1 ;;
    --tailscale)       WANT_TS=1 ;;
    --all)             WANT_HEADLESS=1; RESTART_POLICY="always"; WANT_ENABLE=1; WANT_NOTIFY=1 ;;
    --status)          WANT_STATUS=1 ;;
    --help|-h)         usage; exit 0 ;;
    *) err "unknown option: $1"; usage; exit 1 ;;
  esac
  shift
done

if [[ ${WANT_HEADLESS} -eq 1 && ${WANT_RESTORE} -eq 1 ]]; then
  err "--headless and --restore-gui are mutually exclusive"; exit 1
fi

# ---- run (fixed, safe order) ----------------------------------------------
[[ ${WANT_TS}      -eq 1 ]] && do_tailscale
[[ ${WANT_HEADLESS} -eq 1 ]] && do_headless
[[ ${WANT_RESTORE} -eq 1 ]] && do_restore_gui
[[ -n "${RESTART_POLICY}" ]] && do_restart_policy "${RESTART_POLICY}"
[[ ${WANT_NOTIFY}  -eq 1 ]] && do_install_notify
[[ ${WANT_CADDY}   -eq 1 ]] && do_install_caddy
[[ ${WANT_ENABLE}  -eq 1 ]] && do_enable
[[ ${WANT_STATUS}  -eq 1 ]] && do_status

log "done."
