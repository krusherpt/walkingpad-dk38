package win.nyanko.walkingpad.healthsync

import android.content.Context
import androidx.health.connect.client.HealthConnectClient
import androidx.health.connect.client.permission.HealthPermission
import androidx.health.connect.client.records.DistanceRecord
import androidx.health.connect.client.records.ExerciseSessionRecord
import androidx.health.connect.client.records.Record
import androidx.health.connect.client.records.TotalCaloriesBurnedRecord
import androidx.health.connect.client.records.metadata.Device
import androidx.health.connect.client.records.metadata.Metadata
import androidx.health.connect.client.units.Energy
import androidx.health.connect.client.units.Length
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL
import java.time.OffsetDateTime

data class SyncResult(
    val synced: Int,
    val skipped: Int,
    val total: Int,
    val firstError: String? = null,
)

/**
 * Shared sync logic used by both the foreground UI and the WorkManager worker.
 *
 * Health Connect upsert semantics (verified against Android docs): records with
 * the same clientRecordId are replaced only when clientRecordVersion is higher
 * than the existing record's version. We use the current epoch millis as the
 * version, so every sync is an idempotent overwrite (no duplicates) and edits
 * to notes/activity in the desktop GUI are picked up on the next sync.
 */
object SyncEngine {
    const val PREFS_NAME = "walkingpad_sync"
    const val KEY_URL = "url"
    const val KEY_TOKEN = "token"
    const val KEY_AUTO_SYNC = "auto_sync"
    const val KEY_LAST_SYNC = "last_sync"
    const val KEY_LAST_SYNC_MS = "last_sync_ms"

    val writePermissions = setOf(
        HealthPermission.getWritePermission(ExerciseSessionRecord::class),
        HealthPermission.getWritePermission(DistanceRecord::class),
        HealthPermission.getWritePermission(TotalCaloriesBurnedRecord::class),
    )

    // connect-client 1.1.0 does not expose the extended TYPE_FITNESS_MACHINE
    // constant, so attribute the pad via manufacturer/model with TYPE_UNKNOWN.
    private val PAD_DEVICE = Device(
        type = Device.TYPE_UNKNOWN,
        manufacturer = "Lichico",
        model = "DK-38AB-2",
    )

    suspend fun sync(context: Context, baseUrl: String, token: String): SyncResult {
        val client = HealthConnectClient.getOrCreate(context)
        val granted = client.permissionController.getGrantedPermissions()
        if (!granted.containsAll(writePermissions)) {
            throw SecurityException("Health Connect write permissions not granted")
        }
        val sessions = withContext(Dispatchers.IO) { fetchSessions(baseUrl, token) }
        var synced = 0
        var skipped = 0
        var firstError: String? = null
        for (i in 0 until sessions.length()) {
            val session = sessions.optJSONObject(i) ?: continue
            try {
                if (syncSession(client, session)) synced++ else skipped++
            } catch (e: Exception) {
                skipped++
                if (firstError == null) firstError = e.message ?: e.javaClass.simpleName
            }
        }
        return SyncResult(synced, skipped, sessions.length(), firstError)
    }

    fun summary(result: SyncResult): String {
        val base = "Synced ${result.synced} sessions" +
            if (result.skipped > 0) " (${result.skipped} skipped)" else ""
        return if (result.firstError != null) "$base; error: ${result.firstError}" else base
    }

    private suspend fun syncSession(client: HealthConnectClient, session: JSONObject): Boolean {
        val id = session.optString("id").trim()
        if (id.isEmpty()) return false
        val started = runCatching { OffsetDateTime.parse(session.getString("started_at")) }.getOrNull()
            ?: return false
        val ended = runCatching { OffsetDateTime.parse(session.getString("ended_at")) }.getOrNull()
            ?: return false
        if (!ended.isAfter(started)) return false

        val distanceM = session.optDouble("distance_m", 0.0).let {
            if (it.isFinite() && it > 0.0) it else 0.0
        }
        val kcal = session.optDouble("energy_kcal", 0.0).let {
            if (it.isFinite() && it > 0.0) it else 0.0
        }
        val activity = session.optString("activity", "walking").trim().ifBlank { "walking" }
        val profile = session.optString("profile_id", "default").trim()
        val notes = buildString {
            append("Walking pad")
            if (activity.isNotBlank()) append(" · $activity")
            if (profile.isNotBlank() && profile != "default") append(" · profile $profile")
            val userNotes = session.optString("notes", "").trim()
            if (userNotes.isNotEmpty()) append("\n$userNotes")
        }
        val title = if (activity.equals("walking", ignoreCase = true)) {
            "Walking pad"
        } else {
            "Walking pad · $activity"
        }
        val version = System.currentTimeMillis()
        fun metadata(suffix: String): Metadata = Metadata.activelyRecorded(
            device = PAD_DEVICE,
            clientRecordId = "wp-$suffix-$id",
            clientRecordVersion = version,
        )

        val records = mutableListOf<Record>()
        records += ExerciseSessionRecord(
            metadata = metadata("ex"),
            startTime = started.toInstant(),
            startZoneOffset = started.offset,
            endTime = ended.toInstant(),
            endZoneOffset = ended.offset,
            exerciseType = exerciseTypeFor(activity),
            title = title,
            notes = notes,
        )
        // Health Connect guidance: do not write zero distance/calories when the
        // value is missing or zero for an inactive session.
        if (distanceM > 0.0) {
            records += DistanceRecord(
                metadata = metadata("dist"),
                startTime = started.toInstant(),
                startZoneOffset = started.offset,
                endTime = ended.toInstant(),
                endZoneOffset = ended.offset,
                distance = Length.meters(distanceM),
            )
        }
        if (kcal > 0.0) {
            records += TotalCaloriesBurnedRecord(
                metadata = metadata("cal"),
                startTime = started.toInstant(),
                startZoneOffset = started.offset,
                endTime = ended.toInstant(),
                endZoneOffset = ended.offset,
                energy = Energy.kilocalories(kcal),
            )
        }
        client.insertRecords(records)
        return true
    }

    private fun exerciseTypeFor(activity: String): Int {
        val a = activity.lowercase()
        return when {
            a.contains("run") -> ExerciseSessionRecord.EXERCISE_TYPE_RUNNING
            a.contains("hik") -> ExerciseSessionRecord.EXERCISE_TYPE_HIKING
            a.isEmpty() || a.contains("walk") -> ExerciseSessionRecord.EXERCISE_TYPE_WALKING
            else -> ExerciseSessionRecord.EXERCISE_TYPE_OTHER_WORKOUT
        }
    }

    private fun fetchSessions(baseUrl: String, token: String): JSONArray {
        val connection = URL("${baseUrl.trimEnd('/')}/sessions").openConnection() as HttpURLConnection
        connection.requestMethod = "GET"
        connection.connectTimeout = 5_000
        connection.readTimeout = 10_000
        connection.setRequestProperty("Authorization", "Bearer $token")
        connection.setRequestProperty("Accept", "application/json")
        try {
            val code = connection.responseCode
            if (code != 200) {
                val errorBody = connection.errorStream?.bufferedReader()?.use { it.readText() } ?: ""
                throw IOException("HTTP $code: $errorBody")
            }
            val body = connection.inputStream.bufferedReader().use { it.readText() }
            return JSONObject(body).optJSONArray("sessions") ?: JSONArray()
        } finally {
            connection.disconnect()
        }
    }
}
