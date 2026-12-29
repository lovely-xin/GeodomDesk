package com.carriez.flutter_hbb

import ffi.FFI

/**
 * Capture screen,get video and audio,send to rust.
 * Dispatch notifications
 *
 * Inspired by [droidVNC-NG] https://github.com/bk138/droidVNC-NG
 */

import android.Manifest
import android.annotation.SuppressLint
import android.app.*
import android.app.PendingIntent.FLAG_IMMUTABLE
import android.app.PendingIntent.FLAG_UPDATE_CURRENT
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.content.res.Configuration
import android.content.res.Configuration.ORIENTATION_LANDSCAPE
import android.graphics.Color
import android.graphics.PixelFormat
import android.hardware.display.DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR
import android.hardware.display.VirtualDisplay
import android.media.*
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.*
import android.util.DisplayMetrics
import android.util.Log
import android.view.Surface
import android.view.WindowManager
import androidx.annotation.Keep
import androidx.annotation.RequiresApi
import androidx.core.app.ActivityCompat
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import org.json.JSONException
import org.json.JSONObject
import kotlin.math.max
import kotlin.math.min

const val DEFAULT_NOTIFY_TITLE = "GeodomDesk"
const val DEFAULT_NOTIFY_TEXT = "Service is running"
const val DEFAULT_NOTIFY_ID = 1
private const val NOTIFY_ID_OFFSET = 100
private const val VOICE_CALL_TAG = "voice"

const val MAX_SCREEN_SIZE = 1200

class MainService : Service() {

    @Keep
    @RequiresApi(Build.VERSION_CODES.N)
    fun rustPointerInput(kind: Int, mask: Int, x: Int, y: Int) {
        if (!isReady) return
        // turn on screen with LEFT_DOWN when screen off
        if (!powerManager.isInteractive && (kind == 0 || mask == LEFT_DOWN)) {
            if (wakeLock.isHeld) {
                Log.d(logTag, "Turn on Screen, WakeLock release")
                wakeLock.release()
            }
            Log.d(logTag,"Turn on Screen")
            wakeLock.acquire(5000)
        } else {
            when (kind) {
                0 -> { // touch
                    InputService.ctx?.onTouchInput(mask, x, y)
                }
                1 -> { // mouse
                    InputService.ctx?.onMouseInput(mask, x, y)
                }
                else -> {
                }
            }
        }
    }

    @Keep
    @RequiresApi(Build.VERSION_CODES.N)
    fun rustKeyEventInput(input: ByteArray) {
        InputService.ctx?.onKeyEvent(input)
    }

    @Keep
    fun rustGetByName(name: String): String {
        return when (name) {
            "screen_size" -> {
                JSONObject().apply {
                    put("width",SCREEN_INFO.width)
                    put("height",SCREEN_INFO.height)
                    put("scale",SCREEN_INFO.scale)
                }.toString()
            }
            "is_start" -> {
                isStart.toString()
            }
            else -> ""
        }
    }

