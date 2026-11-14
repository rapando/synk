package dev.synk.synk

import android.util.Log
import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage

/**
 * Held-file wake-up (task 18; PROTOCOL §8.2 "Push"). The server sends a high-priority FCM
 * data message `{"t":"hold"}` (nothing else: no ids, names, or sizes) when a held file is
 * ready and this device has no open event connection. This service then starts the app's
 * cached FlutterEngine headless (or tells a running one to reconnect); the engine's link
 * lists the held files itself and the download starts, and with it the transfer service
 * and its notification. The push shows nothing by itself.
 *
 * Never runs without google-services.json (Firebase is not initialised then).
 */
class SynkMessagingService : FirebaseMessagingService() {
    override fun onNewToken(token: String) {
        // A secret: never logged.
        SynkPlatform.onPushToken(token)
    }

    override fun onMessageReceived(message: RemoteMessage) {
        if (message.data["t"] != "hold") return
        Log.i(TAG, "held-file wake-up")
        // Runs on FCM's worker thread, inside the high-priority message's window in
        // which a foreground service may still be started from the background.
        SynkPlatform.onHoldPush(applicationContext)
    }

    private companion object {
        const val TAG = "Synk"
    }
}
