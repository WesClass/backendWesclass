# Firebase Setup

Firebase is used for two independent things:

| Feature | What it does | Backend config |
| --- | --- | --- |
| **Firebase Authentication** | Android gets a Google ID token; backend verifies it and issues a WesClass/SeoRoute JWT | `FIREBASE_PROJECT_ID` |
| **Firebase Cloud Messaging (FCM)** | Backend sends push notifications to Android devices | service-account JSON (`FCM_SERVICE_ACCOUNT_PATH`) |

You can enable Authentication without FCM. Without FCM, notifications are still stored in the in-app
inbox (`/api/v1/me/notifications`); only push delivery is disabled.

## Current project

| Item | Value |
| --- | --- |
| Firebase project ID | `mobdevfinpro` |
| Android app | `SeoRoute Android` |
| Package name | `com.example.seoroute` |
| Firebase App ID | `1:943460087410:android:93bc42a741b3d150aa34eb` |
| Google Sign-In | enabled via `firebase deploy --only auth` |
| Email/Password Sign-In | enabled (`firebase.json` → `providers.emailPassword`) |
| Android config file | `firebase/google-services.json` (gitignored; copy to the Android app module) |
| Backend env | `FIREBASE_PROJECT_ID=mobdevfinpro`, `FCM_SERVICE_ACCOUNT_PATH=./secrets/firebase-service-account.json` |
| FCM service account | configured and verified (invalid test token was rejected/deleted) |
| Android debug SHA-1 | `1B:39:9D:5E:66:B7:86:48:2F:EE:58:F9:DA:21:7F:37:54:F9:1D:21` |
| Android debug SHA-256 | `7C:92:F2:75:31:1A:87:ED:E1:05:04:C3:8B:54:58:9A:3B:C5:76:AE:5D:25:E1:FD:3C:36:70:92:E2:D2:9E:0E` |
| Android release SHA-1 | `F2:5D:21:CB:D1:AE:E3:27:F4:6A:E0:7C:6E:37:63:A0:F5:55:0C:D4` |
| Android release SHA-256 | `A7:3A:34:1C:9F:27:F8:FB:A2:C9:8C:4E:D6:F3:44:CD:C8:34:69:4E:58:CB:A1:59:3F:B0:1A:6A:5F:F4:B2:DE` |
| `google-services.json` | regenerated after registering both debug and release fingerprints |

---

## 1. Create the Firebase project

1. Open <https://console.firebase.google.com/>.
2. **Add project** → choose a name (e.g. `seoroute`) → create.
3. Note the **Project ID** (not necessarily the display name). It looks like `seoroute-1a2b3`.
   This becomes `FIREBASE_PROJECT_ID`.

## 2. Add the Android app

1. In the project, click the Android icon → **Add app**.
2. Enter the Android package name used by the app (for example `com.wesclass.seoroute`).
   It must match the `applicationId` in the Android `build.gradle`.
3. Download **`google-services.json`** and give it to the Android team. It belongs in the Android
   `app/` module; it is not needed by the backend.
4. The Android project needs the Google Services Gradle plugin and Firebase SDK dependencies. Follow
   the setup wizard.

## 3. Enable Google Sign-In

1. Firebase Console → **Authentication** → **Get started**.
2. **Sign-in method** → **Google** → enable.
3. Set a project support email.
4. Add the Android app’s **SHA-1** and **SHA-256** fingerprints:
   - Firebase Console → Project settings → Your apps → Android app → **Add fingerprint**.
   - Get debug fingerprints with:
     ```bash
     keytool -list -v -keystore ~/.android/debug.keystore \
       -alias androiddebugkey -storepass android -keypass android
     ```
   - Add the release keystore fingerprints too before the demo.
   - Register a fingerprint with the CLI:
     ```bash
     npx -y firebase-tools@latest apps:android:sha:create \
       1:943460087410:android:93bc42a741b3d150aa34eb <SHA1-or-SHA256>
     ```
   - Regenerate the Android config after adding fingerprints:
     ```bash
     npx -y firebase-tools@latest apps:sdkconfig ANDROID \
       1:943460087410:android:93bc42a741b3d150aa34eb --project mobdevfinpro \
       > firebase/google-services.json
     ```
5. Make sure the Android app uses the Firebase `GoogleAuthProvider` / Credential Manager flow and
   obtains an **ID token**, not just an access token.

### Enable Email/Password sign-in

The demo project also enables Firebase Email/Password. It is declared in `firebase.json`:

```json
{ "auth": { "providers": { "emailPassword": true, "googleSignIn": { "...": "..." } } } }
```

Apply it with:

```bash
npx -y firebase-tools@latest deploy --only auth --project mobdevfinpro
```

Android flow:

```kotlin
FirebaseAuth.getInstance()
    .signInWithEmailAndPassword(email, password)
    .addOnSuccessListener { result ->
        val user = result.user!!
        if (!user.isEmailVerified) {
            user.sendEmailVerification()
            // Ask the user to verify, then reload the user and fetch a fresh token.
        } else {
            user.getIdToken(false).addOnSuccessListener { token ->
                // POST /api/v1/auth/sync { "id_token": token.token }
            }
        }
    }
```

The backend never receives the password. It requires `email_verified: true` in the Firebase token;
unverified accounts receive `401` with `Firebase account email address is not verified`.


