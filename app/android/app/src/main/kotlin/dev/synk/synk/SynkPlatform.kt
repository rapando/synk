package dev.synk.synk

import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ContentResolver
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import android.content.pm.PackageManager
import android.media.MediaScannerConnection
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.os.StatFs
import android.os.SystemClock
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.util.Log
import android.webkit.MimeTypeMap
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import androidx.core.content.IntentCompat
import com.google.firebase.FirebaseApp
import com.google.firebase.messaging.FirebaseMessaging
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.embedding.engine.FlutterEngineCache
import io.flutter.embedding.engine.dart.DartExecutor
import io.flutter.plugin.common.MethodCall
import io.flutter.plugin.common.MethodChannel
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.lang.ref.WeakReference
import java.security.MessageDigest
import java.util.UUID
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

/**
 * The Android side of the `synk/platform` channel (lib/platform/synk_platform.dart).
 *
 * - Entry points: `synk://i/<token>` links and "Send with Synk" shares, queued until Dart
 *   takes them (`takeEntries`), then pushed as `entry` calls.
 * - The transfer service ([TransferService]) and its Pause all (`command`).
 * - Files to send: the document picker, and shared files. The engine reads paths and re-opens
 *   them after a restart, and a content URI cannot be re-opened by path, so each file is
 *   copied into `noBackupFilesDir/outgoing/<uuid>/` (never cleared by the OS, never backed
 *   up). Only `content://` URIs from other apps are read: a `file://` URI or one of our own
 *   provider could make a share leak the app's private files.
 * - Photos and videos (`pickMedia`): the system Photo Picker (no permission); the originals
 *   are copied unchanged into the same `outgoing/<uuid>/` folders under their own names, after
 *   a free-space check that refuses with `problem: lowSpace` before anything is copied.
 *   `preparing` (true/false) goes to Dart while the copy runs; `cancelPick` stops it and
 *   removes what was copied. `freeSpace` answers `StatFs` for a path.
 * - Received files: `publishDownload` copies a verified file to MediaStore `Download/Synk`,
 *   checks the copy (SHA-256 of what was read against SHA-256 of what is stored), and only
 *   then deletes the original (PROTOCOL §11 R3).
 * - Open and Share through the published URI or the FileProvider.
 * - Held-file wake-up (task 18): the FCM token (`pushToken`, and `pushToken` calls to Dart
 *   when it rotates) and the push itself ([onHoldPush]). All inert without
 *   google-services.json.
 */
object SynkPlatform : MethodChannel.MethodCallHandler {
    const val ENGINE_ID = "synk_main"
    private const val TAG = "Synk"
    private const val COPY_BUFFER = 1 shl 20
    /** Room left over after staging picked media. */
    private const val SPACE_MARGIN = 64L * 1024 * 1024
    private const val ORPHAN_AGE_MS = 24L * 60 * 60 * 1000
    private const val PREFS = "synk_platform"
    private const val ASKED_NOTIFICATIONS = "asked_notifications"
    /** How long a push keeps its FCM worker thread (and so its background-start window). */
    private const val WAKE_WAIT_MS = 8_000L

    private lateinit var app: Context
    private var channel: MethodChannel? = null
    private var activity = WeakReference<MainActivity>(null)
    private val main = Handler(Looper.getMainLooper())
    private val io = Executors.newSingleThreadExecutor()

    @Volatile
    private var preparingMedia = false

    @Volatile
    private var mediaCancelled = false

    private val pending = mutableListOf<Map<String, Any?>>()
    private var dartReady = false

    /** The last status Dart sent; the service draws it. */
    @Volatile
    var backgroundStatus: Map<String, Any?>? = null
        private set

    /** Android 15+: the dataSync budget ran out; start again only once the app is in front. */
    @Volatile
    var serviceTimedOut = false

    // ------------------------------------------------------------------ lifecycle

    /** The app's FlutterEngine, created once per process and cached. */
    fun engine(context: Context): FlutterEngine {
        FlutterEngineCache.getInstance().get(ENGINE_ID)?.let { return it }
        app = context.applicationContext
        val engine = FlutterEngine(app)
        channel = MethodChannel(engine.dartExecutor.binaryMessenger, "synk/platform").also {
            it.setMethodCallHandler(this)
        }
        engine.dartExecutor.executeDartEntrypoint(DartExecutor.DartEntrypoint.createDefault())
        FlutterEngineCache.getInstance().put(ENGINE_ID, engine)
        return engine
    }

