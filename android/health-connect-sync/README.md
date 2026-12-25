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
| `ExerciseSessionRecord` | start/end, exercise type (`WALKING` for walking; `RUNNING`/`HIKING`/`OTHER_WORKOUT` mapped from the session activity), title `Walking pad`, notes (activity, profile, user notes) |
| `DistanceRecord` | session distance in meters (omitted when zero) |
| `TotalCaloriesBurnedRecord` | session energy in kilocalories (omitted when zero) |

Each record has a deterministic `clientRecordId` derived from the session id
(`wp-ex-<id>`, `wp-dist-<id>`, `wp-cal-<id>`) and `clientRecordVersion =
System.currentTimeMillis()` at sync time. Health Connect `insertRecords`
upserts by `clientRecordId`: a higher version overwrites, a lower/equal version
is ignored. Using a fresh timestamp means re-sync is idempotent (no duplicates)
and edits to activity/notes in the desktop GUI are picked up on the next sync.

Metadata uses `Metadata.activelyRecorded` (the user started the pad session)
and `Device(type = TYPE_UNKNOWN, manufacturer = "Lichico", model = "DK-38AB-2")`.
`connect-client:1.1.0` does not expose the extended `TYPE_FITNESS_MACHINE`
constant (verified by CI compile), so the pad is attributed via
manufacturer/model with `TYPE_UNKNOWN`.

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
2. On the phone, open **Samsung Health → Settings → Health Connect**, tap
   **Get started**, allow Samsung Health data sharing, then open
   **Settings → Health Connect → App permissions → Samsung Health** and allow
   exercise, distance and calories. Turn on **Settings → Sync with Samsung
   Cloud**. (On Android 13 or lower, install/update the Health Connect app
   from Play Store; Android 14+ includes it as a system module. If you grant
   permissions via Android Settings → Health Connect instead, launch Samsung
   Health afterwards.)
3. Open **WalkingPad Health Sync**:
   - Desktop URL: `http://192.168.1.29:8787` (the desktop's LAN IP; change it
     if different)
   - Bearer token: paste from step 1
   - Tap **Grant Health Connect access** and allow exercise, distance and
     total calories write permissions.
   - Tap **Sync sessions to Health Connect**. Leave **Auto-sync every 15 min**
     checked to schedule a `WorkManager` periodic sync (network required).
4. Open Samsung Health home and pull to refresh (or reopen the app) to let it
   retrieve the new Health Connect records. The walk should appear as a walking
   exercise with distance and calories. Samsung Health retrieves new Health
   Connect data on refresh; there is no push from Health Connect.

The phone and desktop must be on the same Wi-Fi network. The bridge must have
`--host 0.0.0.0` (default) and a token (auto-created at
`~/.config/walkingpad-dk38/bridge-token`); no `--allow-control` is needed for
Health Connect sync because it only reads `/sessions`.

## Notes and limits

- Only **completed** sessions are synced; the in-progress session is available
  at `/activity` and in `/sessions` under `active`, but is not written until it
  finishes.
- Auto-sync uses a `WorkManager` `CoroutineWorker` with a 15-minute periodic
  interval (the WorkManager minimum) and a connected-network constraint. It
  only writes to Health Connect; it does not read Health Connect data, so the
  foreground-only read restriction and `READ_HEALTH_DATA_IN_BACKGROUND`
  permission do not apply. WorkManager is the mechanism Android's Health
  Connect workout guide recommends for deferred workout writes/sync.
- Health Connect is available on Android 8+ (SDK 28); on Android 14+ it is a
  system module, on Android 13 and lower the Health Connect app from Play
  Store is required. Health Connect is not supported on Wear OS: the phone
  companion is the bridge; Samsung Health on the phone then syncs with the
  Galaxy Watch through Samsung's own pipeline.
- Samsung Health's **activity tracker** data (e.g. phone step count) is not
  synchronised to Health Connect, but its **exercise tracker** data is:
  exercise session, distance, calories, heart rate, speed, power and VO2max.
  Our app writes the first three, matching Samsung's mapping.
- If Samsung Health does not show a synced session, check:
  1. **Samsung Health → Settings → Health Connect → App permissions →
     Samsung Health** has exercise/distance/calories allowed. (If you grant
     permissions via Android Settings → Health Connect instead, launch Samsung
     Health afterwards.)
  2. **Samsung Health → Settings → Sync with Samsung Cloud** is on and you
     have tapped **Sync now**.
  3. Reopen Samsung Health or pull down on its home screen; Samsung Health
     retrieves new Health Connect data when it refreshes, not by push.
  4. In Health Connect → Data and access → browse exercise/distance/calories
     to confirm the records exist from **WalkingPad Health Sync**.
- The desktop bridge does not need `--allow-control` for Health Connect sync;
  it only reads `GET /sessions`.

## Research notes (Health Connect + Samsung Health)

Sources checked (2026-12-25):

- [Samsung Developer: Health Connect FAQ](https://developer.samsung.com/health/health-connect-faq.html)
  — Samsung Health synchronises with Health Connect since 6.22.5 (October
  2022); data permission must be granted in Health Connect; Galaxy Watch data
  reaches Health Connect indirectly via Samsung Health on the phone; Health
  Connect is not supported on Wear OS.
- [Samsung Developer: Accessing Samsung Health Data through Health Connect](https://developer.samsung.com/health/blog/en/accessing-samsung-health-data-through-health-connect)
  — bidirectional sync; enable **Settings → Health Connect → Get started** and
  grant read/write permissions; new/updated Health Connect data is retrieved by
  Samsung Health; sync timing: watch reconnects, Samsung Health home opened,
  or pull-to-refresh; **Settings → Sync with Samsung Cloud** must be on; maps
  Samsung exercise session/distance/calories to the three Health Connect record
  types used here; notes that Samsung Health activity-tracker data is not
  synced to Health Connect.
- [Android Developers: Write data](https://developer.android.com/health-and-fitness/health-connect/write-data)
  — `insertRecords` upserts by `clientRecordId`; overwrite happens only when
  `clientRecordVersion` is higher; don't write zero distance/calories; time
  zone offsets; metadata attribution.
- [Android Developers: Health Connect metadata](https://developer.android.com/health-and-fitness/health-connect/metadata)
  — recording methods (`activelyRecorded` vs `autoRecorded` vs `manualEntry`),
  device type/manufacturer/model, extended device types (e.g.
  `TYPE_FITNESS_MACHINE`; not present in `connect-client:1.1.0`, so this app
  uses `TYPE_UNKNOWN` + manufacturer/model).
- [Android Developers: Workout experiences](https://developer.android.com/health-and-fitness/health-connect/experiences/workouts)
  — `ExerciseSessionRecord` fields, associated data types, and WorkManager for
  deferred writes/syncing.
- [Android Developers: Read data](https://developer.android.com/health-and-fitness/health-connect/read-data)
  — foreground vs background reads; `READ_HEALTH_DATA_IN_BACKGROUND` is only
  needed for background reads.
- [Android Developers: Data types](https://developer.android.com/health-and-fitness/health-connect/data-types)
  — exact permissions `WRITE_EXERCISE`, `WRITE_DISTANCE`,
  `WRITE_TOTAL_CALORIES_BURNED` and mandatory fields for each record type.

Open items on hardware: the app builds in CI but has not been exercised on a
Samsung phone/Health Connect instance from this workstation (the only attached
adb device is a Nexus 4). Manual and periodic sync, permission prompts, and
Samsung Health retrieval still need a phone smoke test.