    @Keep
    fun rustSetByName(name: String, arg1: String, arg2: String) {
        when (name) {
            "add_connection" -> {
                try {
                    val jsonObject = JSONObject(arg1)
                    val id = jsonObject["id"] as Int
                    val username = jsonObject["name"] as String
                    val peerId = jsonObject["peer_id"] as String
                    val authorized = jsonObject["authorized"] as Boolean
                    val fileTransfer = jsonObject.getBoolean("is_file_transfer")
                    val terminal = jsonObject.optBoolean("is_terminal")
                    val tunnel = jsonObject.optString("port_forward").isNotEmpty()
                    val type = when {
                        fileTransfer -> translate("Transfer file")
                        jsonObject.optBoolean("is_view_camera") -> translate("View camera")
                        terminal -> translate("Terminal")
                        tunnel -> translate("TCP tunneling")
                        else -> translate("Share screen")
                    }
                    if (authorized) {
                        onClientAuthorizedNotification(id, type, username, peerId)
                    } else {
                        requestNotification(id, type, username, peerId)
                    }
                } catch (e: JSONException) {
                    e.printStackTrace()
                }
            }
            "remove_connection" -> arg1.toIntOrNull()?.let { id ->
                cancelNotification(id)
                cancelVoiceNotification(id)
                AudioRecordHandle.incoming(this, id, false)
            }
            "update_voice_call_state" -> {
                try {
                    val jsonObject = JSONObject(arg1)
                    val id = jsonObject["id"] as Int
                    val username = jsonObject["name"] as String
                    val peerId = jsonObject["peer_id"] as String
                    val inVoiceCall = jsonObject["in_voice_call"] as Boolean
                    val incomingVoiceCall = jsonObject["incoming_voice_call"] as Boolean
                    if (incomingVoiceCall && !inVoiceCall) {
                        requestNotification(id, translate("Voice call"), username, peerId, VOICE_CALL_TAG)
                    } else {
                        cancelVoiceNotification(id)
                        if (!AudioRecordHandle.incoming(this, id, inVoiceCall)) {
                            val error = if (inVoiceCall) AudioRecordHandle.getVoiceCallStartError(this)
                                else "Failed to switch out voice call."
                            showVoiceCallError(error)
                        }
                    }
                } catch (e: JSONException) {
                    e.printStackTrace()
                }
            }
            "refresh_capture" -> serviceHandler.post { refreshCapture() }
            "half_scale" -> {
                val halfScale = arg1.toBoolean()
                if (isHalfScale != halfScale) {
                    isHalfScale = halfScale
                    updateScreenInfo(resources.configuration.orientation)
                }
                
            }
            else -> {
            }
        }
    }

    private lateinit var serviceHandler: Handler

    private val powerManager: PowerManager by lazy { applicationContext.getSystemService(Context.POWER_SERVICE) as PowerManager }
    private val wakeLock: PowerManager.WakeLock by lazy { powerManager.newWakeLock(PowerManager.ACQUIRE_CAUSES_WAKEUP or PowerManager.SCREEN_BRIGHT_WAKE_LOCK, "rustdesk:wakelock")}

    companion object {
        // The host can still serve files after Android revokes projection.
        @Volatile var isRunning = false
            private set
        @Volatile private var _isReady = false
        @Volatile private var _isStart = false
        val isReady: Boolean
            get() = _isReady
        val isStart: Boolean
            get() = _isStart
    }

    private val logTag = "LOG_SERVICE"
    private val binder = LocalBinder()

    private var reuseVirtualDisplay = Build.VERSION.SDK_INT > 33

    // video
    private var mediaProjection: MediaProjection? = null
    private var mediaProjectionCallback: MediaProjection.Callback? = null
    private var projectionRequest: ProjectionRequest? = null
    private var mediaProjectionForegroundService = false
    private var microphoneForegroundService = false
    private var surface: Surface? = null
    private var imageReader: ImageReader? = null
    private var virtualDisplay: VirtualDisplay? = null

    // notification
    private lateinit var notificationManager: NotificationManager
    private lateinit var notificationChannel: String

    override fun onCreate() {
        super.onCreate()
        Log.d(logTag,"MainService onCreate, sdk int:${Build.VERSION.SDK_INT} reuseVirtualDisplay:$reuseVirtualDisplay")
        val captureThread = HandlerThread("ScreenCapture", Process.THREAD_PRIORITY_DEFAULT)
        captureThread.start()
        serviceHandler = Handler(captureThread.looper)
        initNotification()
        // init publishes this service to callbacks from existing Rust threads.
        FFI.init(this)
        updateScreenInfo(resources.configuration.orientation)

        // keep the config dir same with flutter
        val prefs = applicationContext.getSharedPreferences(KEY_SHARED_PREFERENCES, Context.MODE_PRIVATE)
        val configPath = prefs.getString(KEY_APP_DIR_CONFIG_PATH, "") ?: ""
        val homePath = applicationContext.getExternalFilesDir(null)?.absolutePath
            ?: applicationContext.filesDir.absolutePath
        FFI.startServer(configPath, homePath, "")
        FFI.setInputServiceOpen(InputService.isOpen)

        createForegroundNotification()
    }

