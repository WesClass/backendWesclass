#!/usr/bin/env bash
#
# Seed the SeoRoute demo database and recreate the Firebase Email/Password
# test accounts for every role.
#
# Usage:
#   ./scripts/seed_test_accounts.sh                 # seed only if DB is empty
#   ./scripts/seed_test_accounts.sh --reset         # wipe demo tables and reseed
#   ./scripts/seed_test_accounts.sh --no-firebase   # database only
#
# Requirements:
#   - PostgreSQL reachable through DATABASE_URL, with psql installed,
#     or a running `db` service from compose.yaml, or PSQL_CONTAINER=<name>
#   - jq, curl, openssl, python3 for the Firebase part
#   - secrets/firebase-service-account.json, or FCM_SERVICE_ACCOUNT_PATH
#   - firebase/google-services.json for login verification
#
# The shared password is read from TEST_ACCOUNT_PASSWORD. If unset, the
# development-only default below is used. These accounts are for demos only.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

RESET=0
FIREBASE=1
for arg in "$@"; do
  case "$arg" in
    --reset) RESET=1 ;;
    --no-firebase) FIREBASE=0 ;;
    -h|--help)
      sed -n '2,25p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "Unknown option: $arg" >&2
      exit 2
      ;;
  esac
done

if [ -f .env ]; then
  dotenv_value() {
    grep -m1 -E "^$1=" .env 2>/dev/null | cut -d= -f2- | sed -e 's/^"//' -e 's/"$//' || true
  }
  DATABASE_URL="${DATABASE_URL:-$(dotenv_value DATABASE_URL)}"
  FIREBASE_PROJECT_ID="${FIREBASE_PROJECT_ID:-$(dotenv_value FIREBASE_PROJECT_ID)}"
  FCM_SERVICE_ACCOUNT_PATH="${FCM_SERVICE_ACCOUNT_PATH:-$(dotenv_value FCM_SERVICE_ACCOUNT_PATH)}"
  BACKEND_URL="${BACKEND_URL:-$(dotenv_value BACKEND_URL)}"
  TEST_ACCOUNT_PASSWORD="${TEST_ACCOUNT_PASSWORD:-$(dotenv_value TEST_ACCOUNT_PASSWORD)}"
fi

if [ -z "${DATABASE_URL:-}" ]; then
  echo "ERROR: DATABASE_URL is not set (and .env was not found)." >&2
  exit 1
fi

DB_USER="$(python3 -c 'import sys; from urllib.parse import urlparse; u=urlparse(sys.argv[1]); print(u.username or "postgres")' "$DATABASE_URL")"
DB_NAME="$(python3 -c 'import sys; from urllib.parse import urlparse; u=urlparse(sys.argv[1]); print(u.path.lstrip("/") or "seoroute")' "$DATABASE_URL")"

if command -v psql >/dev/null 2>&1; then
  PSQL_MODE=host
elif [ -n "${PSQL_CONTAINER:-}" ] && docker inspect "$PSQL_CONTAINER" >/dev/null 2>&1; then
  PSQL_MODE=container
elif command -v docker >/dev/null 2>&1 \
  && docker compose ps --status running --services 2>/dev/null | grep -qx db; then
  PSQL_MODE=compose
else
  echo "ERROR: no PostgreSQL client available." >&2
  echo "Install psql, start compose's 'db' service, or set PSQL_CONTAINER=<container>." >&2
  exit 1
fi

psql_query() {
  case "$PSQL_MODE" in
    host) psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -tAc "$1" ;;
    container) docker exec -i "$PSQL_CONTAINER" psql -U "$DB_USER" -d "$DB_NAME" -v ON_ERROR_STOP=1 -tAc "$1" ;;
    compose) docker compose exec -T db psql -U "$DB_USER" -d "$DB_NAME" -v ON_ERROR_STOP=1 -tAc "$1" ;;
  esac
}

psql_file() {
  local file="$1"
  case "$PSQL_MODE" in
    host) psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -f "$file" ;;
    container) docker exec -i "$PSQL_CONTAINER" psql -U "$DB_USER" -d "$DB_NAME" -v ON_ERROR_STOP=1 -f - < "$file" ;;
    compose) docker compose exec -T db psql -U "$DB_USER" -d "$DB_NAME" -v ON_ERROR_STOP=1 -f - < "$file" ;;
  esac
}

echo "==> Database: $DB_NAME (user: $DB_USER, mode: $PSQL_MODE)"

if [ "$(psql_query "SELECT to_regclass('public.users') IS NOT NULL")" != "t" ]; then
  echo "==> Applying SeoRouteDB schema"
  psql_file migrations/20261124000001_init_schema.sql
fi

if [ "$(psql_query "SELECT to_regclass('public.sync_runs') IS NOT NULL")" != "t" ]; then
  echo "==> Applying backend ops migration"
  psql_file migrations/20261128000001_ops.sql
fi

USER_COUNT="$(psql_query "SELECT count(*) FROM users")"
if [ "$RESET" -eq 1 ] || [ "$USER_COUNT" = "0" ]; then
  echo "==> Seeding demo data (this resets demo tables)"
  psql_file scripts/seed.sql
