package dev.synk.platform_keys

import android.app.KeyguardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.content.pm.PackageManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import android.security.keystore.StrongBoxUnavailableException
import android.security.keystore.UserNotAuthenticatedException
import android.util.Log
import androidx.biometric.BiometricManager
import androidx.biometric.BiometricPrompt
import androidx.core.content.ContextCompat
import androidx.fragment.app.FragmentActivity
import io.flutter.embedding.engine.plugins.FlutterPlugin
import io.flutter.embedding.engine.plugins.activity.ActivityAware
import io.flutter.embedding.engine.plugins.activity.ActivityPluginBinding
import io.flutter.plugin.common.MethodCall
import io.flutter.plugin.common.MethodChannel
import java.math.BigInteger
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.PrivateKey
import java.security.Signature
import java.security.interfaces.ECPublicKey
import java.security.spec.ECGenParameterSpec
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Synk's hardware keys on Android (task 14; PROTOCOL §3, device-identity skill).
 *
 * - Device key: P-256 in AndroidKeyStore (StrongBox when the device has it, else TEE),
 *   usable for signing only within [AUTH_VALIDITY_SECONDS] after a BiometricPrompt
 *   (Class 3 biometric or the device PIN/pattern/password). One prompt therefore covers
 *   every signature of a `sign` call. `setInvalidatedByBiometricEnrollment(false)`: adding
 *   or removing a fingerprint or face must not reset the identity. Removing the screen
 *   lock invalidates the key (KeyPermanentlyInvalidatedException → "invalidated").
 * - Wrapping key: AES-256-GCM in AndroidKeyStore with NO user authentication, so the
 *   engine can unwrap its transport and hold keys in the background.
 * - Unlock: the same BiometricPrompt without a key, for the app lock.
 *
 * Every answer is a map `{status, …, detail}`; nothing is thrown to Dart. Keys,
 * signatures, and wrapped bytes are never logged.
 */
class SynkPlatformKeysPlugin : FlutterPlugin, MethodChannel.MethodCallHandler, ActivityAware {
    private lateinit var channel: MethodChannel
    private lateinit var context: Context
    private var activity: FragmentActivity? = null
    private var activityIsFragment = true

    /** Keystore work runs here, one call at a time (generation in StrongBox can take seconds). */
    private val worker: ExecutorService = Executors.newSingleThreadExecutor()
    private val main = Handler(Looper.getMainLooper())

    /** The open prompt's completion (at most one prompt at a time). Main thread only. */
    private var openPrompt: ((Map<String, Any?>) -> Unit)? = null

    override fun onAttachedToEngine(binding: FlutterPlugin.FlutterPluginBinding) {
        context = binding.applicationContext
        channel = MethodChannel(binding.binaryMessenger, CHANNEL)
        channel.setMethodCallHandler(this)
    }

    override fun onDetachedFromEngine(binding: FlutterPlugin.FlutterPluginBinding) {
        channel.setMethodCallHandler(null)
        worker.shutdown()
    }

    override fun onAttachedToActivity(binding: ActivityPluginBinding) {
        val a = binding.activity
        activity = a as? FragmentActivity
        activityIsFragment = activity != null
        if (!activityIsFragment) {
            Log.w(TAG, "the activity is not a FragmentActivity; unlock prompts are unavailable")
        }
    }

    override fun onDetachedFromActivityForConfigChanges() {
        detachActivity()
    }

    override fun onReattachedToActivityForConfigChanges(binding: ActivityPluginBinding) {
        onAttachedToActivity(binding)
    }

    override fun onDetachedFromActivity() {
        detachActivity()
    }

    /** A prompt cannot outlive its activity: answer it as cancelled. */
    private fun detachActivity() {
        activity = null
        main.post { openPrompt?.invoke(mapOf("status" to "cancelled")) }
    }

    override fun onMethodCall(call: MethodCall, result: MethodChannel.Result) {
        val reply = Reply(result)
        try {
            when (call.method) {
                "deviceKey" -> {
                    val create = call.argument<Boolean>("create") ?: false
                    work(reply) { deviceKey(create) }
                }
                "deleteDeviceKey" -> work(reply) { deleteDeviceKey() }
                "sign" -> sign(call, reply)
                "wrap" -> {
                    val data = call.argument<ByteArray>("data")
                    if (data == null) reply.send(status("failed", "no data")) else work(reply) { wrap(data) }
                }
                "unwrap" -> {
                    val data = call.argument<ByteArray>("data")
                    if (data == null) reply.send(status("failed", "no data")) else work(reply) { unwrap(data) }
                }
                "unlock" -> unlock(call, reply)
                "deviceInfo" -> reply.send(deviceInfo())
                "openAppSettings" -> reply.send(openAppSettings())
                else -> result.notImplemented()
            }
        } catch (e: Exception) {
            reply.send(status("failed", describe(e)))
        }
    }