    fun attach(a: MainActivity) {
        activity = WeakReference(a)
    }

    fun detach(a: MainActivity) {
        if (activity.get() === a) activity = WeakReference(null)
    }

    /** The app is in front: the dataSync budget is fresh again; restart the service if due. */
    fun onForeground() {
        serviceTimedOut = false
        backgroundStatus?.let { applyBackground(it) }
    }

    // ------------------------------------------------------------------ channel

    override fun onMethodCall(call: MethodCall, result: MethodChannel.Result) {
        when (call.method) {
            "takeEntries" -> {
                dartReady = true
                val list = pending.toList()
                pending.clear()
                result.success(list)
            }
            "setBackground" -> {
                @Suppress("UNCHECKED_CAST")
                val status = call.arguments as? Map<String, Any?> ?: emptyMap()
                applyBackground(status)
                result.success(null)
            }
            "pickFiles" -> pickFiles(result)
            "pickMedia" -> pickMedia(result)
            "cancelPick" -> {
                if (preparingMedia) mediaCancelled = true
                result.success(null)
            }
            "freeSpace" -> result.success(freeBytes(call.argument<String>("path")?.let { File(it) }))
            "pushToken" -> pushToken(result)
            "publishDownload" -> {
                val path = call.argument<String>("path")
                val name = call.argument<String>("name")
                if (path.isNullOrEmpty() || name.isNullOrEmpty()) {
                    result.error("failed", "path or name missing", null)
                } else {
                    publish(path, name, result)
                }
            }
            "openFile" -> result.success(
                openOrShare(call.argument("path"), call.argument("uri"), share = false),
            )
            "shareFile" -> {
                openOrShare(call.argument("path"), call.argument("uri"), share = true)
                result.success(null)
            }
            "pruneCopies" -> {
                val keep = call.argument<List<String>>("keep") ?: emptyList()
                val release = call.argument<List<String>>("release") ?: emptyList()
                io.execute { pruneCopies(keep.toSet(), release.toSet()) }
                result.success(null)
            }
            else -> result.notImplemented()
        }
    }

    private fun deliver(entry: Map<String, Any?>) {
        main.post {
            val ch = channel
            if (dartReady && ch != null) ch.invokeMethod("entry", entry) else pending.add(entry)
        }
    }

    fun command(name: String) {
        main.post { channel?.invokeMethod("command", name) }
    }

    // ------------------------------------------------------------------ intents

