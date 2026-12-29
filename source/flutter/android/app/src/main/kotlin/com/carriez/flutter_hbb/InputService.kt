package com.carriez.flutter_hbb

/**
 * Handle remote input and dispatch android gesture
 *
 * Inspired by [droidVNC-NG] https://github.com/bk138/droidVNC-NG
 */

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.content.Intent
import android.graphics.Path
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.widget.EditText
import android.view.accessibility.AccessibilityEvent
import android.view.ViewGroup.LayoutParams
import android.view.accessibility.AccessibilityNodeInfo
import android.view.KeyEvent as KeyEventAndroid
import android.view.ViewConfiguration
import android.graphics.Rect
import android.media.AudioManager
import android.accessibilityservice.AccessibilityServiceInfo
import android.accessibilityservice.AccessibilityServiceInfo.FLAG_INPUT_METHOD_EDITOR
import android.accessibilityservice.AccessibilityServiceInfo.FLAG_RETRIEVE_INTERACTIVE_WINDOWS
import android.view.inputmethod.EditorInfo
import androidx.annotation.RequiresApi
import java.util.LinkedList
import kotlin.math.abs
import kotlin.math.max
import hbb.MessageOuterClass.KeyEvent
import hbb.MessageOuterClass.KeyboardMode
import hbb.KeyEventConverter
import ffi.FFI

// const val BUTTON_UP = 2
// const val BUTTON_BACK = 0x08

const val LEFT_DOWN = 9
const val LEFT_MOVE = 8
const val LEFT_UP = 10
const val RIGHT_UP = 18
// (BUTTON_BACK << 3) | BUTTON_UP
const val BACK_UP = 66
const val WHEEL_BUTTON_DOWN = 33
const val WHEEL_BUTTON_UP = 34
const val WHEEL_DOWN = 523331
const val WHEEL_UP = 963

// src/common.rs MOUSE_TYPE_WHEEL: the controller sends a wheel tick as a
// MouseEvent with these type bits and the scroll delta in y (y < 0 = down).
const val MOUSE_TYPE_WHEEL = 3

// Wheel-tick travel for MOUSE_TYPE_WHEEL events. Three quarters of the legacy
// WHEEL_STEP; tuned on real devices during review (the full 120px felt too
// far per tick).
const val MOUSE_WHEEL_STEP = 90

const val TOUCH_SCALE_START = 1
const val TOUCH_SCALE = 2
const val TOUCH_SCALE_END = 3
const val TOUCH_PAN_START = 4
const val TOUCH_PAN_UPDATE = 5
const val TOUCH_PAN_END = 6

const val WHEEL_STEP = 120
const val WHEEL_DURATION = 50L
const val LONG_TAP_DELAY = 200L

class InputService : AccessibilityService() {

    companion object {
        @Volatile
        var ctx: InputService? = null
        val isOpen: Boolean
            get() = ctx != null
    }

    private fun notifyInputState() {
        // The Flutter UI may not be running to forward this, e.g. when enabled from system settings.
        FFI.setInputServiceOpen(isOpen)
        val inputState = isOpen.toString()
        Handler(Looper.getMainLooper()).post {
            MainActivity.flutterMethodChannel?.invokeMethod(
                "on_state_changed",
                mapOf("name" to "input", "value" to inputState)
            )
        }
    }

    private val logTag = "input service"
    private var leftIsDown = false
    private var touchPath = Path()
    private var stroke: GestureDescription.StrokeDescription? = null
    private var lastTouchGestureStartTime = 0L
    private var mouseX = 0
    private var mouseY = 0
    private val inputHandler = Handler(Looper.getMainLooper())
    @Volatile private var inputGeneration = 0L
    private var longPressTask: Runnable? = null
    private var recentActionTask: Runnable? = null
    // 100(tap timeout) + 400(long press timeout)
    private val longPressDuration = ViewConfiguration.getTapTimeout().toLong() + ViewConfiguration.getLongPressTimeout().toLong()

    private val wheelActionsQueue = LinkedList<GestureDescription>()
    private var isWheelActionsPolling = false
    private var fakeEditTextForTextStateCalculation: EditText? = null

    private var lastX = 0
    private var lastY = 0

