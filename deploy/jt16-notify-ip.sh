#!/usr/bin/env bash
# Send a "JT16 is up" message with the device's IP addresses to a Telegram bot.
# Reads TELEGRAM_TOKEN and TELEGRAM_CHAT_ID from the environment (the systemd
# unit loads /etc/jt16-counter.env). Retries until the network/Tailscale is up.
set -uo pipefail

: "${TELEGRAM_TOKEN:?TELEGRAM_TOKEN not set (see /etc/jt16-counter.env)}"
: "${TELEGRAM_CHAT_ID:?TELEGRAM_CHAT_ID not set (see /etc/jt16-counter.env)}"

HOSTNAME_STR="$(hostname 2>/dev/null || echo jetson)"

collect_ips() {
  local ts="(none)" lan="(none)"
  if command -v tailscale >/dev/null 2>&1; then
    ts="$(tailscale ip -4 2>/dev/null | head -n1)"
    [[ -z "${ts}" ]] && ts="(not up)"
  fi
  lan="$(hostname -I 2>/dev/null | tr ' ' '\n' | grep -v '^$' | grep -v '^100\.' | paste -sd', ' -)"
  [[ -z "${lan}" ]] && lan="(none)"
  printf 'tailscale=%s\nlan=%s' "${ts}" "${lan}"
}

# Retry: wait for the network to come up (and ideally Tailscale) before sending.
ips=""
for attempt in $(seq 1 30); do
  ips="$(collect_ips)"
  if echo "${ips}" | grep -q 'tailscale=100\.'; then break; fi      # Tailscale up → good
  if [[ ${attempt} -ge 6 ]] && echo "${ips}" | grep -qE 'lan=[0-9]'; then break; fi  # at least a LAN IP
  sleep 5
done

message="$(printf '✅ JT16 counter booted on %s\n%s' "${HOSTNAME_STR}" "${ips}")"

for attempt in $(seq 1 10); do
  if curl -fsS --max-time 15 \
      -X POST "https://api.telegram.org/bot${TELEGRAM_TOKEN}/sendMessage" \
      -d "chat_id=${TELEGRAM_CHAT_ID}" \
      --data-urlencode "text=${message}" >/dev/null; then
    echo "telegram notification sent"
    exit 0
  fi
  echo "telegram send failed (attempt ${attempt}), retrying..." >&2
  sleep 10
done

echo "giving up sending telegram notification" >&2
exit 1