    override fun onDestroy() {
        invalidateProjectionRequest()
        AudioRecordHandle.detach(this)
        stopCapture()
        virtualDisplay?.release()
        virtualDisplay = null
        releaseMediaProjection()
        serviceHandler.looper.quitSafely()
        stopService(Intent(this, FloatingWindowService::class.java))
        super.onDestroy()
    }

    // Swiping the app away from recents destroys the UI but this service keeps
    // the process alive, so outgoing sessions would stay connected with no way
    // to close them. Incoming connections are unaffected: the service keeps
    // running so the device stays reachable.
    override fun onTaskRemoved(rootIntent: Intent?) {
        Log.d(logTag, "onTaskRemoved, closing outgoing sessions")
        FFI.closeAllSessions()
        AudioRecordHandle.endOutgoing(this)
        super.onTaskRemoved(rootIntent)
    }

    private var isHalfScale = false

    @Synchronized
    private fun updateScreenInfo(orientation: Int) {
        var w: Int
        var h: Int
        var dpi: Int
        val windowManager = getSystemService(Context.WINDOW_SERVICE) as WindowManager

        @Suppress("DEPRECATION")
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val m = windowManager.maximumWindowMetrics
            w = m.bounds.width()
            h = m.bounds.height()
            dpi = resources.configuration.densityDpi
        } else {
            val dm = DisplayMetrics()
            windowManager.defaultDisplay.getRealMetrics(dm)
            w = dm.widthPixels
            h = dm.heightPixels
            dpi = dm.densityDpi
        }

