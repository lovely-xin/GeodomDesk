package com.carriez.flutter_hbb

import ffi.FFI

import android.Manifest
import android.content.Context
import android.media.*
import android.content.pm.PackageManager
import android.media.projection.MediaProjection
import androidx.core.app.ActivityCompat
import android.os.Build
import android.util.Log
import java.nio.ByteBuffer
import kotlin.concurrent.thread

const val AUDIO_ENCODING = AudioFormat.ENCODING_PCM_FLOAT //  ENCODING_OPUS need API 30
const val AUDIO_SAMPLE_RATE = 48000
const val AUDIO_CHANNEL_MASK = AudioFormat.CHANNEL_IN_STEREO
// One 10 ms Opus frame, matching the stereo PCM input of audio_service.
private const val PCM_FRAME_BYTES = (AUDIO_SAMPLE_RATE / 100) * 2 * 4

// Android provides one input at a time. Incoming and outgoing sessions share
// the microphone until the last one ends. A screen rotation only replaces the
// projection used for playback, it does not own a call.
internal object AudioRecordHandle {
    private const val LOG_TAG = "AudioCapture"
    private val incomingIds = mutableSetOf<Int>()
    private val outgoingIds = mutableSetOf<String>()
    @Volatile private var service: MainService? = null
    private var projection: MediaProjection? = null
    private var capture: Capture? = null

    @Synchronized
    fun attach(host: MainService) {
        service = host
        if (capture?.let { it.voice && !it.stopped } == true) {
            host.setMicrophoneForegroundService(true)
        }
    }

    @Synchronized
    fun detach(host: MainService) {
        if (host !== service) return
        incomingIds.clear()
        projection = null
        service = null
        if (outgoingIds.isEmpty()) stop()
    }

    @Synchronized
    fun share(host: MainService, next: MediaProjection?): Boolean {
        if (host !== service) return false
        if (projection !== next && capture?.voice == false) stop()
        projection = next
        return refresh(host)
    }

    @Synchronized
    fun incoming(host: MainService, id: Int, active: Boolean): Boolean {
        if (host !== service) return false
        return update(host, incomingIds, id, active)
    }

    @Synchronized
    fun outgoing(context: Context, id: String, active: Boolean): Boolean =
        update(context, outgoingIds, id, active)

    @Synchronized
    fun endOutgoing(context: Context) {
        if (outgoingIds.isEmpty()) return
        outgoingIds.clear()
        refresh(context)
    }

    private fun <T> update(context: Context, owners: MutableSet<T>, id: T, active: Boolean): Boolean {
        if (!active) return !owners.remove(id) || refresh(context)
        if (!owners.add(id)) return refresh(context)
        if (refresh(context)) return true
        owners.remove(id)
        if (incomingIds.isEmpty() && outgoingIds.isEmpty()) refresh(context)
        return false
    }

    private fun refresh(context: Context): Boolean {
        val voice = incomingIds.isNotEmpty() || outgoingIds.isNotEmpty()
        val running = capture
        if (running != null && running.voice == voice && !running.stopped) {
            // An outgoing call can predate the screen-sharing service.
            return !voice || service?.setMicrophoneForegroundService(true) != false
        }
        stop()
        if (!voice) {
            service?.setMicrophoneForegroundService(false)
            if (projection == null || Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return true
        } else if (!isSupportVoiceCall() || service?.setMicrophoneForegroundService(true) == false) {
            return false
        }
        val recorder = createRecorder(context, voice)
        if (recorder != null && start(recorder, voice)) return true
        if (voice) service?.setMicrophoneForegroundService(false)
        return false
    }

    private fun createRecorder(context: Context, voice: Boolean): AudioRecord? {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return null
        if (ActivityCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) !=
            PackageManager.PERMISSION_GRANTED) return null
        return try {
            val builder = AudioRecord.Builder().setAudioFormat(
                AudioFormat.Builder()
                    .setEncoding(AUDIO_ENCODING)
                    .setSampleRate(AUDIO_SAMPLE_RATE)
                    .setChannelMask(AUDIO_CHANNEL_MASK)
                    .build()
            )
            if (voice) {
                builder.setAudioSource(MediaRecorder.AudioSource.VOICE_COMMUNICATION)
            } else {
                val playback = AudioPlaybackCaptureConfiguration.Builder(projection ?: return null)
                    .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
                    .addMatchingUsage(AudioAttributes.USAGE_ALARM)
                    .addMatchingUsage(AudioAttributes.USAGE_GAME)
                    .addMatchingUsage(AudioAttributes.USAGE_UNKNOWN)
                    .build()
                builder.setAudioPlaybackCaptureConfig(playback)
            }
            builder.build()
        } catch (error: Exception) {
            Log.e(LOG_TAG, "Cannot configure audio capture", error)
            null
        }
    }

    private class Capture(val recorder: AudioRecord, val voice: Boolean) {
        @Volatile var stopped = false
        val worker = thread(start = false, name = "AudioCapture") {
            try {
                val buffer = ByteBuffer.allocateDirect(PCM_FRAME_BYTES)
                var filled = 0
                while (!stopped) {
                    // AudioRecord writes at the start of a direct buffer and leaves its
                    // position unchanged. A short read needs a view on the remainder.
                    val target = if (filled == 0) buffer else {
                        buffer.position(filled)
                        buffer.slice()
                    }
                    val count = recorder.read(target, PCM_FRAME_BYTES - filled, AudioRecord.READ_BLOCKING)
                    if (stopped) break
                    if (count <= 0) {
                        Log.w(LOG_TAG, "Audio capture stopped ($count)")
                        break
                    }
                    filled += count
                    if (filled == PCM_FRAME_BYTES) {
                        buffer.rewind()
                        synchronized(this) {
                            if (!stopped) FFI.onAudioFrameUpdate(buffer, voice)
                        }
                        filled = 0
                    }
                }
            } catch (error: IllegalStateException) {
                if (!stopped) Log.e(LOG_TAG, "Audio read failed", error)
            } finally {
                // Do not wait for the owner lock. stop() holds it while joining
                // the worker, and a replacement may already be recording.
                synchronized(this) {
                    if (!stopped) {
                        stopped = true
                        FFI.setFrameRawEnable("audio", false)
                        if (voice) service?.setMicrophoneForegroundService(false)
                    }
                }
                recorder.release()
            }
        }
    }

    private fun start(recorder: AudioRecord, voice: Boolean): Boolean {
        return try {
            recorder.startRecording()
            check(recorder.recordingState == AudioRecord.RECORDSTATE_RECORDING)
            val current = Capture(recorder, voice)
            FFI.setFrameRawEnable("audio", true)
            current.worker.start()
            capture = current
            true
        } catch (error: Exception) {
            Log.e(LOG_TAG, "Cannot start audio capture", error)
            FFI.setFrameRawEnable("audio", false)
            recorder.release()
            false
        }
    }

    private fun stop() {
        val current = capture ?: return
        capture = null
        synchronized(current) {
            current.stopped = true
            FFI.setFrameRawEnable("audio", false)
        }
        try {
            current.recorder.stop()
        } catch (_: IllegalStateException) {
            // A capture error may already have released the recorder.
        }
        current.worker.join(300)
    }

    fun getVoiceCallStartError(context: Context): String {
        return if (ActivityCompat.checkSelfPermission(
            context,
            Manifest.permission.RECORD_AUDIO
        ) != PackageManager.PERMISSION_GRANTED) {
            "To start a voice call, enable \"Audio capture\" on the \"Share screen\" page."
        } else {
            "Failed to start voice call."
        }
    }
}
