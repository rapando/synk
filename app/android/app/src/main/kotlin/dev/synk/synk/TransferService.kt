package dev.synk.synk

import android.app.Notification
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.util.Log
import androidx.core.app.NotificationChannelCompat
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat

/**
 * Foreground service of type dataSync (Android 14+ requires the type and
 * FOREGROUND_SERVICE_DATA_SYNC) that keeps the process alive while a send moves or a held
 * download waits. It does no work itself: the Rust engine runs in the same process. It
 * shows "Sending 2 files · 41%" with Pause all, and stops when the app reports idle.
 *
 * When the OS stops it anyway (Doze, a vendor battery saver, the Android 15+ six-hour
 * dataSync budget via [onTimeout]), the engine's durable resume state makes the sends
 * Paused, never Failed (SPEC §4 invariant 8); they continue when the app runs again.
 */
class TransferService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_PAUSE_ALL) {
            SynkPlatform.command("pauseAll")
            if (!running) stopSelf()
            return START_NOT_STICKY
        }
        val status = SynkPlatform.backgroundStatus
        if (status == null || status["active"] != true) {
            stopSelf()
            return START_NOT_STICKY
        }
        try {
            ServiceCompat.startForeground(
                this,
                NOTIFICATION_ID,
                build(this, status),
                ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC,
            )
            running = true
        } catch (e: Exception) {
            // Not allowed from the background, or the dataSync budget is used up.
            Log.w(TAG, "transfer service could not start: ${e.javaClass.simpleName}")
            running = false
            stopSelf()
        }
        // Not restarted by the OS: the app starts it again when sends move.
        return START_NOT_STICKY
    }

    /** Android 15+: the dataSync budget (6 h in 24 h) is used up. Stop within seconds. */
    override fun onTimeout(startId: Int, fgsType: Int) {
        Log.w(TAG, "transfer service timed out")
        SynkPlatform.serviceTimedOut = true
        running = false
        ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    override fun onDestroy() {
        running = false
        super.onDestroy()
    }

    companion object {
        private const val TAG = "Synk"
        const val ACTION_PAUSE_ALL = "dev.synk.synk.PAUSE_ALL"
        private const val CHANNEL_ID = "transfers"
        private const val NOTIFICATION_ID = 17

        @Volatile
        var running = false
            private set

        /** Redraws the notification of the running service. */
        fun update(context: Context, status: Map<String, Any?>) {
            if (!running) return
            if (Build.VERSION.SDK_INT >= 33 &&
                ContextCompat.checkSelfPermission(
                    context,
                    android.Manifest.permission.POST_NOTIFICATIONS,
                ) != PackageManager.PERMISSION_GRANTED
            ) {
                return
            }
            try {
                NotificationManagerCompat.from(context).notify(NOTIFICATION_ID, build(context, status))
            } catch (e: SecurityException) {
                // Notification permission withdrawn meanwhile.
            }
        }

        private fun build(context: Context, status: Map<String, Any?>): Notification {
            val channelName = (status["channelName"] as? String)?.ifEmpty { null } ?: "Transfers"
            NotificationManagerCompat.from(context).createNotificationChannel(
                NotificationChannelCompat.Builder(CHANNEL_ID, NotificationManagerCompat.IMPORTANCE_LOW)
                    .setName(channelName)
                    .setShowBadge(false)
                    .build(),
            )
            val open = PendingIntent.getActivity(
                context,
                0,
                Intent(context, MainActivity::class.java)
                    .setAction(Intent.ACTION_MAIN)
                    .addCategory(Intent.CATEGORY_LAUNCHER)
                    .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            val pause = PendingIntent.getService(
                context,
                1,
                Intent(context, TransferService::class.java).setAction(ACTION_PAUSE_ALL),
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            val progress = (status["progress"] as? Number)?.toInt()
            val builder = NotificationCompat.Builder(context, CHANNEL_ID)
                .setSmallIcon(android.R.drawable.stat_notify_sync)
                .setContentTitle(status["title"] as? String ?: "")
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .setSilent(true)
                .setShowWhen(false)
                .setCategory(NotificationCompat.CATEGORY_PROGRESS)
                .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
                .setContentIntent(open)
                .setProgress(100, progress ?: 0, progress == null)
            val text = status["text"] as? String
            if (!text.isNullOrEmpty()) builder.setContentText(text)
            val pauseLabel = (status["pauseAllLabel"] as? String)?.ifEmpty { null }
            if (pauseLabel != null) builder.addAction(0, pauseLabel, pause)
            return builder.build()
        }
    }
}
