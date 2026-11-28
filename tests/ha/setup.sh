#!/usr/bin/env bash
# Start a fresh Home Assistant in Docker, onboard a test user and print an
# access token for the hass-rs live tests.
#
#   eval "$(tests/ha/setup.sh)"      # exports HASS_URL and HASS_TOKEN
#   cargo test --test live_test -- --ignored --test-threads=1
#
# It also starts a TLS proxy on https://localhost:8443 with a test certificate
# authority (HASS_TLS_URL and HASS_CA), for the wss:// tests.
#
# In GitHub Actions the variables are written to $GITHUB_ENV instead.
# Stop the instance with: docker compose -f tests/ha/docker-compose.yml down
set -euo pipefail

cd "$(dirname "$0")"
HA="http://localhost:8123"
CLIENT_ID="$HA/"

log() { echo "$@" >&2; }

# A test certificate authority and a server certificate for localhost, used by
# the TLS proxy on port 8443.
make_certificates() {
  mkdir -p tls
  [[ -f tls/server.pem ]] && return
  openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -subj "/CN=hass-rs test CA" \
    -keyout tls/ca.key -out tls/ca.pem 2>/dev/null
  openssl req -newkey rsa:2048 -nodes -subj "/CN=localhost" \
    -keyout tls/server.key -out tls/server.csr 2>/dev/null
  openssl x509 -req -in tls/server.csr -CA tls/ca.pem -CAkey tls/ca.key -CAcreateserial \
    -days 3650 -out tls/server.pem \
    -extfile <(printf "subjectAltName=DNS:localhost,IP:127.0.0.1\nbasicConstraints=CA:FALSE\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth") 2>/dev/null
  chmod 644 tls/*.key
}
make_certificates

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

for _ in $(seq 1 30); do
  # Any http answer means the proxy is up and trusts our certificate chain.
  if curl -s --cacert tls/ca.pem -o /dev/null "https://localhost:8443/"; then break; fi
  sleep 1
done

URL="ws://localhost:8123/api/websocket"
TLS_URL="wss://localhost:8443/api/websocket"
CA="$PWD/tls/ca.pem"
log "Home Assistant $(curl -sf -H "Authorization: Bearer $TOKEN" "$HA/api/config" | json version) is ready"

if [[ -n "${GITHUB_ENV:-}" ]]; then
  echo "::add-mask::$TOKEN"
  {
    echo "HASS_URL=$URL"; echo "HASS_TLS_URL=$TLS_URL"
    echo "HASS_CA=$CA"; echo "HASS_TOKEN=$TOKEN"
  } >>"$GITHUB_ENV"
else
  echo "export HASS_URL=$URL"
  echo "export HASS_TLS_URL=$TLS_URL"
  echo "export HASS_CA=$CA"
  echo "export HASS_TOKEN=$TOKEN"
fi
