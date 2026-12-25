package win.nyanko.walkingpad.healthsync

import android.os.Bundle
import android.text.InputType
import android.view.ViewGroup
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import androidx.activity.ComponentActivity
import androidx.health.connect.client.HealthConnectClient
import androidx.health.connect.client.PermissionController
import androidx.health.connect.client.permission.HealthPermission
import androidx.health.connect.client.records.DistanceRecord
import androidx.health.connect.client.records.ExerciseSessionRecord
import androidx.health.connect.client.records.Record
import androidx.health.connect.client.records.TotalCaloriesBurnedRecord
import androidx.health.connect.client.records.metadata.Device
import androidx.health.connect.client.records.metadata.Metadata
import androidx.health.connect.client.units.Energy
import androidx.health.connect.client.units.Length
import androidx.lifecycle.lifecycleScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL
import java.time.OffsetDateTime

/**
 * Pulls completed walking sessions from walkingpad-dk38's HTTP bridge and
 * writes them to Android Health Connect, which Samsung Health synchronises
 * with in both directions.
 */
class MainActivity : ComponentActivity() {
    private val prefs by lazy { getSharedPreferences("walkingpad_sync", MODE_PRIVATE) }

    private val writePermissions = setOf(
        HealthPermission.getWritePermission(ExerciseSessionRecord::class),
        HealthPermission.getWritePermission(DistanceRecord::class),
        HealthPermission.getWritePermission(TotalCaloriesBurnedRecord::class),
    )

    private var healthClient: HealthConnectClient? = null
    private lateinit var urlEdit: EditText
    private lateinit var tokenEdit: EditText
    private lateinit var statusView: TextView
    private lateinit var syncButton: Button
    private lateinit var grantButton: Button

    private val requestPermissions =
        registerForActivityResult(PermissionController.createRequestPermissionResultContract()) { granted ->
            if (granted.containsAll(writePermissions)) {
                setStatus("Health Connect permissions granted. Tap Sync now.")
            } else {
                setStatus("Health Connect permissions were not all granted.")
            }
        }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        urlEdit = EditText(this).apply {
            hint = "http://192.168.1.29:8787"
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
            setText(prefs.getString("url", "http://192.168.1.29:8787"))
        }
        tokenEdit = EditText(this).apply {
            hint = "bearer token from ~/.config/walkingpad-dk38/bridge-token"
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD
            setText(prefs.getString("token", ""))
        }
        statusView = TextView(this).apply {
            textSize = 15f
            setPadding(0, 24, 0, 24)
        }
        grantButton = Button(this).apply {
            text = "Grant Health Connect access"
            setOnClickListener { grantPermissions() }
        }
        syncButton = Button(this).apply {
            text = "Sync sessions to Health Connect"
            setOnClickListener { syncNow() }
        }