    fun handleIntent(intent: Intent?) {
        if (intent == null) return
        when (intent.action) {
            Intent.ACTION_VIEW -> {
                val data = intent.data ?: return
                if (data.scheme == "synk" || data.scheme == "https") {
                    deliver(mapOf("type" to "invite", "link" to data.toString()))
                }
            }
            Intent.ACTION_SEND -> {
                val uri = IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)
                    ?: intent.clipData?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.uri
                if (uri != null) copyShared(listOf(uri))
            }
            Intent.ACTION_SEND_MULTIPLE -> {
                val uris = IntentCompat.getParcelableArrayListExtra(
                    intent,
                    Intent.EXTRA_STREAM,
                    Uri::class.java,
                )?.toList() ?: intent.clipData?.let { clip ->
                    (0 until clip.itemCount).mapNotNull { clip.getItemAt(it).uri }
                } ?: emptyList()
                if (uris.isNotEmpty()) copyShared(uris)
            }
        }
    }

    private fun copyShared(uris: List<Uri>) {
        io.execute {
            val files = uris.mapNotNull { copyIn(it) }
            if (files.isNotEmpty()) deliver(mapOf("type" to "files", "files" to files))
        }
    }

    private fun pickFiles(result: MethodChannel.Result) {
        val a = activity.get()
        if (a == null) {
            result.success(emptyList<Any>())
            return
        }
        a.pickDocuments { uris ->
            io.execute {
                val files = uris.mapNotNull { copyIn(it) }
                main.post { result.success(files) }
            }
        }
    }

    private fun pickMedia(result: MethodChannel.Result) {
        val a = activity.get()
        if (a == null || preparingMedia) {
            result.success(mapOf("files" to emptyList<Any>()))
            return
        }
        a.pickMedia { uris ->
            if (uris.isEmpty()) {
                result.success(mapOf("files" to emptyList<Any>()))
                return@pickMedia
            }
            preparingMedia = true
            mediaCancelled = false
            channel?.invokeMethod("preparing", true)
            io.execute {
                val answer = stageMedia(uris)
                preparingMedia = false
                mediaCancelled = false
                main.post {
                    channel?.invokeMethod("preparing", false)
                    result.success(answer)
                }
            }
        }
    }

    /** Copies the picked originals; all or nothing when space is short or the person cancels. */
    private fun stageMedia(uris: List<Uri>): Map<String, Any?> {
        val none = mapOf("files" to emptyList<Any>())
        val root = outgoingRoot()
        root.mkdirs()
        var total = 0L
        for (uri in uris) total += sizeOf(uri) ?: 0L
        val free = freeBytes(root)
        if (free != null && total + SPACE_MARGIN > free) {
            return mapOf("files" to emptyList<Any>(), "problem" to "lowSpace")
        }
        val files = mutableListOf<Map<String, Any?>>()
        for (uri in uris) {
            if (mediaCancelled) break
            val one = copyIn(uri)
            if (one != null) files.add(one)
        }
        if (mediaCancelled) {
            files.forEach { (it["path"] as? String)?.let { p -> File(p).parentFile?.deleteRecursively() } }
            return none
        }
        // Everything failed after the check passed: most likely the disk filled up meanwhile.
        if (files.isEmpty() && (freeBytes(root) ?: Long.MAX_VALUE) < SPACE_MARGIN) {
            return mapOf("files" to emptyList<Any>(), "problem" to "lowSpace")
        }
        return mapOf("files" to files)
    }

    private fun sizeOf(uri: Uri): Long? = try {
        app.contentResolver.query(uri, arrayOf(OpenableColumns.SIZE), null, null, null)?.use { c ->
            if (c.moveToFirst() && !c.isNull(0)) c.getLong(0) else null
        }
    } catch (e: Exception) {
        null
    }

    /** Bytes free on the volume holding [path] (its nearest existing parent); null when unknown. */
    private fun freeBytes(path: File?): Long? {
        var dir: File? = path ?: app.noBackupFilesDir
        while (dir != null && !dir.exists()) dir = dir.parentFile
        if (dir == null) return null
        return try {
            StatFs(dir.path).availableBytes
        } catch (e: Exception) {
            null
        }
    }

    // ------------------------------------------------------------------ copies of files to send

    private fun outgoingRoot() = File(app.noBackupFilesDir, "outgoing")

    /** Copies one picked or shared document into app storage; null when it cannot be read. */
    private fun copyIn(uri: Uri): Map<String, Any?>? {
        if (uri.scheme != ContentResolver.SCHEME_CONTENT) {
            Log.w(TAG, "ignored a non-content URI")
            return null
        }
        if (uri.authority == "${app.packageName}.files") {
            Log.w(TAG, "ignored one of our own URIs")
            return null
        }
        val resolver = app.contentResolver
        var name: String? = null
        try {
            resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
                if (c.moveToFirst() && !c.isNull(0)) name = c.getString(0)
            }
        } catch (e: Exception) {
            // No name: fall back below.
        }
        val safe = safeName(name ?: uri.lastPathSegment)
        val dir = File(outgoingRoot(), UUID.randomUUID().toString())
        val dest = File(dir, safe)
        return try {
            if (!dir.mkdirs()) throw IOException("mkdirs")
            val input = resolver.openInputStream(uri) ?: throw IOException("no stream")
            input.use { inp -> FileOutputStream(dest).use { out -> copy(inp, out, null); out.fd.sync() } }
            mapOf("path" to dest.absolutePath, "name" to safe, "size" to dest.length())
        } catch (e: Exception) {
            Log.w(TAG, "could not copy a picked file: ${e.javaClass.simpleName}")
            dir.deleteRecursively()
            null
        }
    }

    private fun safeName(raw: String?): String {
        val base = raw?.substringAfterLast('/')?.substringAfterLast('\\')?.trim().orEmpty()
        val cleaned = base.filter { it != '\u0000' }.take(200)
        return if (cleaned.isEmpty() || cleaned == "." || cleaned == "..") "file" else cleaned
    }

    private fun pruneCopies(keep: Set<String>, release: Set<String>) {
        val root = outgoingRoot().canonicalFile
        fun dirOf(path: String): File? {
            val f = File(path).canonicalFile
            val parent = f.parentFile ?: return null
            return if (parent.parentFile == root) parent else null
        }
        val keepDirs = keep.mapNotNull { dirOf(it) }.toSet()
        for (path in release) {
            val dir = dirOf(path) ?: continue
            if (dir !in keepDirs) dir.deleteRecursively()
        }
        val now = System.currentTimeMillis()
        root.listFiles()?.forEach { dir ->
            if (dir.canonicalFile !in keepDirs && now - dir.lastModified() > ORPHAN_AGE_MS) {
                dir.deleteRecursively()
            }
        }
    }

    // ------------------------------------------------------------------ publishing received files

    private fun prefs(): SharedPreferences = app.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    private fun publish(path: String, name: String, result: MethodChannel.Result) {
        if (Build.VERSION.SDK_INT < 29 &&
            ContextCompat.checkSelfPermission(app, android.Manifest.permission.WRITE_EXTERNAL_STORAGE) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            val a = activity.get()
            if (a == null) {
                result.error("failed", "no activity to ask for storage", null)
                return
            }
            a.requestPermission(android.Manifest.permission.WRITE_EXTERNAL_STORAGE) { granted ->
                if (granted) publish(path, name, result) else result.error("denied", "storage refused", null)
            }
            return
        }
        io.execute {
            val outcome = try {
                if (Build.VERSION.SDK_INT >= 29) publishMediaStore(path, name) else publishLegacy(path, name)
            } catch (e: Exception) {
                Log.w(TAG, "publishing a received file failed: ${e.javaClass.simpleName}")
                null
            }
            main.post {
                if (outcome != null) result.success(outcome) else result.error("failed", "publish failed", null)
            }
        }
    }

    /** Android 10+: MediaStore Downloads, `Download/Synk`. */
    private fun publishMediaStore(path: String, name: String): Map<String, Any?>? {
        val prefs = prefs()
        val doneKey = "done:$path"
        val pendingKey = "pending:$path"
        val src = File(path)
        if (!src.isFile) {
            // Published before; the app lost the answer (killed before storing it).
            val done = prefs.getString(doneKey, null) ?: return null
            return mapOf("uri" to done.substringBefore('|'), "displayPath" to done.substringAfter('|'))
        }
        val resolver = app.contentResolver
        // A copy that a kill interrupted: remove it before starting again.
        prefs.getString(pendingKey, null)?.let { old ->
            try {
                resolver.delete(Uri.parse(old), null, null)
            } catch (e: Exception) {
                // Already gone (the OS drops stale pending entries).
            }
            prefs.edit().remove(pendingKey).commit()
        }
        val values = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, name)
            put(MediaStore.MediaColumns.MIME_TYPE, mimeOf(name))
            put(MediaStore.MediaColumns.RELATIVE_PATH, "${Environment.DIRECTORY_DOWNLOADS}/Synk")
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }
        val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values) ?: return null
        prefs.edit().putString(pendingKey, uri.toString()).commit()
        try {
            val written = MessageDigest.getInstance("SHA-256")
            resolver.openFileDescriptor(uri, "w")?.use { pfd ->
                FileInputStream(src).use { inp ->
                    FileOutputStream(pfd.fileDescriptor).use { out ->
                        copy(inp, out, written)
                        out.flush()
                        pfd.fileDescriptor.sync()
                    }
                }
            } ?: throw IOException("no descriptor")
            val stored = MessageDigest.getInstance("SHA-256")
            resolver.openInputStream(uri)?.use { inp -> drain(inp, stored) } ?: throw IOException("no stream")
            if (!MessageDigest.isEqual(written.digest(), stored.digest())) throw IOException("copy differs")
            values.clear()
            values.put(MediaStore.MediaColumns.IS_PENDING, 0)
            resolver.update(uri, values, null, null)
        } catch (e: Exception) {
            try {
                resolver.delete(uri, null, null)
            } catch (ignored: Exception) {
            }
            prefs.edit().remove(pendingKey).commit()
            throw e
        }
        var shown = name
        try {
            resolver.query(uri, arrayOf(MediaStore.MediaColumns.DISPLAY_NAME), null, null, null)?.use { c ->
                if (c.moveToFirst() && !c.isNull(0)) shown = c.getString(0)
            }
        } catch (e: Exception) {
            // Keep the requested name.
        }
        val display = "${Environment.DIRECTORY_DOWNLOADS}/Synk/$shown"
        prefs.edit().putString(doneKey, "$uri|$display").remove(pendingKey).commit()
        src.delete()
        return mapOf("uri" to uri.toString(), "displayPath" to display)
    }

    /** Android 7–9: the public `Download/Synk` by path (WRITE_EXTERNAL_STORAGE granted). */
    @Suppress("DEPRECATION")
    private fun publishLegacy(path: String, name: String): Map<String, Any?>? {
        val prefs = prefs()
        val doneKey = "done:$path"
        val src = File(path)
        if (!src.isFile) {
            val done = prefs.getString(doneKey, null) ?: return null
            return mapOf("uri" to done.substringBefore('|'), "displayPath" to done.substringAfter('|'))
        }
        val dir = File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS), "Synk")
        if (!dir.isDirectory && !dir.mkdirs()) return null
        val dest = uniqueFile(dir, name)
        // Same volume as the app's external files: a rename moves no bytes.
        if (!src.renameTo(dest)) {
            val written = MessageDigest.getInstance("SHA-256")
            val part = File(dir, ".${dest.name}.synkcopy")
            try {
                FileInputStream(src).use { inp ->
                    FileOutputStream(part).use { out -> copy(inp, out, written); out.fd.sync() }
                }
                val stored = MessageDigest.getInstance("SHA-256")
                FileInputStream(part).use { drain(it, stored) }
                if (!MessageDigest.isEqual(written.digest(), stored.digest())) throw IOException("copy differs")
                if (!part.renameTo(dest)) throw IOException("rename")
            } catch (e: Exception) {
                part.delete()
                throw e
            }
            src.delete()
        }
        MediaScannerConnection.scanFile(app, arrayOf(dest.absolutePath), null, null)
        val display = "${Environment.DIRECTORY_DOWNLOADS}/Synk/${dest.name}"
        val uri = Uri.fromFile(dest).toString()
        prefs.edit().putString(doneKey, "$uri|$display").commit()
        return mapOf("uri" to uri, "displayPath" to display)
    }

    private fun uniqueFile(dir: File, name: String): File {
        var f = File(dir, name)
        if (!f.exists()) return f
        val dot = name.lastIndexOf('.')
        val stem = if (dot > 0) name.substring(0, dot) else name
        val ext = if (dot > 0) name.substring(dot) else ""
        var i = 1
        while (f.exists()) {
            f = File(dir, "$stem ($i)$ext")
            i += 1
        }
        return f
    }

    private fun copy(input: InputStream, output: OutputStream, digest: MessageDigest?) {
        val buf = ByteArray(COPY_BUFFER)
        while (true) {
            if (mediaCancelled) throw IOException("cancelled")
            val n = input.read(buf)
            if (n < 0) break
            output.write(buf, 0, n)
            digest?.update(buf, 0, n)
        }
    }

    private fun drain(input: InputStream, digest: MessageDigest) {
        val buf = ByteArray(COPY_BUFFER)
        while (true) {
            val n = input.read(buf)
            if (n < 0) break
            digest.update(buf, 0, n)
        }
    }

    // ------------------------------------------------------------------ Open / Share

    private fun mimeOf(name: String): String {
        val ext = name.substringAfterLast('.', "").lowercase()
        return MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext) ?: "application/octet-stream"
    }

    private fun contentUriFor(path: String?, published: String?): Uri? {
        if (!published.isNullOrEmpty()) {
            val u = Uri.parse(published)
            if (u.scheme == ContentResolver.SCHEME_CONTENT) return u
            if (u.scheme == ContentResolver.SCHEME_FILE) {
                val p = u.path ?: return null
                return fileProviderUri(File(p))
            }
        }
        if (path.isNullOrEmpty()) return null
        return fileProviderUri(File(path))
    }

    private fun fileProviderUri(file: File): Uri? = try {
        if (file.isFile) FileProvider.getUriForFile(app, "${app.packageName}.files", file) else null
    } catch (e: IllegalArgumentException) {
        // Outside the provider's roots.
        null
    }

    private fun openOrShare(path: String?, published: String?, share: Boolean): Boolean {
        val uri = contentUriFor(path, published) ?: return false
        val name = path?.substringAfterLast('/') ?: uri.lastPathSegment ?: ""
        val mime = app.contentResolver.getType(uri) ?: mimeOf(name)
        val intent = if (share) {
            Intent.createChooser(
                Intent(Intent.ACTION_SEND)
                    .setType(mime)
                    .putExtra(Intent.EXTRA_STREAM, uri)
                    .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                    .also { it.clipData = ClipData.newRawUri(name, uri) },
                null,
            )
        } else {
            Intent(Intent.ACTION_VIEW)
                .setDataAndType(uri, mime)
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        val a = activity.get()
        return try {
            if (a != null) {
                a.startActivity(intent)
            } else {
                app.startActivity(intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            }
            true
        } catch (e: ActivityNotFoundException) {
            false
        }
    }

    // ------------------------------------------------------------------ held-file wake-up (task 18)

    /** Firebase is set up in this build (google-services.json was present). */
    private fun pushAvailable(): Boolean = try {
        FirebaseApp.getApps(app).isNotEmpty()
    } catch (e: Exception) {
        false
    }

    /** The FCM token, or null when push is not set up or the token is unavailable. */
    private fun pushToken(result: MethodChannel.Result) {
        if (!pushAvailable()) {
            result.success(null)
            return
        }
        try {
            FirebaseMessaging.getInstance().token.addOnCompleteListener { task ->
                // A secret: never logged.
                result.success(if (task.isSuccessful) task.result else null)
            }
        } catch (e: Exception) {
            Log.w(TAG, "push token unavailable: ${e.javaClass.simpleName}")
            result.success(null)
        }
    }

    /** FCM rotated the token: Dart registers it with the server. */
    fun onPushToken(token: String) {
        main.post { channel?.invokeMethod("pushToken", token) }
    }

    /**
     * A push said a held file is waiting. Called on FCM's worker thread. Starts the app's
     * engine headless if the process has none (Dart's main starts the Rust engine, whose
     * link lists the held files), or tells a running one to reconnect now. Then keeps the
     * worker thread, within the high-priority message's window, until the transfer service
     * runs or [WAKE_WAIT_MS] passes, so the service may still start from the background.
     */
    fun onHoldPush(context: Context) {
        val posted = CountDownLatch(1)
        main.post {
            try {
                val running = FlutterEngineCache.getInstance().get(ENGINE_ID) != null
                engine(context)
                if (running) command("wake")
            } catch (e: Exception) {
                Log.w(TAG, "wake-up could not start the app: ${e.javaClass.simpleName}")
            } finally {
                posted.countDown()
            }
        }
        posted.await(2, TimeUnit.SECONDS)
        val deadline = SystemClock.elapsedRealtime() + WAKE_WAIT_MS
        while (!TransferService.running && SystemClock.elapsedRealtime() < deadline) {
            try {
                Thread.sleep(250)
            } catch (e: InterruptedException) {
                return
            }
        }
    }

    // ------------------------------------------------------------------ transfer service

    private fun applyBackground(status: Map<String, Any?>) {
        backgroundStatus = status
        val active = status["active"] == true
        if (!active) {
            if (TransferService.running) app.stopService(Intent(app, TransferService::class.java))
            return
        }
        if (TransferService.running) {
            TransferService.update(app, status)
            return
        }
        if (serviceTimedOut) return
        askForNotificationsOnce()
        try {
            ContextCompat.startForegroundService(app, Intent(app, TransferService::class.java))
        } catch (e: Exception) {
            // Android 12+ refuses a start from the background; the next time the app is in
            // front (onForeground) it is started again. Sends meanwhile pause, not fail.
            Log.w(TAG, "transfer service not started: ${e.javaClass.simpleName}")
        }
    }

    /** Android 13+: the notification permission, asked the first time the service starts. */
    private fun askForNotificationsOnce() {
        if (Build.VERSION.SDK_INT < 33) return
        val permission = android.Manifest.permission.POST_NOTIFICATIONS
        if (ContextCompat.checkSelfPermission(app, permission) == PackageManager.PERMISSION_GRANTED) return
        val prefs = prefs()
        if (prefs.getBoolean(ASKED_NOTIFICATIONS, false)) return
        val a = activity.get() ?: return
        prefs.edit().putBoolean(ASKED_NOTIFICATIONS, true).apply()
        a.requestPermission(permission) { granted ->
            if (granted) backgroundStatus?.let { TransferService.update(app, it) }
        }
    }
}
