package win.nyanko.walkingpad.healthsync

import android.content.Context
import androidx.health.connect.client.HealthConnectClient
import androidx.work.CoroutineWorker
import androidx.work.WorkerParameters
import java.io.IOException

/**
 * Periodic background sync: polls the desktop bridge and upserts completed
 * sessions into Health Connect. Only writes to Health Connect, so the
 * foreground-only read restriction and READ_HEALTH_DATA_IN_BACKGROUND are not
 * involved. WorkManager is the recommended mechanism for deferred workout
 * writes (Android Health Connect workouts guide).
 */
class SyncWorker(
    appContext: Context,
    params: WorkerParameters,
) : CoroutineWorker(appContext, params) {
    override suspend fun doWork(): Result {
        val prefs = applicationContext.getSharedPreferences(SyncEngine.PREFS_NAME, Context.MODE_PRIVATE)
        val url = prefs.getString(SyncEngine.KEY_URL, "").orEmpty().trim()
        val token = prefs.getString(SyncEngine.KEY_TOKEN, "").orEmpty().trim()
        if (url.isEmpty() || token.isEmpty()) return Result.success()

        val status = HealthConnectClient.getSdkStatus(applicationContext)
        if (status != HealthConnectClient.SDK_AVAILABLE) {
            saveStatus(prefs, "Health Connect is unavailable on this phone")
            return Result.success()
        }

        return try {
            val result = SyncEngine.sync(applicationContext, url, token)
            saveStatus(prefs, SyncEngine.summary(result))
            Result.success()
        } catch (e: SecurityException) {
            saveStatus(prefs, "Health Connect permissions missing — open the app to grant access")
            Result.success()
        } catch (e: IOException) {
            saveStatus(prefs, "Network error: ${e.message ?: "desktop bridge unreachable"}")
            Result.retry()
        } catch (e: Exception) {
            saveStatus(prefs, "Sync failed: ${e.message ?: e.javaClass.simpleName}")
            Result.success()
        }
    }

    private fun saveStatus(prefs: android.content.SharedPreferences, message: String) {
        prefs.edit()
            .putString(SyncEngine.KEY_LAST_SYNC, message)
            .putLong(SyncEngine.KEY_LAST_SYNC_MS, System.currentTimeMillis())
            .apply()
    }
}