        val layout = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(48, 64, 48, 64)
        }
        fun add(view: android.view.View) {
            layout.addView(
                view,
                LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT,
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                ).apply { setMargins(0, 12, 0, 12) },
            )
        }

        add(TextView(this).apply {
            text = "WalkingPad → Health Connect → Samsung Health"
            textSize = 22f
        })
        add(TextView(this).apply {
            text = "Desktop bridge URL"
            textSize = 14f
        })
        add(urlEdit)
        add(TextView(this).apply {
            text = "Bearer token"
            textSize = 14f
        })
        add(tokenEdit)
        add(grantButton)
        add(syncButton)
        add(statusView)
        add(TextView(this).apply {
            text = "Setup: in Samsung Health enable Settings → Health Connect sync. " +
                "This app only writes completed walking sessions (exercise, distance, calories) " +
                "with stable client record ids, so re-syncing updates instead of duplicating."
            textSize = 13f
        })

        setContentView(ScrollView(this).apply { addView(layout) })

        val status = HealthConnectClient.getSdkStatus(this)
        healthClient = when (status) {
            HealthConnectClient.SDK_AVAILABLE -> HealthConnectClient.getOrCreate(this)
            HealthConnectClient.SDK_UNAVAILABLE_PROVIDER_UPDATE_REQUIRED -> {
                setStatus("Health Connect needs an update on this phone.")
                null
            }
            else -> {
                setStatus("Health Connect is unavailable. On Android 13 or lower install Health Connect from Play Store.")
                null
            }
        }
        if (healthClient != null) {
            setStatus("Ready. Tap Sync now after granting Health Connect access.")
        }
    }

    private fun setStatus(message: String) {
        statusView.text = message
    }

    private fun grantPermissions() {
        val client = healthClient
        if (client == null) {
            setStatus("Health Connect is unavailable on this phone.")
            return
        }
        lifecycleScope.launch {
            val granted = client.permissionController.getGrantedPermissions()
            if (granted.containsAll(writePermissions)) {
                setStatus("Health Connect permissions already granted.")
            } else {
                requestPermissions.launch(writePermissions)
            }
        }
    }

    private fun syncNow() {
        val client = healthClient
        if (client == null) {
            setStatus("Health Connect is unavailable on this phone.")
            return
        }
        val url = urlEdit.text.toString().trim().trimEnd('/')
        val token = tokenEdit.text.toString().trim()
        if (url.isEmpty() || token.isEmpty()) {
            setStatus("Enter the desktop bridge URL and bearer token first.")
            return
        }
        prefs.edit().putString("url", url).putString("token", token).apply()

        lifecycleScope.launch {
            try {
                val granted = client.permissionController.getGrantedPermissions()
                if (!granted.containsAll(writePermissions)) {
                    setStatus("Grant Health Connect write permissions first.")
                    requestPermissions.launch(writePermissions)
                    return@launch
                }
                setStatus("Fetching sessions…")
                val sessions = withContext(Dispatchers.IO) { fetchSessions(url, token) }
                var synced = 0
                var skipped = 0
                for (i in 0 until sessions.length()) {
                    val session = sessions.optJSONObject(i) ?: continue
                    if (syncSession(client, session)) synced++ else skipped++
                }
                setStatus(
                    "Synced $synced sessions to Health Connect" +
                        (if (skipped > 0) " ($skipped skipped)" else "") +
                        ". Open Samsung Health home / pull to refresh to see them.",
                )
            } catch (e: Exception) {
                setStatus("Sync failed: ${e.message ?: e.javaClass.simpleName}")
            }
        }
    }

    private suspend fun syncSession(client: HealthConnectClient, session: JSONObject): Boolean {
        val id = session.optString("id").trim()
        if (id.isEmpty()) return false
        val started = runCatching { OffsetDateTime.parse(session.getString("started_at")) }.getOrNull()
            ?: return false
        val ended = runCatching { OffsetDateTime.parse(session.getString("ended_at")) }.getOrNull()
            ?: return false
        if (!ended.isAfter(started)) return false

        val distanceM = session.optDouble("distance_m", 0.0)
        val kcal = session.optDouble("energy_kcal", 0.0)
        val activity = session.optString("activity", "walking").ifBlank { "walking" }
        val profile = session.optString("profile_id", "default")
        val notes = buildString {
            append("Walking pad")
            if (activity.isNotBlank()) append(" · $activity")
            if (profile.isNotBlank() && profile != "default") append(" · profile $profile")
            val userNotes = session.optString("notes", "").trim()
            if (userNotes.isNotEmpty()) append("\n$userNotes")
        }
        val version = System.currentTimeMillis()
        fun metadata(suffix: String): Metadata = Metadata.activelyRecorded(
            device = Device(type = Device.TYPE_PHONE),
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
            exerciseType = ExerciseSessionRecord.EXERCISE_TYPE_WALKING,
            title = "Walking pad",
            notes = notes,
        )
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

    private fun fetchSessions(baseUrl: String, token: String): JSONArray {
        val connection = URL("$baseUrl/sessions").openConnection() as HttpURLConnection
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