    private val volumeController: VolumeController by lazy { VolumeController(applicationContext.getSystemService(AUDIO_SERVICE) as AudioManager) }

    // Pointer events arrive on native threads. Serialize the delayed actions
    // with those events and unbind, without queuing every mouse move on the UI.
    private fun postInput(delay: Long, action: (Runnable) -> Unit): Runnable {
        val generation = inputGeneration
        val task = object : Runnable {
            override fun run() {
                synchronized(this@InputService) {
                    if (ctx === this@InputService && generation == inputGeneration) action(this)
                }
            }
        }
        inputHandler.postDelayed(task, delay)
        return task
    }

    private fun cancelLongPress() {
        longPressTask?.let { inputHandler.removeCallbacks(it) }
        longPressTask = null
    }

    /**
     * Handles a remote mouse event on the gesture path. [mask] is the
     * button/phase mask of the mouse protocol ([MOUSE_TYPE_WHEEL] ticks carry
     * the scroll delta in [_y] instead of a position), x/y the screen-space
     * position. Requires API 24 for the gesture APIs.
     */
    @RequiresApi(Build.VERSION_CODES.N)
    @Synchronized
    fun onMouseInput(mask: Int, _x: Int, _y: Int) {
        if (ctx !== this || !MainService.isReady) return
        // Older devices still support Back, Home and Recents.
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.N &&
            mask != BACK_UP && mask != WHEEL_BUTTON_DOWN && mask != WHEEL_BUTTON_UP
        ) return
        val x = max(0, _x)
        val y = max(0, _y)

        if (mask == 0 || mask == LEFT_MOVE) {
            val oldX = mouseX
            val oldY = mouseY
            mouseX = x * SCREEN_INFO.scale
            mouseY = y * SCREEN_INFO.scale
            if (longPressTask != null) {
                val delta = abs(oldX - mouseX) + abs(oldY - mouseY)
                if (delta > 8) {
                    cancelLongPress()
                }
            }
        }

        // left button down, was up
        if (mask == LEFT_DOWN) {
            cancelLongPress()
            longPressTask = postInput(longPressDuration) { task ->
                if (longPressTask === task) {
                    longPressTask = null
                    continueGesture(mouseX, mouseY)
                }
            }

            leftIsDown = true
            startGesture(mouseX, mouseY)
            return
        }

        // left down, was down
        if (leftIsDown) {
            continueGesture(mouseX, mouseY)
        }

        // left up, was down
        if (mask == LEFT_UP) {
            if (leftIsDown) {
                leftIsDown = false
                cancelLongPress()
                endGesture(mouseX, mouseY)
                return
            }
        }

        if (mask == RIGHT_UP) {
            longPress(mouseX, mouseY)
            return
        }

        if (mask == BACK_UP) {
            performGlobalAction(GLOBAL_ACTION_BACK)
            return
        }

        // long WHEEL_BUTTON_DOWN -> GLOBAL_ACTION_RECENTS
        if (mask == WHEEL_BUTTON_DOWN) {
            recentActionTask?.let { inputHandler.removeCallbacks(it) }
            recentActionTask = postInput(LONG_TAP_DELAY) { task ->
                if (recentActionTask === task) {
                    recentActionTask = null
                    performGlobalAction(GLOBAL_ACTION_RECENTS)
                }
            }
        }

        // wheel button up
        if (mask == WHEEL_BUTTON_UP) {
            recentActionTask?.let {
                inputHandler.removeCallbacks(it)
                recentActionTask = null
                performGlobalAction(GLOBAL_ACTION_HOME)
            }
            return
        }

