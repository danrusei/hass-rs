#!/usr/bin/env bash
# Start a fresh Home Assistant in Docker, onboard a test user and print an
# access token for the hass-rs live tests.
#
#   eval "$(tests/ha/setup.sh)"      # exports HASS_URL and HASS_TOKEN
#   cargo test --test live_test -- --ignored --test-threads=1
#
# In GitHub Actions the variables are written to $GITHUB_ENV instead.
# Stop the instance with: docker compose -f tests/ha/docker-compose.yml down
set -euo pipefail

cd "$(dirname "$0")"
HA="http://localhost:8123"
CLIENT_ID="$HA/"

log() { echo "$@" >&2; }

# Start from a clean state: onboarding only works on a fresh instance.
docker compose down --remove-orphans >&2 2>&1 || true
docker compose up -d >&2

log "waiting for Home Assistant to start..."
for _ in $(seq 1 180); do
  if curl -sf "$HA/api/onboarding" >/dev/null 2>&1; then
    break
  fi
  sleep 1
done
curl -sf "$HA/api/onboarding" >/dev/null || {
  log "Home Assistant did not come up"; docker compose logs >&2; exit 1;
}

json() { python3 -I -c "import json,sys; print(json.load(sys.stdin)['$1'])"; }

AUTH_CODE=$(curl -sf -X POST "$HA/api/onboarding/users" \
  -H "Content-Type: application/json" \
  -d "{\"client_id\":\"$CLIENT_ID\",\"name\":\"hass-rs\",\"username\":\"hass-rs\",\"password\":\"hass-rs-test-password\",\"language\":\"en\"}" \
  | json auth_code)

TOKEN=$(curl -sf -X POST "$HA/auth/token" \
  --data-urlencode "grant_type=authorization_code" \
  --data-urlencode "code=$AUTH_CODE" \
  --data-urlencode "client_id=$CLIENT_ID" \
  | json access_token)

# Wait until the websocket API and the test entity are ready.
for _ in $(seq 1 60); do
  if curl -sf -H "Authorization: Bearer $TOKEN" \
      "$HA/api/states/input_boolean.hass_rs_test" >/dev/null 2>&1; then
    break
  fi
  sleep 1
done

URL="ws://localhost:8123/api/websocket"
log "Home Assistant $(curl -sf -H "Authorization: Bearer $TOKEN" "$HA/api/config" | json version) is ready"

if [[ -n "${GITHUB_ENV:-}" ]]; then
  echo "::add-mask::$TOKEN"
  { echo "HASS_URL=$URL"; echo "HASS_TOKEN=$TOKEN"; } >>"$GITHUB_ENV"
else
  echo "export HASS_URL=$URL"
  echo "export HASS_TOKEN=$TOKEN"
fi