    // ------------------------------------------------------------------ device info

    /** The device's name (Settings name, else the model) and whether a strong biometric is enrolled. */
    private fun deviceInfo(): Map<String, Any?> {
        val name = (if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N_MR1) {
            Settings.Global.getString(context.contentResolver, Settings.Global.DEVICE_NAME)
        } else {
            null
        })?.takeIf { it.isNotBlank() } ?: Build.MODEL
        val biometrics = BiometricManager.from(context)
            .canAuthenticate(BiometricManager.Authenticators.BIOMETRIC_STRONG) ==
            BiometricManager.BIOMETRIC_SUCCESS
        return mapOf(
            "status" to "ok", "name" to name, "biometrics" to biometrics,
            "platform" to "android",
            "stableId" to androidId(),
            "model" to "${Build.MANUFACTURER} ${Build.MODEL}".trim(),
            "osVersion" to "Android ${Build.VERSION.RELEASE}",
        )
    }

    /**
     * `Settings.Secure.ANDROID_ID`: survives clearing app data and reinstalling; changes on
     * factory reset or a change of the app's signing key. Empty (unknown) when missing or the
     * well-known broken emulator value. Never logged.
     */
    @android.annotation.SuppressLint("HardwareIds")
    private fun androidId(): String {
        val id = try {
            Settings.Secure.getString(context.contentResolver, Settings.Secure.ANDROID_ID)
        } catch (e: Exception) {
            null
        }
        return if (id.isNullOrBlank() || id == "9774d56d682e549c") "" else id
    }

    /** Opens this app's page in system Settings (the camera permission, after a denial). */
    private fun openAppSettings(): Map<String, Any?> = try {
        val intent = Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", context.packageName, null))
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        context.startActivity(intent)
        mapOf("status" to "ok")
    } catch (e: Exception) {
        status("failed", describe(e))
    }

    // ------------------------------------------------------------------ device key

    private enum class KeyState { READY, MISSING, INVALIDATED }

    private fun keyStore(): KeyStore = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }

    private fun devicePrivateKey(ks: KeyStore): PrivateKey? = ks.getKey(DEVICE_ALIAS, null) as? PrivateKey

    /** Ready, missing, or permanently invalidated (checked by starting a signature). */
    private fun deviceKeyState(ks: KeyStore): KeyState {
        val key = devicePrivateKey(ks) ?: return KeyState.MISSING
        return try {
            Signature.getInstance(SIGNATURE_ALGORITHM).initSign(key)
            KeyState.READY
        } catch (e: KeyPermanentlyInvalidatedException) {
            KeyState.INVALIDATED
        } catch (e: UserNotAuthenticatedException) {
            // Normal for a time-bound key outside its window: the key itself is fine.
            KeyState.READY
        }
    }

    private fun deviceKey(create: Boolean): Map<String, Any?> {
        val ks = keyStore()
        when (deviceKeyState(ks)) {
            KeyState.READY -> return ready(ks)
            KeyState.INVALIDATED -> {
                if (!create) return status("invalidated", "the device key was invalidated")
                // A new identity: the old key can never sign again.
                ks.deleteEntry(DEVICE_ALIAS)
            }
            KeyState.MISSING -> if (!create) return mapOf("status" to "missing")
        }
        if (!deviceSecure()) {
            return status("unavailable", "set a screen lock (PIN, pattern, or password) first")
        }
        generateDeviceKey()
        val fresh = keyStore()
        return when (deviceKeyState(fresh)) {
            KeyState.READY -> ready(fresh)
            KeyState.MISSING -> status("missing", "the device key was not stored")
            KeyState.INVALIDATED -> status("invalidated", "the new device key is not usable")
        }
    }

    private fun ready(ks: KeyStore): Map<String, Any?> {
        val pub = ks.getCertificate(DEVICE_ALIAS)?.publicKey as? ECPublicKey
            ?: return status("unavailable", "the device key has no public key")
        return mapOf("status" to "ready", "publicKey" to uncompressedPoint(pub))
    }

    private fun generateDeviceKey() {
        fun spec(strongBox: Boolean): KeyGenParameterSpec {
            val b = KeyGenParameterSpec.Builder(DEVICE_ALIAS, KeyProperties.PURPOSE_SIGN)
                .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
                .setDigests(KeyProperties.DIGEST_SHA256)
                .setUserAuthenticationRequired(true)
                // Owner decision 2026-11-13: biometric enrolment changes keep the identity.
                // (For a time-bound key this is already the platform default; set anyway.)
                .setInvalidatedByBiometricEnrollment(false)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                b.setUserAuthenticationParameters(
                    AUTH_VALIDITY_SECONDS,
                    KeyProperties.AUTH_BIOMETRIC_STRONG or KeyProperties.AUTH_DEVICE_CREDENTIAL,
                )
            } else {
                @Suppress("DEPRECATION")
                b.setUserAuthenticationValidityDurationSeconds(AUTH_VALIDITY_SECONDS)
            }
            if (strongBox && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) b.setIsStrongBoxBacked(true)
            return b.build()
        }
        withStrongBoxFallback("device key") { strongBox ->
            KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, ANDROID_KEYSTORE).apply {
                initialize(spec(strongBox))
                generateKeyPair()
            }
        }
    }

    private fun deleteDeviceKey(): Map<String, Any?> {
        keyStore().deleteEntry(DEVICE_ALIAS)
        return mapOf("status" to "ok")
    }

    /** Runs [make] in StrongBox when the device has one, else (or if it refuses) in the TEE. */
    private fun withStrongBoxFallback(what: String, make: (strongBox: Boolean) -> Unit) {
        val hasStrongBox = Build.VERSION.SDK_INT >= Build.VERSION_CODES.P &&
            context.packageManager.hasSystemFeature(PackageManager.FEATURE_STRONGBOX_KEYSTORE)
        if (hasStrongBox) {
            try {
                make(true)
                Log.i(TAG, "$what created in StrongBox")
                return
            } catch (e: StrongBoxUnavailableException) {
                Log.i(TAG, "StrongBox refused the $what; using the TEE")
            }
        }
        make(false)
        Log.i(TAG, "$what created in the TEE")
    }

    // ------------------------------------------------------------------ signing

    private fun sign(call: MethodCall, reply: Reply) {
        val messages = call.argument<List<ByteArray>>("messages") ?: emptyList()
        val prompt = PromptText.from(call)
        if (messages.isEmpty()) {
            reply.send(mapOf("status" to "signed", "signatures" to emptyList<ByteArray>()))
            return
        }
        // Check the key before asking the user for anything.
        work(reply, onDone = { pre ->
            if (pre["status"] != "ok") {
                reply.send(pre)
            } else {
                authenticate(prompt) { outcome ->
                    if (outcome["status"] == "unlocked") {
                        work(reply) { signAll(messages) }
                    } else {
                        reply.send(outcome)
                    }
                }
            }
        }) {
            val ks = keyStore()
            when (deviceKeyState(ks)) {
                KeyState.READY -> mapOf("status" to "ok")
                // A key that is gone after registration can never sign again.
                KeyState.MISSING -> status("invalidated", "the device key is missing")
                KeyState.INVALIDATED -> status("invalidated", "the device key was invalidated")
            }
        }
    }

    /** Signs every message inside the authentication window; all or nothing. */
    private fun signAll(messages: List<ByteArray>): Map<String, Any?> {
        val key = devicePrivateKey(keyStore())
            ?: return status("invalidated", "the device key is missing")
        return try {
            val signatures = messages.map { m ->
                Signature.getInstance(SIGNATURE_ALGORITHM).run {
                    initSign(key)
                    update(m)
                    sign()
                }
            }
            mapOf("status" to "signed", "signatures" to signatures)
        } catch (e: KeyPermanentlyInvalidatedException) {
            status("invalidated", "the device key was invalidated")
        } catch (e: UserNotAuthenticatedException) {
            // E.g. a Class 2 face unlock on Android 9-10, which does not unlock Keystore keys.
            status("failed", "the unlock did not authorise the device key; use fingerprint or screen lock")
        }
    }

    // ------------------------------------------------------------------ wrapping

    private fun wrapKey(ks: KeyStore, create: Boolean): SecretKey? {
        (ks.getKey(WRAP_ALIAS, null) as? SecretKey)?.let { return it }
        if (!create) return null
        withStrongBoxFallback("wrapping key") { strongBox ->
            val b = KeyGenParameterSpec.Builder(
                WRAP_ALIAS,
                KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
            )
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                // No user authentication: background unwrapping must never prompt.
                .setUserAuthenticationRequired(false)
            if (strongBox && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) b.setIsStrongBoxBacked(true)
            KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, ANDROID_KEYSTORE).apply {
                init(b.build())
                generateKey()
            }
        }
        return ks.getKey(WRAP_ALIAS, null) as? SecretKey
    }

    /** `0x01 || iv(12) || ciphertext || tag(16)`, random IV chosen by Keystore. */
    private fun wrap(plaintext: ByteArray): Map<String, Any?> {
        val key = wrapKey(keyStore(), create = true)
            ?: return status("unavailable", "the wrapping key could not be created")
        val cipher = Cipher.getInstance(WRAP_TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, key)
        val iv = cipher.iv
        if (iv.size != GCM_IV_BYTES) return status("failed", "unexpected IV length")
        val sealed = cipher.doFinal(plaintext)
        return mapOf("status" to "ok", "bytes" to byteArrayOf(WRAP_VERSION) + iv + sealed)
    }

    private fun unwrap(wrapped: ByteArray): Map<String, Any?> {
        if (wrapped.size < 1 + GCM_IV_BYTES + GCM_TAG_BITS / 8 || wrapped[0] != WRAP_VERSION) {
            return status("failed", "not a wrapped item")
        }
        // No wrapping key: whatever was wrapped with the old one can never be read again.
        val key = wrapKey(keyStore(), create = false)
            ?: return status("invalidated", "the wrapping key is gone")
        return try {
            val cipher = Cipher.getInstance(WRAP_TRANSFORMATION)
            cipher.init(
                Cipher.DECRYPT_MODE,
                key,
                GCMParameterSpec(GCM_TAG_BITS, wrapped, 1, GCM_IV_BYTES),
            )
            val plain = cipher.doFinal(wrapped, 1 + GCM_IV_BYTES, wrapped.size - 1 - GCM_IV_BYTES)
            mapOf("status" to "ok", "bytes" to plain)
        } catch (e: KeyPermanentlyInvalidatedException) {
            status("invalidated", "the wrapping key was invalidated")
        } catch (e: AEADBadTagException) {
            // Wrapped under another key (or damaged): it can never be read.
            status("invalidated", "the item does not open with this device's wrapping key")
        }
    }

    // ------------------------------------------------------------------ unlock

    private fun unlock(call: MethodCall, reply: Reply) {
        authenticate(PromptText.from(call)) { reply.send(it) }
    }

    /**
     * One BiometricPrompt: Class 3 biometric or the device credential. Answers
     * `{status: unlocked | cancelled | unavailable | failed}` on the main thread.
     */
    private fun authenticate(text: PromptText, done: (Map<String, Any?>) -> Unit) {
        main.post {
            val act = activity
            if (act == null) {
                done(
                    status(
                        "unavailable",
                        if (activityIsFragment) "the app is not in the foreground" else "the activity is not a FragmentActivity",
                    ),
                )
                return@post
            }
            if (openPrompt != null) {
                done(status("failed", "another unlock prompt is open"))
                return@post
            }
            if (!deviceSecure()) {
                done(status("unavailable", "no screen lock is set"))
                return@post
            }
            val authenticators = allowedAuthenticators()
            val can = BiometricManager.from(act).canAuthenticate(authenticators)
            if (can != BiometricManager.BIOMETRIC_SUCCESS &&
                can != BiometricManager.BIOMETRIC_STATUS_UNKNOWN
            ) {
                done(status("unavailable", "unlock is not available (code $can)"))
                return@post
            }
            val info = BiometricPrompt.PromptInfo.Builder()
                .setTitle(text.title)
                .apply { text.subtitle?.let { setSubtitle(it) } }
                .setAllowedAuthenticators(authenticators)
                .setConfirmationRequired(false)
                .build()
            var answered = false
            val finish: (Map<String, Any?>) -> Unit = { answer ->
                if (!answered) {
                    answered = true
                    openPrompt = null
                    done(answer)
                }
            }
            openPrompt = finish
            val prompt = BiometricPrompt(
                act,
                ContextCompat.getMainExecutor(act),
                object : BiometricPrompt.AuthenticationCallback() {
                    override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                        finish(mapOf("status" to "unlocked"))
                    }

                    override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                        finish(promptError(errorCode, errString))
                    }

                    // onAuthenticationFailed: a rejected attempt; the prompt stays open.
                },
            )
            try {
                prompt.authenticate(info)
            } catch (e: Exception) {
                finish(status("failed", describe(e)))
            }
        }
    }

    /**
     * Android 11+: Class 3 biometric or device credential. Android 9-10 do not support
     * that combination in androidx.biometric, so Class 2 | credential is used there (a
     * Class 2 unlock then does not authorise the key: `sign` answers "failed").
     */
    private fun allowedAuthenticators(): Int {
        val credential = BiometricManager.Authenticators.DEVICE_CREDENTIAL
        return when (Build.VERSION.SDK_INT) {
            Build.VERSION_CODES.P, Build.VERSION_CODES.Q ->
                BiometricManager.Authenticators.BIOMETRIC_WEAK or credential
            else -> BiometricManager.Authenticators.BIOMETRIC_STRONG or credential
        }
    }

    private fun promptError(code: Int, message: CharSequence): Map<String, Any?> = when (code) {
        BiometricPrompt.ERROR_USER_CANCELED,
        BiometricPrompt.ERROR_NEGATIVE_BUTTON,
        BiometricPrompt.ERROR_CANCELED,
        BiometricPrompt.ERROR_TIMEOUT,
        -> mapOf("status" to "cancelled")
        BiometricPrompt.ERROR_HW_UNAVAILABLE,
        BiometricPrompt.ERROR_HW_NOT_PRESENT,
        BiometricPrompt.ERROR_NO_BIOMETRICS,
        BiometricPrompt.ERROR_NO_DEVICE_CREDENTIAL,
        BiometricPrompt.ERROR_LOCKOUT,
        BiometricPrompt.ERROR_LOCKOUT_PERMANENT,
        BiometricPrompt.ERROR_SECURITY_UPDATE_REQUIRED,
        -> status("unavailable", "$message (code $code)")
        else -> status("failed", "$message (code $code)")
    }

    private fun deviceSecure(): Boolean =
        (context.getSystemService(Context.KEYGUARD_SERVICE) as KeyguardManager).isDeviceSecure

    // ------------------------------------------------------------------ plumbing

    private class PromptText(val title: String, val subtitle: String?) {
        companion object {
            fun from(call: MethodCall) = PromptText(
                call.argument<String>("title") ?: "Synk",
                call.argument<String>("reason"),
            )
        }
    }

    /** Replies exactly once, on the main thread. */
    private inner class Reply(private val result: MethodChannel.Result) {
        private var sent = false

        fun send(answer: Map<String, Any?>) {
            main.post {
                if (sent) return@post
                sent = true
                result.success(answer)
            }
        }
    }

    /** Runs [body] on the worker; any exception becomes a "failed" answer. */
    private fun work(
        reply: Reply,
        onDone: (Map<String, Any?>) -> Unit = { reply.send(it) },
        body: () -> Map<String, Any?>,
    ) {
        worker.execute {
            val answer = try {
                body()
            } catch (e: Exception) {
                status("failed", describe(e))
            }
            main.post { onDone(answer) }
        }
    }

    companion object {
        private const val TAG = "SynkPlatformKeys"
        private const val CHANNEL = "dev.synk/platform_keys"
        private const val ANDROID_KEYSTORE = "AndroidKeyStore"
        private const val DEVICE_ALIAS = "synk.device.v1"
        private const val WRAP_ALIAS = "synk.wrap.v1"
        private const val SIGNATURE_ALGORITHM = "SHA256withECDSA"
        private const val WRAP_TRANSFORMATION = "AES/GCM/NoPadding"
        private const val WRAP_VERSION: Byte = 1
        private const val GCM_IV_BYTES = 12
        private const val GCM_TAG_BITS = 128

        /** Seconds the device key stays usable after one unlock (covers both registration signatures). */
        private const val AUTH_VALIDITY_SECONDS = 10

        private fun status(status: String, detail: String? = null): Map<String, Any?> =
            mapOf("status" to status, "detail" to detail)

        /** Exception class and message only: Keystore messages carry no key material. */
        private fun describe(e: Throwable): String = "${e.javaClass.simpleName}: ${e.message ?: ""}".take(200)

        /** 65-byte uncompressed SEC1 point `0x04 || X || Y` (PROTOCOL §3.2). */
        private fun uncompressedPoint(pub: ECPublicKey): ByteArray =
            byteArrayOf(4) + fixed32(pub.w.affineX) + fixed32(pub.w.affineY)

        private fun fixed32(v: BigInteger): ByteArray {
            val raw = v.toByteArray()
            return when {
                raw.size == 32 -> raw
                raw.size > 32 -> raw.copyOfRange(raw.size - 32, raw.size)
                else -> ByteArray(32 - raw.size) + raw
            }
        }
    }
}
