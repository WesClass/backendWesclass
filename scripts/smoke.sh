#!/usr/bin/env bash
# End-to-end smoke test against a running WesClass backend.
# Usage: BASE_URL=http://127.0.0.1:8080 ./scripts/smoke.sh
set -euo pipefail

BASE_URL="${BASE_URL:-http://127.0.0.1:8080}"
DEV_SUFFIX="${DEV_SUFFIX:-$(date +%s)}"
ORGANIZER_EMAIL="organizer+${DEV_SUFFIX}@wesclass.dev"
USER_EMAIL="user+${DEV_SUFFIX}@wesclass.dev"
HANDLER_EMAIL="handler+${DEV_SUFFIX}@wesclass.dev"

for command in curl jq date; do
    command -v "$command" >/dev/null || {
        echo "Missing required command: $command" >&2
        exit 1
    }
done

echo "==> Waiting for $BASE_URL/ready"
for _ in $(seq 1 60); do
    if curl -fsS "$BASE_URL/ready" >/dev/null 2>&1; then
        break
    fi
    sleep 1
done
curl -fsS "$BASE_URL/ready" >/dev/null || {
    echo "Backend is not ready" >&2
    exit 1
}

dev_login() {
    local email="$1" name="$2" role="$3"
    curl -fsS -X POST "$BASE_URL/api/v1/auth/dev" \
        -H 'content-type: application/json' \
        -d "{\"email\":\"$email\",\"display_name\":\"$name\",\"role\":\"$role\"}"
}

api() {
    local method="$1" path="$2" token="$3" body="${4:-}"
    if [[ -n "$body" ]]; then
        curl -fsS -X "$method" "$BASE_URL$path" \
            -H "authorization: Bearer $token" \
            -H 'content-type: application/json' \
            -d "$body"
    else
        curl -fsS -X "$method" "$BASE_URL$path" -H "authorization: Bearer $token"
    fi
}

echo "==> Creating dev accounts"
ORGANIZER_RESPONSE="$(dev_login "$ORGANIZER_EMAIL" 'Smoke Organizer' organizer)"
ORGANIZER_TOKEN="$(jq -r '.access_token' <<<"$ORGANIZER_RESPONSE")"
USER_RESPONSE="$(dev_login "$USER_EMAIL" 'Smoke Visitor' user)"
USER_TOKEN="$(jq -r '.access_token' <<<"$USER_RESPONSE")"
HANDLER_RESPONSE="$(dev_login "$HANDLER_EMAIL" 'Smoke Handler' handler)"
HANDLER_TOKEN="$(jq -r '.access_token' <<<"$HANDLER_RESPONSE")"

echo "==> Upserting organizer profile"
api PUT /api/v1/organizer/profile "$ORGANIZER_TOKEN" \
    '{"organization_name":"Smoke Test Events","contact_email":"smoke@wesclass.dev"}' >/dev/null

# Start soon so the event-day check-in window is open during the smoke test.
START_AT="$(date -u -d '+10 minutes' '+%Y-%m-%dT%H:%M:%SZ')"
END_AT="$(date -u -d '+3 hours' '+%Y-%m-%dT%H:%M:%SZ')"

echo "==> Creating and publishing an event"
EVENT_RESPONSE="$(api POST /api/v1/organizer/events "$ORGANIZER_TOKEN" "$(jq -nc \
    --arg title "Smoke Test Concert" \
    --arg starts_at "$START_AT" \
    --arg ends_at "$END_AT" \
    '{title:$title, description:"End-to-end smoke event", category:"Music",
      venue_name:"Seoul Plaza", address:"Seoul Plaza, Jung-gu", district:"Jung-gu",
      latitude:37.5663, longitude:126.9779, starts_at:$starts_at, ends_at:$ends_at,
      is_free:true, price_krw:0, capacity:25}')")"
EVENT_ID="$(jq -r '.id' <<<"$EVENT_RESPONSE")"
api POST "/api/v1/organizer/events/$EVENT_ID/publish" "$ORGANIZER_TOKEN" | \
    jq -e '.status == "published"' >/dev/null

echo "==> Assigning the gate handler"
api POST "/api/v1/organizer/events/$EVENT_ID/handlers" "$ORGANIZER_TOKEN" \
    "$(jq -nc --arg email "$HANDLER_EMAIL" '{email:$email, gate_id:"gate-A"}')" | \
    jq -e '.gate_id == "gate-A"' >/dev/null

echo "==> Visitor books a ticket"
BOOKING_RESPONSE="$(api POST "/api/v1/events/$EVENT_ID/bookings" "$USER_TOKEN" '{}')"
TICKET_ID="$(jq -r '.ticket.id' <<<"$BOOKING_RESPONSE")"
jq -e '.status == "confirmed" and .ticket.status == "active"' <<<"$BOOKING_RESPONSE" >/dev/null

echo "==> Issuing a short-lived QR token"
QR_RESPONSE="$(api GET "/api/v1/me/tickets/$TICKET_ID/qr?ttl=120" "$USER_TOKEN")"
QR_TOKEN="$(jq -r '.token' <<<"$QR_RESPONSE")"
jq -e '.algorithm == "Ed25519" and (.public_key | length > 20) and .ttl_secs == 120' \
    <<<"$QR_RESPONSE" >/dev/null

echo "==> Handler downloads offline gate config"
api GET "/api/v1/gate/events/$EVENT_ID/config" "$HANDLER_TOKEN" | \
    jq -e '.qr.algorithm == "Ed25519" and .offline.supported == true and (.gate_ids | length == 1)' >/dev/null

echo "==> Online check-in"
CHECKIN="$(api POST "/api/v1/gate/events/$EVENT_ID/check-in" "$HANDLER_TOKEN" \
    "$(jq -nc --arg token "$QR_TOKEN" '{qr_token:$token, device_id:"smoke-device"}')")"
jq -e '.result == "accepted"' <<<"$CHECKIN" >/dev/null

echo "==> Offline scan sync (idempotent duplicate)"
SYNC="$(api POST "/api/v1/gate/events/$EVENT_ID/scans/sync" "$HANDLER_TOKEN" \
    "$(jq -nc --arg token "$QR_TOKEN" '{device_id:"smoke-device", scans:[{
        client_scan_id:"offline-smoke-1", qr_token:$token,
        scanned_at:(now | todate), gate_id:"gate-A"}]}')")"
jq -e '.synced == 1 and .results[0].result == "duplicate"' <<<"$SYNC" >/dev/null

echo "==> Gate stats"
api GET "/api/v1/gate/events/$EVENT_ID/stats" "$HANDLER_TOKEN" | \
    jq -e '.checked_in >= 1 and .total_attendees >= 1' >/dev/null

echo "==> Organizer cancels the event (broadcast)"
api POST "/api/v1/organizer/events/$EVENT_ID/cancel" "$ORGANIZER_TOKEN" \
    '{"reason":"Smoke test complete"}' | jq -e '.status == "cancelled"' >/dev/null

echo "==> Visitor notification inbox"
NOTIFICATIONS="$(api GET '/api/v1/me/notifications' "$USER_TOKEN")"
jq -e '[.data[].kind] | index("booking_confirmed") != null and index("event_cancelled") != null' \
    <<<"$NOTIFICATIONS" >/dev/null

echo
echo "SMOKE TEST PASSED"
echo "  event:       $EVENT_ID"
echo "  ticket:      $TICKET_ID"
echo "  check-in:    accepted"
echo "  offline sync: duplicate (idempotent)"
echo "  cancellation: broadcast delivered"