The Android client sends the ID token to:

```http
POST /api/v1/auth/sync
Content-Type: application/json

{ "id_token": "<firebase-id-token>" }
```

The backend verifies it against Google’s public JWKS, checks `aud`/`iss` against
`FIREBASE_PROJECT_ID`, requires `email_verified: true`, then returns a WesClass JWT.

Seeded demo rows have placeholder `firebase_uid` values starting with `dev-`. On the first real Firebase
login with the same verified email, the backend adopts that row and replaces the placeholder UID. An
account already linked to a non-placeholder Firebase UID cannot be taken over by email match (409).

## 4. Create the FCM service account

Only needed if you want push notifications.

1. Firebase Console → **Project settings** (gear) → **Service accounts**.
2. Click **Generate new private key** → confirm.
3. A `.json` file downloads. It contains `project_id`, `client_email`, and `private_key`.
4. Move it outside the repository or into the ignored `secrets/` directory:

```bash
mkdir -p secrets
mv ~/Downloads/seoroute-firebase-adminsdk-xxxxx.json \
  secrets/firebase-service-account.json
```

`secrets/` is in `.gitignore`. Never commit this file or paste its private key into chat.

### Configure the backend

Preferred `.env`:

```env
FIREBASE_PROJECT_ID=seoroute-1a2b3
FCM_SERVICE_ACCOUNT_PATH=./secrets/firebase-service-account.json
```

If the service account is configured and `FIREBASE_PROJECT_ID` is omitted, the backend uses the
service account’s `project_id` for token verification too.

Alternative: set the three legacy values:

```env
FCM_PROJECT_ID=seoroute-1a2b3
FCM_CLIENT_EMAIL=firebase-adminsdk-xxxxx@seoroute-1a2b3.iam.gserviceaccount.com
FCM_PRIVATE_KEY="-----BEGIN PRIVATE KEY-----\n...\n-----END PRIVATE KEY-----\n"
```

`FCM_SERVICE_ACCOUNT_JSON` is also supported for platforms that inject secrets as a single JSON
string, but a file path is safer.

### Docker Compose

`compose.yaml` mounts `./secrets` into the API container at `/app/secrets` and passes
`FCM_SERVICE_ACCOUNT_PATH` through. Use:

```env
FCM_SERVICE_ACCOUNT_PATH=./secrets/firebase-service-account.json
```

## 5. Verify backend configuration

Start the backend and call:

```bash
curl http://localhost:8080/ready
```

Expected when everything is configured:

```json
{
  "status": "ready",
  "database": true,
  "firebase_auth_configured": true,
  "fcm_configured": true,
  "version": "0.1.0"
}
```

`firebase_auth_configured` is true when `FIREBASE_PROJECT_ID` (or the FCM service account’s project)
is set. `fcm_configured` is true when a complete service account is loaded.

## 6. Android integration checklist

### Authentication

- [ ] `google-services.json` is in the Android `app/` module.
- [ ] Google sign-in is enabled in Firebase Authentication.
- [ ] Debug and release SHA-1/SHA-256 fingerprints are registered.
- [ ] The app obtains the Firebase **ID token**:

```kotlin
FirebaseAuth.getInstance().currentUser
    ?.getIdToken(true)
    ?.addOnSuccessListener { result ->
        // POST result.token to /api/v1/auth/sync
    }
```

- [ ] Store the returned WesClass JWT and send it as `Authorization: Bearer <jwt>`.
- [ ] Verify a new user appears in the `users` table with role `attendee`.

### Push notifications

- [ ] Firebase Cloud Messaging is enabled (it is by default).
- [ ] The app obtains the FCM registration token:

```kotlin
FirebaseMessaging.getInstance().token.addOnSuccessListener { fcmToken ->
    // POST /api/v1/me/device-tokens { "fcm_token": fcmToken, "platform": "android" }
}
```

- [ ] The backend has the service account configured (`fcm_configured: true`).
- [ ] Create/cancel a booking and confirm the push arrives.
- [ ] If no push arrives, check the inbox endpoint first; the notification row should exist even if
      push delivery failed.

## 7. Common errors

| Symptom | Likely cause |
| --- | --- |
| `/auth/sync` returns `503 service_unavailable` | `FIREBASE_PROJECT_ID` is not configured |
| `/auth/sync` returns `401` | Wrong project ID, expired token, or wrong Firebase project |
| Google sign-in fails on Android | Missing SHA fingerprint or Google provider not enabled |
| FCM push returns 401/403 | Service account key is wrong/revoked, or FCM API unavailable |
| FCM push 404 / `Unregistered` | Device token is stale; app should re-register |
| FCM private key parse error | Use `FCM_SERVICE_ACCOUNT_PATH` instead of manually escaping PEM |
| Notifications appear in app but no push | FCM not configured, no device token, or push failed (best effort) |

## Security notes

- The service-account JSON is a secret with admin messaging permissions. Keep it out of git,
  Docker images, screenshots, and chat.
- Rotate the key immediately if it leaks: Firebase Console → Service accounts → delete the old key
  and generate a new one.
- `DEV_AUTH_ENABLED` must be `false` in production.
- `FIREBASE_PROJECT_ID` is not secret; it identifies the project whose ID tokens are accepted.
