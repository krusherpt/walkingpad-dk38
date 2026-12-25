# WalkingPad → Samsung Health sync (Android companion)

This small Android app reads completed walking sessions from the
`walkingpad-dk38` desktop HTTP bridge (`GET /sessions`) and writes them to
**Android Health Connect**. Samsung Health synchronises with Health Connect in
both directions, so Health Connect exercise sessions, distance and calories
appear in Samsung Health's daily activity/exercise history.

Why this path:

- Samsung Health's own write SDK (Samsung Health Data SDK) requires Samsung
  partner registration/access codes and package/signature approval.
- Samsung Health supports **Health Connect bidirectional sync** since version
  6.22.5 (October 2022). Samsung documents that apps can write Health Connect
  records and Samsung Health retrieves them. See:
  - [Accessing Samsung Health Data through Health Connect](https://developer.samsung.com/health/blog/en/accessing-samsung-health-data-through-health-connect)
  - [Health Connect workout sessions](https://developer.android.com/health-and-fitness/health-connect/experiences/workouts)
  - [Health Connect data types / permissions](https://developer.android.com/health-and-fitness/health-connect/data-types)

## What it writes

For each completed session returned by the desktop bridge:

| Health Connect record | Fields |
| --- | --- |
| `ExerciseSessionRecord` | start/end, `EXERCISE_TYPE_WALKING`, title `Walking pad`, notes (activity, profile, user notes) |
| `DistanceRecord` | session distance in meters |
| `TotalCaloriesBurnedRecord` | session energy in kilocalories |

Each record has a deterministic `clientRecordId` derived from the session id
(`wp-ex-<id>`, `wp-dist-<id>`, `wp-cal-<id>`) and a fresh `clientRecordVersion`,
so re-syncing the same session updates/upserts instead of creating duplicates.
The app only requests write permissions for these three types; it does not read
your health data.

## Build and install

Requirements: Android Studio with **compileSdk 36** and **AGP 8.9.1+**
(required by `androidx.health.connect:connect-client:1.1.0`), or a matching
Gradle/JDK 17 setup. The project is compiled in the repository's GitHub Actions
`android` CI job (debug APK uploaded as the `walkingpad-health-sync-debug`
artifact); this workstation has no Android SDK, so local builds were not run.
Download the CI-built APK with:

```sh
gh run download -n walkingpad-health-sync-debug
```

```sh
cd android/health-connect-sync
# with Android Studio: open this folder and Run, or with Gradle installed:
gradle :app:assembleDebug
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

## Phone setup

1. Make sure the desktop bridge is running with the default LAN bind
   (`0.0.0.0:8787`) and read the token:
   ```sh
   cat ~/.config/walkingpad-dk38/bridge-token
   ```
2. On the phone, open **Samsung Health → Settings → Health Connect**, connect
   Samsung Health to Health Connect and allow sharing/sync. (On Android 13 or
   lower, install/update the Health Connect app from Play Store; Android 14+
   includes it as a system module.)
3. Open **WalkingPad Health Sync**:
   - Desktop URL: `http://192.168.1.29:8787` (the desktop's LAN IP; change it
     if different)
   - Bearer token: paste from step 1
   - Tap **Grant Health Connect access** and allow exercise, distance and
     total calories write permissions.
   - Tap **Sync sessions to Health Connect**.
4. Open Samsung Health home and pull to refresh (or reopen the app) to let it
   retrieve the new Health Connect records. The walk should appear as a walking
   exercise with distance and calories.

The phone and desktop must be on the same Wi-Fi network. The bridge must have
`--host 0.0.0.0` (default) and a token (auto-created at
`~/.config/walkingpad-dk38/bridge-token`); no `--allow-control` is needed for
Health Connect sync because it only reads `/sessions`.

## Notes and limits

- Only **completed** sessions are synced; the in-progress session is available
  at `/activity` and in `/sessions` under `active`, but is not written until it
  finishes.
- This app is a manual-sync client. For automatic background sync add a
  `WorkManager` periodic worker; Health Connect write permissions and network
  access still apply.
- If Samsung Health does not show a synced session, check: Health Connect →
  Data and access → Samsung Health has read permissions; Samsung Health → Sync
  with Samsung Cloud; and reopen/pull-to-refresh Samsung Health.