        // The controller sends a wheel tick as a MouseEvent with the type bits
        // MOUSE_TYPE_WHEEL (src/common.rs) and the scroll delta in _y
        // (y < 0 = wheel down); the WHEEL_DOWN/WHEEL_UP masks below are legacy
        // values that current controllers never send. Gated to API 24+ like
        // the rest of the gesture path - below that, legacy devices take the
        // Shizuku backend or a no-op, not this class.
        if (mask == MOUSE_TYPE_WHEEL && Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            // A horizontal tick (the controller sends y = 0 when the
            // horizontal delta dominates) or a delta truncated to zero is not
            // a vertical swipe.
            if (_y == 0) {
                return
            }
            if (mouseY < MOUSE_WHEEL_STEP) {
                return
            }
            val path = Path()
            path.moveTo(mouseX.toFloat(), mouseY.toFloat())
            val deltaY = if (_y < 0) -MOUSE_WHEEL_STEP else MOUSE_WHEEL_STEP
            path.lineTo(mouseX.toFloat(), (mouseY + deltaY).toFloat())
            val stroke = GestureDescription.StrokeDescription(
                path,
                0,
                WHEEL_DURATION
            )
            val builder = GestureDescription.Builder()
            builder.addStroke(stroke)
            wheelActionsQueue.offer(builder.build())
            consumeWheelActions()
            return
        }

        if (mask == WHEEL_DOWN) {
            if (mouseY < WHEEL_STEP) {
                return
            }
            val path = Path()
            path.moveTo(mouseX.toFloat(), mouseY.toFloat())
            path.lineTo(mouseX.toFloat(), (mouseY - WHEEL_STEP).toFloat())
            val stroke = GestureDescription.StrokeDescription(
                path,
                0,
                WHEEL_DURATION
            )
            val builder = GestureDescription.Builder()
            builder.addStroke(stroke)
            wheelActionsQueue.offer(builder.build())
            consumeWheelActions()

        }