        val max = max(w,h)
        val min = min(w,h)
        if (orientation == ORIENTATION_LANDSCAPE) {
            w = max
            h = min
        } else {
            w = min
            h = max
        }
        Log.d(logTag,"updateScreenInfo:w:$w,h:$h")
        var scale = 1
        if (w != 0 && h != 0) {
            if (isHalfScale && (w > MAX_SCREEN_SIZE || h > MAX_SCREEN_SIZE)) {
                scale = 2
                w /= scale
                h /= scale
                dpi /= scale
            }
            if (SCREEN_INFO.width == w && SCREEN_INFO.height == h &&
                SCREEN_INFO.scale == scale && SCREEN_INFO.dpi == dpi) return
            val restart = isStart
            if (restart) pauseCapture()
            SCREEN_INFO.width = w
            SCREEN_INFO.height = h
            SCREEN_INFO.scale = scale
            SCREEN_INFO.dpi = dpi
            FFI.refreshScreen()
            if (restart) refreshCapture()

        }
    }

    override fun onBind(intent: Intent): IBinder {
        Log.d(logTag, "service onBind")
        return binder
    }

    inner class LocalBinder : Binder() {
        init {
            Log.d(logTag, "LocalBinder init")
        }

        fun getService(): MainService = this@MainService
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        Log.d("whichService", "this service: ${Thread.currentThread()}")
        super.onStartCommand(intent, flags, startId)
        if (intent?.action == ACT_INIT_MEDIA_PROJECTION_AND_SERVICE) {
            if (!isRunning) {
                isRunning = true
                AudioRecordHandle.attach(this)
                FFI.startService()
            }
            val grant = intent.getParcelableExtra<Intent>(EXT_MEDIA_PROJECTION_RES_INTENT)
            if (grant != null) {
                replaceMediaProjection(grant)
            } else {
                checkMediaPermission()
                requestScreenCapture()
            }
        }
        return START_NOT_STICKY // don't use sticky (auto restart), the new service (from auto restart) will lose control
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        updateScreenInfo(newConfig.orientation)
    }

    @Synchronized
    private fun invalidateProjectionRequest() {
        isRunning = false
        _isReady = false
        projectionRequest = null
    }

    // A result belongs to this service instance and this request only. A late
    // grant must never restart a stopped service or replace a newer projection.
    private inner class ProjectionRequest(val fromUi: Boolean) :
        ResultReceiver(Handler(Looper.getMainLooper())) {
        override fun onReceiveResult(resultCode: Int, resultData: Bundle?) {
            synchronized(this@MainService) {
                if (projectionRequest !== this) return
                try {
                    if (resultCode == Activity.RESULT_OK && isRunning && !isReady) {
                        resultData?.getParcelable<Intent>(EXT_MEDIA_PROJECTION_RES_INTENT)
                            ?.let { replaceMediaProjection(it) }
                    }
                } finally {
                    projectionRequest = null
                }
            }
        }
    }

    @Synchronized
    fun requestScreenCapture(activity: Activity? = null): Boolean {
        if (!isRunning) return false
        if (isReady) return true
        // Android can silently suppress a background launch. An explicit tap
        // in the foreground may replace it, but cannot stack two dialogs.
        val pending = projectionRequest
        if (pending != null && (activity == null || pending.fromUi)) return true
        val request = ProjectionRequest(activity != null)
        val intent = Intent(this, PermissionRequestTransparentActivity::class.java).apply {
            action = ACT_REQUEST_MEDIA_PROJECTION
            if (activity == null) flags = Intent.FLAG_ACTIVITY_NEW_TASK
            putExtra(EXT_MEDIA_PROJECTION_RESULT_RECEIVER, request)
        }
        projectionRequest = request
        try {
            (activity ?: this).startActivity(intent)
            return true
        } catch (error: SecurityException) {
            Log.w(logTag, "Screen capture request blocked", error)
        } catch (error: android.content.ActivityNotFoundException) {
            Log.w(logTag, "Screen capture activity unavailable", error)
        }
        projectionRequest = null
        return false
    }

    @SuppressLint("WrongConstant")
    private fun createSurface(): Surface {
        val reader = ImageReader.newInstance(
            SCREEN_INFO.width, SCREEN_INFO.height, PixelFormat.RGBA_8888, 4
        )
        imageReader = reader
        reader.setOnImageAvailableListener(::readLatestImage, serviceHandler)
        return reader.surface
    }

    // Rotation must not close a plane while JNI is copying it.
    private var imageReadFailed = false

    @Synchronized
    private fun readLatestImage(reader: ImageReader) {
        if (reader !== imageReader || !isStart) return
        try {
            reader.acquireLatestImage()?.use { image ->
                val plane = image.planes.firstOrNull() ?: return
                val buffer = plane.buffer
                buffer.rewind()
                FFI.onVideoFrameUpdate(buffer, image.width, image.height, plane.rowStride)
                imageReadFailed = false
            }
        } catch (error: RuntimeException) {
            if (error !is IllegalStateException && error !is UnsupportedOperationException) throw error
            if (!imageReadFailed) Log.w(logTag, "Could not read screen image", error)
            imageReadFailed = true
        }
    }

    private fun releaseMediaProjection() {
        val projection = mediaProjection
        val callback = mediaProjectionCallback
        mediaProjection = null
        mediaProjectionCallback = null
        if (projection != null && callback != null) {
            projection.unregisterCallback(callback)
        }
        projection?.stop()
    }

    @Synchronized
    private fun handleMediaProjectionStopped(stoppedProjection: MediaProjection) {
        if (mediaProjection !== stoppedProjection) {
            return
        }
        Log.d(logTag, "MediaProjection stopped")
        _isReady = false
        InputService.ctx?.cancelPendingInput()
        pauseCapture()
        setMediaProjectionForegroundService(false)
        virtualDisplay?.release()
        virtualDisplay = null
        mediaProjection = null
        mediaProjectionCallback = null
        checkMediaPermission()
    }

    @Synchronized
    private fun replaceMediaProjection(resultIntent: Intent) {
        if (!isRunning) return
        if (!setMediaProjectionForegroundService(true)) {
            reportProjectionFailure()
            return
        }
        val manager = getSystemService(MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
        val projection = try {
            manager.getMediaProjection(Activity.RESULT_OK, resultIntent)
        } catch (error: SecurityException) {
            Log.w(logTag, "Screen capture permission expired", error)
            null
        } catch (error: IllegalStateException) {
            Log.w(logTag, "Screen capture unavailable", error)
            null
        }
        if (projection == null) {
            if (mediaProjection == null) setMediaProjectionForegroundService(false)
            reportProjectionFailure()
            return
        }
        if (isStart) pauseCapture()
        virtualDisplay?.release()
        virtualDisplay = null
        releaseMediaProjection()
        val callback = object : MediaProjection.Callback() {
            override fun onStop() {
                handleMediaProjectionStopped(projection)
            }
        }
        projection.registerCallback(callback, Handler(Looper.getMainLooper()))
        mediaProjection = projection
        mediaProjectionCallback = callback
        _isReady = true
        checkMediaPermission()
        refreshCapture()
    }

    private fun reportProjectionFailure() {
        checkMediaPermission()
        Handler(Looper.getMainLooper()).post {
            if (isRunning && !isReady) {
                MainActivity.flutterMethodChannel?.invokeMethod("screen_capture_failed", null)
            }
        }
    }

    private fun showVoiceCallError(message: String) {
        Handler(Looper.getMainLooper()).post {
            MainActivity.flutterMethodChannel?.invokeMethod("msgbox", mapOf(
                "type" to "custom-nook-nocancel-hasclose-error",
                "title" to "Voice call",
                "text" to message))
        }
    }

    // Both permission results and connection callbacks can arrive out of order.
    // A file transfer or a late approval cannot keep the screen streaming.
    @Synchronized
    private fun refreshCapture() {
        if (!isRunning || !isReady) return
        if (FFI.hasDesktopViewer()) {
            if (!isStart) startCapture()
        } else if (isStart) {
            stopCapture()
        }
    }

    private fun startCapture() {
        val projection = mediaProjection ?: return
        updateScreenInfo(resources.configuration.orientation)
        val captureSurface = createSurface()
        surface = captureSurface
        if (!createOrSetVirtualDisplay(projection, captureSurface)) {
            releaseVideoCapture()
            return
        }

        // The first image can be the only one produced by a static desktop.
        FFI.setFrameRawEnable("video", true)
        _isStart = true
        MainActivity.rdClipboardManager?.setCaptureStarted(true)

        if (!AudioRecordHandle.share(this, projection)) {
            Log.d(logTag, "Audio capture unavailable")
        }
    }

    private fun releaseVideoCapture() {
        // Retire the reader before its Surface (rustdesk/rustdesk#4118).
        imageReader?.close()
        imageReader = null
        surface?.release()
        surface = null
    }

    @Synchronized
    private fun stopCapture() {
        InputService.ctx?.cancelPendingInput()
        pauseCapture()
    }

    // Rotation and replacement of a live projection keep the same input session.
    private fun pauseCapture() {
        Log.d(logTag, "Stop Capture")
        _isStart = false
        FFI.setFrameRawEnable("video", false)
        MainActivity.rdClipboardManager?.setCaptureStarted(false)
        if (reuseVirtualDisplay) {
            virtualDisplay?.setSurface(null)
        } else {
            virtualDisplay?.release()
            virtualDisplay = null
        }
        releaseVideoCapture()

        AudioRecordHandle.share(this, null)
    }

    fun destroy() {
        Log.d(logTag, "destroy service")
        invalidateProjectionRequest()
        AudioRecordHandle.detach(this)

        stopCapture()

        if (reuseVirtualDisplay) {
            virtualDisplay?.release()
            virtualDisplay = null
        }

        releaseMediaProjection()
        mediaProjectionForegroundService = false
        microphoneForegroundService = false
        checkMediaPermission()
        stopForeground(true)
        stopService(Intent(this, FloatingWindowService::class.java))
        stopSelf()
    }

    fun checkMediaPermission(): Boolean {
        Handler(Looper.getMainLooper()).post { MainActivity.notifyServiceState() }
        return isReady
    }

    // https://github.com/bk138/droidVNC-NG/blob/b79af62db5a1c08ed94e6a91464859ffed6f4e97/app/src/main/java/net/christianbeier/droidvnc_ng/MediaProjectionService.java#L250
    // Reuse virtualDisplay if it exists, to avoid media projection confirmation dialog every connection.
    private fun createOrSetVirtualDisplay(mp: MediaProjection, s: Surface): Boolean {
        return try {
            val existingDisplay = virtualDisplay
            if (existingDisplay != null) {
                existingDisplay.resize(SCREEN_INFO.width, SCREEN_INFO.height, SCREEN_INFO.dpi)
                existingDisplay.setSurface(s)
                true
            } else {
                val display = mp.createVirtualDisplay(
                    "GeodomDeskVD",
                    SCREEN_INFO.width, SCREEN_INFO.height, SCREEN_INFO.dpi, VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
                    s, null, null
                )
                if (display == null) {
                    Log.e(logTag, "createOrSetVirtualDisplay failed")
                    handleVirtualDisplayFailure()
                } else {
                    virtualDisplay = display
                    true
                }
            }
        } catch (e: SecurityException) {
            Log.w(logTag, "Screen capture permission expired", e)
            handleVirtualDisplayFailure()
        } catch (e: IllegalStateException) {
            Log.w(logTag, "Screen capture display unavailable", e)
            handleVirtualDisplayFailure()
        }
    }

    private fun handleVirtualDisplayFailure(): Boolean {
        _isReady = false
        InputService.ctx?.cancelPendingInput()
        virtualDisplay?.release()
        virtualDisplay = null
        releaseMediaProjection()
        setMediaProjectionForegroundService(false)
        if (projectionRequest == null && requestScreenCapture()) {
            checkMediaPermission()
        } else {
            reportProjectionFailure()
        }
        return false
    }

    private fun initNotification() {
        notificationManager = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        notificationChannel = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val channelId = "GeodomDesk"
            val channelName = getString(R.string.host_channel_name)
            val channel = NotificationChannel(
                channelId,
                channelName, NotificationManager.IMPORTANCE_HIGH
            ).apply {
                description = getString(R.string.host_channel_description)
            }
            channel.lightColor = Color.BLUE
            channel.lockscreenVisibility = Notification.VISIBILITY_PRIVATE
            notificationManager.createNotificationChannel(channel)
            channelId
        } else {
            ""
        }
    }

    @SuppressLint("UnspecifiedImmutableFlag")
    private fun notificationBuilder(): NotificationCompat.Builder {
        val intent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_RESET_TASK_IF_NEEDED
            action = Intent.ACTION_MAIN
            addCategory(Intent.CATEGORY_LAUNCHER)
        }
        val pendingIntent = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
            PendingIntent.getActivity(this, 0, intent, FLAG_UPDATE_CURRENT or FLAG_IMMUTABLE)
        } else {
            PendingIntent.getActivity(this, 0, intent, FLAG_UPDATE_CURRENT)
        }
        // Session callbacks can run on different Rust threads.
        return NotificationCompat.Builder(this, notificationChannel)
            .setSmallIcon(R.mipmap.ic_stat_logo)
            .setDefaults(Notification.DEFAULT_ALL)
            .setAutoCancel(true)
            .setOnlyAlertOnce(true)
            .setContentIntent(pendingIntent)
            .setColor(ContextCompat.getColor(this, R.color.primary))
    }

    private fun createForegroundNotification() {
        val notification = notificationBuilder()
            .setOngoing(true)
            .setPriority(NotificationCompat.PRIORITY_DEFAULT)
            .setContentTitle(DEFAULT_NOTIFY_TITLE)
            .setContentText(translate(DEFAULT_NOTIFY_TEXT))
            .build()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(DEFAULT_NOTIFY_ID, notification, foregroundServiceType())
        } else {
            startForeground(DEFAULT_NOTIFY_ID, notification)
        }
    }

    @RequiresApi(Build.VERSION_CODES.Q)
    private fun foregroundServiceType(): Int {
        var serviceType = ServiceInfo.FOREGROUND_SERVICE_TYPE_NONE
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            // Keep a valid FGS type while the unattended host is idle and no capture type is active.
            serviceType = serviceType or ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
        }
        if (mediaProjectionForegroundService) {
            serviceType = serviceType or ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && microphoneForegroundService) {
            serviceType = serviceType or ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
        }
        return serviceType
    }

    private val foregroundTypes = Any()

    private fun setMediaProjectionForegroundService(enabled: Boolean): Boolean =
        synchronized(foregroundTypes) {
            updateForegroundServiceTypes(enabled, microphoneForegroundService)
        }

    internal fun setMicrophoneForegroundService(enabled: Boolean): Boolean =
        synchronized(foregroundTypes) {
            updateForegroundServiceTypes(mediaProjectionForegroundService, enabled)
        }

    private fun updateForegroundServiceTypes(
        mediaProjectionEnabled: Boolean,
        microphoneEnabled: Boolean,
    ): Boolean {
        if (mediaProjectionForegroundService == mediaProjectionEnabled &&
            microphoneForegroundService == microphoneEnabled) {
            return true
        }
        val previousMediaProjection = mediaProjectionForegroundService
        val previousMicrophone = microphoneForegroundService
        mediaProjectionForegroundService = mediaProjectionEnabled
        microphoneForegroundService = microphoneEnabled
        return try {
            createForegroundNotification()
            true
        } catch (error: SecurityException) {
            mediaProjectionForegroundService = previousMediaProjection
            microphoneForegroundService = previousMicrophone
            Log.e(logTag, "Failed to update foreground service types", error)
            false
        } catch (error: IllegalStateException) {
            mediaProjectionForegroundService = previousMediaProjection
            microphoneForegroundService = previousMicrophone
            Log.e(logTag, "Failed to update foreground service types", error)
            false
        }
    }

    private fun requestNotification(
        clientID: Int,
        type: String,
        username: String,
        peerId: String,
        tag: String? = null
    ) {
        val notification = notificationBuilder()
            .setPriority(NotificationCompat.PRIORITY_MAX)
            .setContentTitle(translate("Do you accept?"))
            .setContentText("$type · $username ($peerId)")
            .build()
        notificationManager.notify(tag, getClientNotifyID(clientID), notification)
    }

    private fun onClientAuthorizedNotification(
        clientID: Int,
        type: String,
        username: String,
        peerId: String
    ) {
        val notification = notificationBuilder()
            .setPriority(NotificationCompat.PRIORITY_MAX)
            .setContentTitle("$type ${translate("Established")}")
            .setContentText("$username - $peerId")
            .build()
        notificationManager.notify(getClientNotifyID(clientID), notification)
    }

    private fun cancelVoiceNotification(clientID: Int) {
        notificationManager.cancel(VOICE_CALL_TAG, getClientNotifyID(clientID))
    }

    private fun getClientNotifyID(clientID: Int): Int {
        return clientID + NOTIFY_ID_OFFSET
    }

    fun cancelNotification(clientID: Int) {
        notificationManager.cancel(getClientNotifyID(clientID))
    }
}