else
  echo "==> Database already has $USER_COUNT users; keeping data (use --reset to reseed)"
fi

echo "==> Seeded users:"
psql_query "SELECT email || ' | ' || role FROM users ORDER BY role, email"

if [ "$FIREBASE" -eq 0 ]; then
  echo "==> Skipping Firebase account creation (--no-firebase)"
  exit 0
fi

for tool in jq curl openssl python3; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "ERROR: $tool is required for Firebase setup." >&2
    exit 1
  fi
done

SA_PATH="${FCM_SERVICE_ACCOUNT_PATH:-secrets/firebase-service-account.json}"
if [ ! -f "$SA_PATH" ]; then
  echo "ERROR: Firebase service account not found at $SA_PATH." >&2
  echo "Set FCM_SERVICE_ACCOUNT_PATH or put the key in secrets/firebase-service-account.json." >&2
  exit 1
fi

PROJECT="${FIREBASE_PROJECT_ID:-$(jq -r '.project_id // empty' "$SA_PATH")}"
if [ -z "$PROJECT" ]; then
  echo "ERROR: FIREBASE_PROJECT_ID is missing and the service account has no project_id." >&2
  exit 1
fi

PASSWORD="${TEST_ACCOUNT_PASSWORD:-GantiPasswordKuatKamu!}"
BACKEND_URL="${BACKEND_URL:-http://127.0.0.1:8080}"

TMP_DIR="$(mktemp -d)"
cleanup() { rm -rf "$TMP_DIR"; }
trap cleanup EXIT

jq -r '.private_key' "$SA_PATH" > "$TMP_DIR/key.pem"
chmod 600 "$TMP_DIR/key.pem"

b64url() {
  python3 -c 'import base64,sys; print(base64.urlsafe_b64encode(sys.stdin.buffer.read()).rstrip(b"=").decode())'
}

CLIENT_EMAIL="$(jq -r '.client_email' "$SA_PATH")"
NOW="$(date +%s)"
EXP="$((NOW + 3600))"
HEADER="$(printf '%s' '{"alg":"RS256","typ":"JWT"}' | b64url)"
CLAIMS="$(jq -nc \
  --arg iss "$CLIENT_EMAIL" \
  --arg scope "https://www.googleapis.com/auth/identitytoolkit https://www.googleapis.com/auth/firebase" \
  --arg aud "https://oauth2.googleapis.com/token" \
  --argjson iat "$NOW" --argjson exp "$EXP" \
  '{iss:$iss,scope:$scope,aud:$aud,iat:$iat,exp:$exp}' | b64url)"
SIGNING_INPUT="$HEADER.$CLAIMS"
printf '%s' "$SIGNING_INPUT" > "$TMP_DIR/input"
openssl dgst -sha256 -sign "$TMP_DIR/key.pem" "$TMP_DIR/input" | b64url > "$TMP_DIR/signature"
ASSERTION="$SIGNING_INPUT.$(cat "$TMP_DIR/signature")"

TOKEN_CODE="$(curl -sS -o "$TMP_DIR/token.json" -w '%{http_code}' \
  -X POST "https://oauth2.googleapis.com/token" \
  -H 'Content-Type: application/x-www-form-urlencoded' \
  --data-urlencode 'grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer' \
  --data-urlencode "assertion=$ASSERTION")"
if [ "$TOKEN_CODE" != "200" ]; then
  echo "ERROR: could not obtain a Google access token (HTTP $TOKEN_CODE)." >&2
  jq -r '.error_description // .error // empty' "$TMP_DIR/token.json" >&2 || true
  exit 1
fi
ACCESS_TOKEN="$(jq -r '.access_token' "$TMP_DIR/token.json")"

API_KEY="${FIREBASE_WEB_API_KEY:-}"
if [ -z "$API_KEY" ] && [ -f firebase/google-services.json ]; then
  API_KEY="$(jq -r '.client[0].api_key[0].current_key // empty' firebase/google-services.json)"
fi

firebase_lookup() {
  curl -sS -X POST \
    "https://identitytoolkit.googleapis.com/v1/projects/$PROJECT/accounts:lookup" \
    -H "Authorization: Bearer $ACCESS_TOKEN" \
    -H 'Content-Type: application/json' \
    --data "$(jq -nc --arg email "$1" '{email:[$email]}')"
}

