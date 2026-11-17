package dev.synk.synk

import android.content.Intent
import android.net.Uri
import android.os.Bundle
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import io.flutter.embedding.android.FlutterFragmentActivity

/**
 * The one activity. A FragmentActivity: BiometricPrompt (synk_platform_keys) needs one.
 *
 * It shows a cached FlutterEngine owned by [SynkPlatform] instead of creating its own, so
 * the Dart isolate (transfer notification, publishing received files, Pause all) keeps
 * running while the transfer service holds the process after the activity is gone. The
 * Rust engine runs independently of either and re-attaches as before.
 */
class MainActivity : FlutterFragmentActivity() {
    private var pickCallback: ((List<Uri>) -> Unit)? = null
    private val picker =
        registerForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
            val cb = pickCallback
            pickCallback = null
            cb?.invoke(uris)
        }

    private var mediaCallback: ((List<Uri>) -> Unit)? = null

    // The system Photo Picker: no permission. Where it is unavailable the contract itself
    // falls back to ACTION_OPEN_DOCUMENT (image and video types).
    private val mediaPicker =
        registerForActivityResult(ActivityResultContracts.PickMultipleVisualMedia()) { uris ->
            val cb = mediaCallback
            mediaCallback = null
            cb?.invoke(uris)
        }

    private var permissionCallback: ((Boolean) -> Unit)? = null
    private val permission =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
            val cb = permissionCallback
            permissionCallback = null
            cb?.invoke(granted)
        }

    override fun onCreate(savedInstanceState: Bundle?) {
        // The engine must be cached before the fragment looks it up.
        SynkPlatform.engine(this)
        super.onCreate(savedInstanceState)
        SynkPlatform.attach(this)
        val fromHistory = intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0
        if (savedInstanceState == null && !fromHistory) SynkPlatform.handleIntent(intent)
    }

    override fun getCachedEngineId(): String = SynkPlatform.ENGINE_ID

    override fun shouldDestroyEngineWithHost(): Boolean = false

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        SynkPlatform.handleIntent(intent)
    }

    override fun onResume() {
        super.onResume()
        SynkPlatform.onForeground()
    }

    override fun onDestroy() {
        SynkPlatform.detach(this)
        super.onDestroy()
    }

    /** The system document picker (any type, several files). Empty when cancelled. */
    fun pickDocuments(callback: (List<Uri>) -> Unit) {
        if (pickCallback != null) {
            callback(emptyList())
            return
        }
        pickCallback = callback
        try {
            picker.launch(arrayOf("*/*"))
        } catch (e: Exception) {
            pickCallback = null
            callback(emptyList())
        }
    }

    /** The system Photo Picker for photos and videos, several at once. Empty when cancelled. */
    fun pickMedia(callback: (List<Uri>) -> Unit) {
        if (mediaCallback != null) {
            callback(emptyList())
            return
        }
        mediaCallback = callback
        try {
            mediaPicker.launch(
                PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageAndVideo),
            )
        } catch (e: Exception) {
            mediaCallback = null
            callback(emptyList())
        }
    }

    /** Asks for one runtime permission now. */
    fun requestPermission(name: String, callback: (Boolean) -> Unit) {
        if (permissionCallback != null) {
            callback(false)
            return
        }
        permissionCallback = callback
        try {
            permission.launch(name)
        } catch (e: Exception) {
            permissionCallback = null
            callback(false)
        }
    }
}
