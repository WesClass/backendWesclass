#!/usr/bin/env bash
# End-to-end smoke test against a running SeoRoute backend.
# Usage: BASE_URL=http://127.0.0.1:8080 ./scripts/smoke.sh
set -euo pipefail

BASE_URL="${BASE_URL:-http://127.0.0.1:8080}"
DEV_SUFFIX="${DEV_SUFFIX:-$(date +%s)}"
ORGANIZER_EMAIL="organizer+${DEV_SUFFIX}@seoroute.dev"
ATTENDEE_EMAIL="attendee+${DEV_SUFFIX}@seoroute.dev"
TICKETING_EMAIL="ticketing+${DEV_SUFFIX}@seoroute.dev"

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
        -d "{\"email\":\"$email\",\"name\":\"$name\",\"role\":\"$role\"}"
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
ORGANIZER_TOKEN="$(dev_login "$ORGANIZER_EMAIL" 'Smoke Organizer' organizer | jq -r '.access_token')"
ATTENDEE_TOKEN="$(dev_login "$ATTENDEE_EMAIL" 'Smoke Attendee' attendee | jq -r '.access_token')"
TICKETING_TOKEN="$(dev_login "$TICKETING_EMAIL" 'Smoke Gate Staff' ticketing | jq -r '.access_token')"

echo "==> Creating an outdoor free_booking event"
START_AT="$(date -u -d '+2 hours' '+%Y-%m-%dT%H:%M:%SZ')"
END_AT="$(date -u -d '+4 hours' '+%Y-%m-%dT%H:%M:%SZ')"
EVENT_RESPONSE="$(api POST /api/v1/organizer/events "$ORGANIZER_TOKEN" "$(jq -nc \
    --arg title "Smoke Test Night Run" \
    --arg starts_at "$START_AT" \
    --arg ends_at "$END_AT" \
    '{title:$title, description:"End-to-end smoke event", category:"Sports",
      start_time:$starts_at, end_time:$ends_at,
      venue_name:"Banpo Hangang Park", district:"Seocho-gu",
      latitude:37.5110, longitude:126.9960, is_outdoor:true,
      access_type:"free_booking", price:0, capacity:25}')")"
EVENT_ID="$(jq -r '.id' <<<"$EVENT_RESPONSE")"
jq -e '.status == "published" and .remaining_capacity == 25' <<<"$EVENT_RESPONSE" >/dev/null

echo "==> Attendee books a ticket"
BOOKING_RESPONSE="$(api POST "/api/v1/events/$EVENT_ID/book" "$ATTENDEE_TOKEN" '{}')"
TICKET_ID="$(jq -r '.id' <<<"$BOOKING_RESPONSE")"
jq -e '.status == "registered"' <<<"$BOOKING_RESPONSE" >/dev/null

echo "==> Ticketing staff downloads the offline ticket manifest"
MANIFEST="$(api GET "/api/v1/ticketing/events/$EVENT_ID/tickets" "$TICKETING_TOKEN")"
jq -e --arg id "$TICKET_ID" '.tickets | map(.id) | index($id) != null' <<<"$MANIFEST" >/dev/null

echo "==> Attendee generates a dynamic HMAC QR token"
QR_RESPONSE="$(api GET "/api/v1/me/tickets/$TICKET_ID/qr" "$ATTENDEE_TOKEN")"
QR_TOKEN="$(jq -r '.token' <<<"$QR_RESPONSE")"
jq -e '.algorithm == "HMAC-SHA256" and .period_secs == 15 and (.token | length > 20)' \
    <<<"$QR_RESPONSE" >/dev/null

echo "==> Online check-in"
CHECKIN="$(api POST "/api/v1/ticketing/events/$EVENT_ID/check-in" "$TICKETING_TOKEN" \
    "$(jq -nc --arg token "$QR_TOKEN" '{qr_token:$token, device_id:"smoke-device"}')")"
jq -e '.result == "accepted"' <<<"$CHECKIN" >/dev/null

echo "==> Offline scan sync (idempotent duplicate)"
CLIENT_SCAN_ID="$(cat /proc/sys/kernel/random/uuid)"
SYNC="$(api POST "/api/v1/ticketing/events/$EVENT_ID/scans" "$TICKETING_TOKEN" \
    "$(jq -nc --arg token "$QR_TOKEN" --arg ticket "$TICKET_ID" --arg scan_id "$CLIENT_SCAN_ID" \
        '{device_id:"smoke-device", scans:[{
            client_scan_id:$scan_id, ticket_id:$ticket,
            qr_token:$token, scanned_at:((now + 2) | todate)}]}')")"
jq -e '.synced == 1 and .results[0].result == "duplicate"' <<<"$SYNC" >/dev/null

echo "==> Ticketing statistics"
api GET "/api/v1/ticketing/events/$EVENT_ID/stats" "$TICKETING_TOKEN" | \
    jq -e '.checked_in >= 1 and .total >= 1' >/dev/null

echo "==> Organizer cancels the event (broadcast)"
api POST "/api/v1/organizer/events/$EVENT_ID/cancel" "$ORGANIZER_TOKEN" \
    '{"reason":"Smoke test complete"}' | jq -e '.status == "cancelled"' >/dev/null

echo "==> Attendee notification inbox"
NOTIFICATIONS="$(api GET '/api/v1/me/notifications' "$ATTENDEE_TOKEN")"
jq -e '[.data[].type] | index("booking_confirmed") != null and index("event_cancelled") != null' \
    <<<"$NOTIFICATIONS" >/dev/null

echo
echo "SMOKE TEST PASSED"
echo "  event:        $EVENT_ID"
echo "  ticket:       $TICKET_ID"
echo "  check-in:     accepted"
echo "  offline sync: duplicate (idempotent)"
echo "  cancellation: broadcast delivered"