upsert_firebase_user() {
  local email="$1" name="$2"
  local lookup local_id code response
  lookup="$(firebase_lookup "$email")"
  local_id="$(jq -r '.users[0].localId // empty' <<<"$lookup")"

  if [ -n "$local_id" ]; then
    response="$(curl -sS -w '\n%{http_code}' -X POST \
      "https://identitytoolkit.googleapis.com/v1/projects/$PROJECT/accounts:update" \
      -H "Authorization: Bearer $ACCESS_TOKEN" \
      -H 'Content-Type: application/json' \
      --data "$(jq -nc --arg id "$local_id" --arg password "$PASSWORD" --arg name "$name" \
        '{localId:$id,password:$password,emailVerified:true,displayName:$name}')")"
    code="$(tail -n1 <<<"$response")"
    if [ "$code" != "200" ]; then
      echo "ERROR: failed to update Firebase user $email (HTTP $code)" >&2
      sed '$d' <<<"$response" >&2
      return 1
    fi
    echo "    updated  $email"
  else
    response="$(curl -sS -w '\n%{http_code}' -X POST \
      "https://identitytoolkit.googleapis.com/v1/projects/$PROJECT/accounts" \
      -H "Authorization: Bearer $ACCESS_TOKEN" \
      -H 'Content-Type: application/json' \
      --data "$(jq -nc --arg email "$email" --arg password "$PASSWORD" --arg name "$name" \
        '{email:$email,password:$password,emailVerified:true,displayName:$name}')")"
    code="$(tail -n1 <<<"$response")"
    if [ "$code" != "200" ]; then
      echo "ERROR: failed to create Firebase user $email (HTTP $code)" >&2
      sed '$d' <<<"$response" >&2
      return 1
    fi
    echo "    created  $email"
  fi
}

signin_firebase() {
  curl -sS -X POST \
    "https://identitytoolkit.googleapis.com/v1/accounts:signInWithPassword?key=$API_KEY" \
    -H 'Content-Type: application/json' \
    --data "$(jq -nc --arg email "$1" --arg password "$PASSWORD" \
      '{email:$email,password:$password,returnSecureToken:true}')"
}

echo "==> Firebase project: $PROJECT"
echo "==> Creating/updating Email/Password accounts"

ACCOUNTS="$(cat <<'ACCOUNTS'
admin@seoroute.example|App Admin|admin|
organizer@hanganglive.example|Hangang Live EO|organizer|00000000-0000-0000-0000-000000000002
gate1@hanganglive.example|Gate Staff 1|ticketing|00000000-0000-0000-0000-000000000002
attendee1@example.com|Kim Minji|attendee|
attendee2@example.com|Budi Santoso|attendee|
ACCOUNTS
)"

while IFS='|' read -r email name role organizer_id; do
  [ -z "$email" ] && continue
  upsert_firebase_user "$email" "$name"
done <<<"$ACCOUNTS"

if [ -z "$API_KEY" ]; then
  echo "==> firebase/google-services.json not found; skipping login verification"
else
  if curl -fsS "$BACKEND_URL/ready" >/dev/null 2>&1; then
    echo "==> Verifying Firebase password login through $BACKEND_URL"
    while IFS='|' read -r email name role organizer_id; do
      [ -z "$email" ] && continue
      signin="$(signin_firebase "$email")"
      id_token="$(jq -r '.idToken // empty' <<<"$signin")"
      if [ -z "$id_token" ]; then
        echo "ERROR: password sign-in failed for $email" >&2
        jq -r '.error.message // empty' <<<"$signin" >&2 || true
        exit 1
      fi
      sync="$(curl -sS -X POST "$BACKEND_URL/api/v1/auth/sync" \
        -H 'Content-Type: application/json' \
        --data "$(jq -nc --arg token "$id_token" '{id_token:$token}')")"
      actual_role="$(jq -r '.user.role // empty' <<<"$sync")"
      actual_org="$(jq -r '.user.organizer_id // empty' <<<"$sync")"
      if [ "$actual_role" != "$role" ]; then
        echo "ERROR: $email expected role $role, got ${actual_role:-none}" >&2
        jq -r '.error.message // empty' <<<"$sync" >&2 || true
        exit 1
      fi
      if [ -n "$organizer_id" ] && [ "$actual_org" != "$organizer_id" ]; then
        echo "ERROR: $email expected organizer $organizer_id, got ${actual_org:-none}" >&2
        exit 1
      fi
      printf '    %-32s %-9s OK\n' "$email" "$role"
    done <<<"$ACCOUNTS"
  else
    echo "==> Backend is not reachable at $BACKEND_URL; skipping login verification"
  fi
fi

mkdir -p secrets
cat > secrets/test-accounts.txt <<EOF
WesClass / SeoRoute test accounts
Firebase project: $PROJECT
Login method: Firebase Email/Password
Shared password: $PASSWORD

Email                          Role        Notes
-----------------------------  ----------  ------------------------------------------
admin@seoroute.example         admin       Full admin API access
organizer@hanganglive.example  organizer   Hangang Live Productions
gate1@hanganglive.example      ticketing   Gate staff for Hangang Live Productions
attendee1@example.com          attendee    Kim Minji
attendee2@example.com          attendee    Budi Santoso

Flow:
1. Firebase signInWithEmailAndPassword(email, password)
2. user.getIdToken()
3. POST /api/v1/auth/sync { "id_token": "<firebase-id-token>" }
4. Use the returned WesClass access_token as "Authorization: Bearer <token>"

These are demo accounts only. Do not use them with real personal data.
EOF
chmod 600 secrets/test-accounts.txt

echo
echo "Test accounts ready. Password: $PASSWORD"
echo "Credentials written to secrets/test-accounts.txt"