        if (mask == WHEEL_UP) {
            if (mouseY < WHEEL_STEP) {
                return
            }
            val path = Path()
            path.moveTo(mouseX.toFloat(), mouseY.toFloat())
            path.lineTo(mouseX.toFloat(), (mouseY + WHEEL_STEP).toFloat())
            val stroke = GestureDescription.StrokeDescription(
                path,
                0,
                WHEEL_DURATION
            )
            val builder = GestureDescription.Builder()
            builder.addStroke(stroke)
            wheelActionsQueue.offer(builder.build())
            consumeWheelActions()
        }
    }

    @RequiresApi(Build.VERSION_CODES.N)
    @Synchronized
    fun onTouchInput(mask: Int, _x: Int, _y: Int) {
        if (ctx !== this || !MainService.isReady || Build.VERSION.SDK_INT < Build.VERSION_CODES.N) return
        when (mask) {
            TOUCH_PAN_UPDATE -> {
                mouseX -= _x * SCREEN_INFO.scale
                mouseY -= _y * SCREEN_INFO.scale
                mouseX = max(0, mouseX);
                mouseY = max(0, mouseY);
                continueGesture(mouseX, mouseY)
            }
            TOUCH_PAN_START -> {
                mouseX = max(0, _x) * SCREEN_INFO.scale
                mouseY = max(0, _y) * SCREEN_INFO.scale
                startGesture(mouseX, mouseY)
            }
            TOUCH_PAN_END -> {
                endGesture(mouseX, mouseY)
                mouseX = max(0, _x) * SCREEN_INFO.scale
                mouseY = max(0, _y) * SCREEN_INFO.scale
            }
            else -> {}
        }
    }

    @RequiresApi(Build.VERSION_CODES.N)
    private fun consumeWheelActions() {
        if (isWheelActionsPolling) {
            return
        } else {
            isWheelActionsPolling = true
        }
        wheelActionsQueue.poll()?.let {
            dispatchGesture(it, null, null)
            postInput(WHEEL_DURATION + 10) {
                isWheelActionsPolling = false
                consumeWheelActions()
            }
        } ?: let {
            isWheelActionsPolling = false
            return
        }
    }

    @RequiresApi(Build.VERSION_CODES.N)
    private fun performClick(x: Int, y: Int, duration: Long) {
        val path = Path()
        path.moveTo(x.toFloat(), y.toFloat())
        try {
            val longPressStroke = GestureDescription.StrokeDescription(path, 0, duration)
            val builder = GestureDescription.Builder()
            builder.addStroke(longPressStroke)
            dispatchGesture(builder.build(), null, null)
        } catch (e: Exception) {
            Log.e(logTag, "performClick, error:$e")
        }
    }

    @RequiresApi(Build.VERSION_CODES.N)
    private fun longPress(x: Int, y: Int) {
        performClick(x, y, longPressDuration)
    }

    private fun startGesture(x: Int, y: Int) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            touchPath.reset()
        } else {
            touchPath = Path()
        }
        touchPath.moveTo(x.toFloat(), y.toFloat())
        lastTouchGestureStartTime = System.currentTimeMillis()
        lastX = x
        lastY = y
    }

    @RequiresApi(Build.VERSION_CODES.N)
    private fun doDispatchGesture(x: Int, y: Int, willContinue: Boolean) {
        touchPath.lineTo(x.toFloat(), y.toFloat())
        var duration = System.currentTimeMillis() - lastTouchGestureStartTime
        if (duration <= 0) {
            duration = 1
        }
        try {
            if (stroke == null) {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    stroke = GestureDescription.StrokeDescription(
                        touchPath,
                        0,
                        duration,
                        willContinue
                    )
                } else {
                    stroke = GestureDescription.StrokeDescription(
                        touchPath,
                        0,
                        duration
                    )
                }
            } else {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    stroke = stroke?.continueStroke(touchPath, 0, duration, willContinue)
                } else {
                    stroke = null
                    stroke = GestureDescription.StrokeDescription(
                        touchPath,
                        0,
                        duration
                    )
                }
            }
            stroke?.let {
                val builder = GestureDescription.Builder()
                builder.addStroke(it)
                dispatchGesture(builder.build(), null, null)
            }
        } catch (e: Exception) {
            Log.e(logTag, "doDispatchGesture, willContinue:$willContinue, error:$e")
        }
    }

    @RequiresApi(Build.VERSION_CODES.N)
    private fun continueGesture(x: Int, y: Int) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            doDispatchGesture(x, y, true)
            touchPath.reset()
            touchPath.moveTo(x.toFloat(), y.toFloat())
            lastTouchGestureStartTime = System.currentTimeMillis()
            lastX = x
            lastY = y
        } else {
            touchPath.lineTo(x.toFloat(), y.toFloat())
        }
    }

    @RequiresApi(Build.VERSION_CODES.N)
    private fun endGestureBelowO(x: Int, y: Int) {
        try {
            touchPath.lineTo(x.toFloat(), y.toFloat())
            var duration = System.currentTimeMillis() - lastTouchGestureStartTime
            if (duration <= 0) {
                duration = 1
            }
            val stroke = GestureDescription.StrokeDescription(
                touchPath,
                0,
                duration
            )
            val builder = GestureDescription.Builder()
            builder.addStroke(stroke)
            dispatchGesture(builder.build(), null, null)
        } catch (e: Exception) {
            Log.e(logTag, "endGesture error:$e")
        }
    }

    @RequiresApi(Build.VERSION_CODES.N)
    private fun endGesture(x: Int, y: Int) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            doDispatchGesture(x, y, false)
            touchPath.reset()
            stroke = null
        } else {
            endGestureBelowO(x, y)
        }
    }

    @RequiresApi(Build.VERSION_CODES.N)
    fun onKeyEvent(data: ByteArray) {
        val generation = inputGeneration
        if (ctx !== this || !MainService.isReady) return
        val key = KeyEvent.parseFrom(data)
        val text = when {
            key.hasSeq() -> key.getSeq()
            key.getMode() == KeyboardMode.Legacy && key.hasChr() &&
                !KeyEventConverter.hasShortcut(key) -> {
                if (!key.getDown() && !key.getPress()) return
                RemoteTextEdit.character(key.getChr()) ?: return
            }
            else -> null
        }
        val event = if (text == null) KeyEventConverter.toAndroidKeyEvent(key) else null
        val up = if (event != null && RemoteTextEdit.needsUp(key.getPress(), text)) {
            KeyEventAndroid.changeAction(event, KeyEventAndroid.ACTION_UP)
        } else null
        // Volume acts on down and power on up, even for a single click message.
        if (event != null && (tryHandleVolumeKeyEvent(event) || tryHandlePowerKeyEvent(up ?: event))) return

        if (Build.VERSION.SDK_INT >= 33) {
            val connection = getInputMethod()?.getCurrentInputConnection() ?: return
            if (text != null) {
                connection.commitText(text, 1, null)
            } else if (event != null) {
                connection.sendKeyEvent(event)
                if (up != null) connection.sendKeyEvent(up)
            }
            return
        }

        inputHandler.post {
            if (ctx !== this || generation != inputGeneration) return@post
            val nodes = possibleAccessibiltyNodes()
            try {
                for (node in nodes) {
                    if (generation != inputGeneration) break
                    if (!trySendKeyEvent(event, node, text)) continue
                    if (up != null) trySendKeyEvent(up, node, null)
                    break
                }
            } finally {
                for (node in nodes) node.recycle()
            }
        }
    }

    private fun tryHandleVolumeKeyEvent(event: KeyEventAndroid): Boolean {
        when (event.keyCode) {
            KeyEventAndroid.KEYCODE_VOLUME_UP -> {
                if (event.action == KeyEventAndroid.ACTION_DOWN) {
                    volumeController.raiseVolume(null, true, AudioManager.STREAM_SYSTEM)
                }
                return true
            }
            KeyEventAndroid.KEYCODE_VOLUME_DOWN -> {
                if (event.action == KeyEventAndroid.ACTION_DOWN) {
                    volumeController.lowerVolume(null, true, AudioManager.STREAM_SYSTEM)
                }
                return true
            }
            KeyEventAndroid.KEYCODE_VOLUME_MUTE -> {
                if (event.action == KeyEventAndroid.ACTION_DOWN) {
                    volumeController.toggleMute(true, AudioManager.STREAM_SYSTEM)
                }
                return true
            }
            else -> {
                return false
            }
        }
    }

    private fun tryHandlePowerKeyEvent(event: KeyEventAndroid): Boolean {
        if (event.keyCode == KeyEventAndroid.KEYCODE_POWER) {
            // Perform power dialog action when action is up
            if (event.action == KeyEventAndroid.ACTION_UP) {
                performGlobalAction(GLOBAL_ACTION_POWER_DIALOG);
            }
            return true
        }
        return false
    }

    private fun insertAccessibilityNode(list: LinkedList<AccessibilityNodeInfo>, node: AccessibilityNodeInfo) {
        if (!list.contains(node)) list.add(node)
    }

    private fun findChildNode(node: AccessibilityNodeInfo?): AccessibilityNodeInfo? {
        if (node == null) {
            return null
        }
        if (node.isEditable() && node.isFocusable()) {
            return node
        }
        val childCount = node.getChildCount()
        for (i in 0 until childCount) {
            val child = node.getChild(i)
            if (child != null) {
                if (child.isEditable() && child.isFocusable()) {
                    return child
                }
                if (Build.VERSION.SDK_INT < 33) {
                    child.recycle()
                }
            }
        }
        for (i in 0 until childCount) {
            val child = node.getChild(i)
            if (child != null) {
                val result = findChildNode(child)
                if (Build.VERSION.SDK_INT < 33) {
                    if (child != result) {
                        child.recycle()
                    }
                }
                if (result != null) {
                    return result
                }
            }
        }
        return null
    }

    private fun possibleAccessibiltyNodes(): LinkedList<AccessibilityNodeInfo> {
        val linkedList = LinkedList<AccessibilityNodeInfo>()
        val latestList = LinkedList<AccessibilityNodeInfo>()

        val focusInput = findFocus(AccessibilityNodeInfo.FOCUS_INPUT)
        val focusAccessibilityInput = findFocus(AccessibilityNodeInfo.FOCUS_ACCESSIBILITY)

        val rootInActiveWindow = getRootInActiveWindow()


        if (focusInput != null) {
            if (focusInput.isFocusable() && focusInput.isEditable()) {
                insertAccessibilityNode(linkedList, focusInput)
            } else {
                insertAccessibilityNode(latestList, focusInput)
            }
        }

        if (focusAccessibilityInput != null) {
            if (focusAccessibilityInput.isFocusable() && focusAccessibilityInput.isEditable()) {
                insertAccessibilityNode(linkedList, focusAccessibilityInput)
            } else {
                insertAccessibilityNode(latestList, focusAccessibilityInput)
            }
        }

        val childFromFocusInput = findChildNode(focusInput)

        if (childFromFocusInput != null) {
            insertAccessibilityNode(linkedList, childFromFocusInput)
        }

        val childFromFocusAccessibilityInput = findChildNode(focusAccessibilityInput)
        if (childFromFocusAccessibilityInput != null) {
            insertAccessibilityNode(linkedList, childFromFocusAccessibilityInput)
        }

        if (rootInActiveWindow != null) {
            insertAccessibilityNode(linkedList, rootInActiveWindow)
        }

        for (item in latestList) {
            insertAccessibilityNode(linkedList, item)
        }

        return linkedList
    }

    private fun trySendKeyEvent(
        event: KeyEventAndroid?, node: AccessibilityNodeInfo, text: String?
    ): Boolean {
        if (!node.refresh()) return false
        val before = RemoteTextEdit.read(
            node.text, Build.VERSION.SDK_INT >= 26 && node.isShowingHintText,
            node.textSelectionStart, node.textSelectionEnd
        )
        val after = if (text != null) {
            before.replace(text)
        } else {
            val editor = fakeEditTextForTextStateCalculation ?: return false
            if (event == null) return false
            try {
                editor.setText(before.text)
                editor.setSelection(before.start, before.end)
                // TextView needs a layout to handle navigation and editing keys.
                val rect = Rect()
                node.getBoundsInScreen(rect)
                editor.layout(rect.left, rect.top, rect.right, rect.bottom)
                editor.onPreDraw()
                if (event.action == KeyEventAndroid.ACTION_DOWN) {
                    editor.onKeyDown(event.keyCode, event)
                } else {
                    editor.onKeyUp(event.keyCode, event)
                }
                RemoteTextEdit.read(editor.text, false, editor.selectionStart, editor.selectionEnd)
            } finally {
                editor.setText(null)
            }
        }
        val changed = after.text != before.text
        if (changed) {
            val args = Bundle()
            args.putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, after.text)
            if (!node.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args)) return false
        } else if (before.start == after.start && before.end == after.end) {
            return node.isEditable
        }
        val args = Bundle()
        args.putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_START_INT, after.start)
        args.putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_END_INT, after.end)
        // A widget may accept the edit without supporting cursor updates. Never
        // repeat a committed edit on another accessibility node.
        val selected = node.performAction(AccessibilityNodeInfo.ACTION_SET_SELECTION, args)
        return changed || selected
    }


    override fun onAccessibilityEvent(event: AccessibilityEvent) {
    }

    override fun onServiceConnected() {
        super.onServiceConnected()
        val info = AccessibilityServiceInfo()
        if (Build.VERSION.SDK_INT >= 33) {
            info.flags = FLAG_INPUT_METHOD_EDITOR or FLAG_RETRIEVE_INTERACTIVE_WINDOWS
        } else {
            info.flags = FLAG_RETRIEVE_INTERACTIVE_WINDOWS
        }
        setServiceInfo(info)
        fakeEditTextForTextStateCalculation = EditText(this)
        // Size here doesn't matter, we won't show this view.
        fakeEditTextForTextStateCalculation?.layoutParams = LayoutParams(100, 100)
        fakeEditTextForTextStateCalculation?.onPreDraw()
        ctx = this
        notifyInputState()
        Log.d(logTag, "onServiceConnected!")
    }

    // The accessibility service outlives a desktop session. A task may already
    // have left the main queue and be waiting for this lock when we disconnect.
    @Synchronized
    internal fun cancelPendingInput() {
        inputGeneration++
        inputHandler.removeCallbacksAndMessages(null)
        longPressTask = null
        recentActionTask = null
        wheelActionsQueue.clear()
        isWheelActionsPolling = false
        leftIsDown = false
        mouseX = 0
        mouseY = 0
        stroke = null
        touchPath.reset()
    }

    private fun releaseInput() {
        synchronized(this) {
            cancelPendingInput()
            fakeEditTextForTextStateCalculation = null
            if (ctx !== this) return
            ctx = null
        }
        notifyInputState()
    }

    override fun onDestroy() {
        releaseInput()
        super.onDestroy()
    }

    override fun onUnbind(intent: Intent?): Boolean {
        releaseInput()
        return super.onUnbind(intent)
    }

    override fun onInterrupt() {}
}
