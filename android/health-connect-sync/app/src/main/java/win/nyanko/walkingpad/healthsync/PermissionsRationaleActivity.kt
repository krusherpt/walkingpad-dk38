package win.nyanko.walkingpad.healthsync

import android.app.Activity
import android.os.Bundle
import android.view.Gravity
import android.widget.TextView

/** Health Connect privacy-policy / permissions rationale screen. */
class PermissionsRationaleActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val view = TextView(this).apply {
            text = """
                WalkingPad Health Sync reads completed walking sessions from your
                own walkingpad-dk38 desktop tracker over your local Wi-Fi network
                and writes them to Android Health Connect.

                Data written:
                • Exercise sessions (walking)
                • Distance
                • Total calories burned

                The bearer token and desktop URL are stored only in this app's
                local preferences. No data leaves your phone or local network,
                and nothing is uploaded to a server.

                Samsung Health synchronises with Health Connect in both
                directions, so sessions written here can appear in Samsung
                Health's exercise history once Health Connect sync is enabled
                there.
            """.trimIndent()
            textSize = 16f
            gravity = Gravity.CENTER_VERTICAL
            setPadding(64, 96, 64, 96)
        }
        setContentView(view)
    }
}
