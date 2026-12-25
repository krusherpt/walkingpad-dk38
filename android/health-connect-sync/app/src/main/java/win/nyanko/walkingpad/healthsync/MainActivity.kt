package win.nyanko.walkingpad.healthsync

import android.os.Bundle
import android.text.InputType
import android.view.View
import android.view.ViewGroup
import android.widget.Button
import android.widget.CheckBox
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import androidx.activity.ComponentActivity
import androidx.health.connect.client.HealthConnectClient
import androidx.health.connect.client.PermissionController
import androidx.lifecycle.lifecycleScope
import kotlinx.coroutines.launch

/**
 * Foreground UI for the walkingpad-dk38 -> Health Connect -> Samsung Health sync.
 *
 * The actual record construction/upsert lives in SyncEngine so the periodic
 * WorkManager worker and the manual Sync button behave identically.
 */
class MainActivity : ComponentActivity() {
    private val prefs by lazy {
        getSharedPreferences(SyncEngine.PREFS_NAME, MODE_PRIVATE)
    }

    private val writePermissions get() = SyncEngine.writePermissions

    private var healthClient: HealthConnectClient? = null
    private lateinit var urlEdit: EditText
    private lateinit var tokenEdit: EditText
    private lateinit var statusView: TextView
    private lateinit var lastSyncView: TextView
    private lateinit var syncButton: Button
    private lateinit var grantButton: Button
    private lateinit var autoSyncCheck: CheckBox

    private val requestPermissions =
        registerForActivityResult(PermissionController.createRequestPermissionResultContract()) { granted ->
            if (granted.containsAll(writePermissions)) {
                setStatus("Health Connect permissions granted. Tap Sync now or wait for auto-sync.")
                if (autoSyncCheck.isChecked) SyncScheduler.schedule(this)
            } else {
                setStatus("Health Connect permissions were not all granted.")
            }
        }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        urlEdit = EditText(this).apply {
            hint = "http://192.168.1.29:8787"
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
            setText(prefs.getString(SyncEngine.KEY_URL, "http://192.168.1.29:8787"))
        }
        tokenEdit = EditText(this).apply {
            hint = "bearer token from ~/.config/walkingpad-dk38/bridge-token"
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD
            setText(prefs.getString(SyncEngine.KEY_TOKEN, ""))
        }
        statusView = TextView(this).apply {
            textSize = 15f
            setPadding(0, 24, 0, 24)
        }
        lastSyncView = TextView(this).apply {
            textSize = 13f
        }
        grantButton = Button(this).apply {
            text = "Grant Health Connect access"
            setOnClickListener { grantPermissions() }
        }
        syncButton = Button(this).apply {
            text = "Sync sessions to Health Connect"
            setOnClickListener { syncNow() }
        }
        autoSyncCheck = CheckBox(this).apply {
            text = "Auto-sync every 15 min"
            isChecked = prefs.getBoolean(SyncEngine.KEY_AUTO_SYNC, true)
            setOnCheckedChangeListener { _, checked ->
                prefs.edit().putBoolean(SyncEngine.KEY_AUTO_SYNC, checked).apply()
                if (checked) {
                    SyncScheduler.schedule(this@MainActivity)
                    setStatus("Auto-sync enabled (runs when network is available).")
                } else {
                    SyncScheduler.cancel(this@MainActivity)
                    setStatus("Auto-sync disabled.")
                }
            }
        }

        val layout = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(48, 64, 48, 64)
        }
        fun add(view: View) {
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
        add(autoSyncCheck)
        add(syncButton)
        add(statusView)
        add(lastSyncView)
        add(TextView(this).apply {
            text = "Setup: in Samsung Health enable Settings → Health Connect → App permissions → " +
                "Samsung Health and allow exercise, distance and calories, then turn on Sync with " +
                "Samsung Cloud. This app only writes completed walking sessions (exercise, distance, " +
                "calories) to Health Connect; Samsung Health retrieves them when opened or refreshed. " +
                "Stable client record ids + versions prevent duplicate records on re-sync."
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
            setStatus("Ready. Grant access, then tap Sync now or enable auto-sync.")
        }
        updateLastSyncView()
        if (autoSyncCheck.isChecked && !prefs.getString(SyncEngine.KEY_TOKEN, "").isNullOrBlank()) {
            SyncScheduler.schedule(this)
        }
    }

    override fun onResume() {
        super.onResume()
        updateLastSyncView()
    }

    private fun updateLastSyncView() {
        val last = prefs.getString(SyncEngine.KEY_LAST_SYNC, "").orEmpty()
        val ms = prefs.getLong(SyncEngine.KEY_LAST_SYNC_MS, 0L)
        lastSyncView.text = if (last.isBlank()) {
            "Last sync: never"
        } else {
            "Last sync: $last" + if (ms > 0L) " (${android.text.format.DateFormat.format("MMM d, HH:mm", ms)})" else ""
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
                if (autoSyncCheck.isChecked) SyncScheduler.schedule(this@MainActivity)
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
        prefs.edit()
            .putString(SyncEngine.KEY_URL, url)
            .putString(SyncEngine.KEY_TOKEN, token)
            .apply()

        lifecycleScope.launch {
            try {
                val granted = client.permissionController.getGrantedPermissions()
                if (!granted.containsAll(writePermissions)) {
                    setStatus("Grant Health Connect write permissions first.")
                    requestPermissions.launch(writePermissions)
                    return@launch
                }
                syncButton.isEnabled = false
                setStatus("Fetching sessions and writing to Health Connect…")
                val result = SyncEngine.sync(this@MainActivity, url, token)
                val summary = SyncEngine.summary(result)
                prefs.edit()
                    .putString(SyncEngine.KEY_LAST_SYNC, summary)
                    .putLong(SyncEngine.KEY_LAST_SYNC_MS, System.currentTimeMillis())
                    .apply()
                updateLastSyncView()
                setStatus(
                    "$summary. Open Samsung Health home / pull to refresh to see them.",
                )
                if (autoSyncCheck.isChecked) SyncScheduler.schedule(this@MainActivity)
            } catch (e: SecurityException) {
                setStatus("Health Connect permissions missing; grant access and try again.")
                requestPermissions.launch(writePermissions)
            } catch (e: Exception) {
                val message = "Sync failed: ${e.message ?: e.javaClass.simpleName}"
                prefs.edit()
                    .putString(SyncEngine.KEY_LAST_SYNC, message)
                    .putLong(SyncEngine.KEY_LAST_SYNC_MS, System.currentTimeMillis())
                    .apply()
                updateLastSyncView()
                setStatus(message)
            } finally {
                syncButton.isEnabled = true
            }
        }
    }
}
