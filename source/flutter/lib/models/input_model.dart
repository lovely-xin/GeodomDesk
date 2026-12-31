import 'dart:async';
import 'dart:convert';
import 'dart:math';
import 'package:flutter/foundation.dart';
import 'dart:ui' as ui;

import 'package:desktop_multi_window/desktop_multi_window.dart';
import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_hbb/main.dart';
import 'package:flutter_hbb/utils/multi_window_manager.dart';
import 'package:get/get.dart';

import '../../models/model.dart';
import '../../models/platform_model.dart';
import '../../models/shortcut_model.dart';
import '../../models/state_model.dart';
import '../common/widgets/keyboard_shortcuts/shortcut_utils.dart';
import 'input_modifier_utils.dart';
import 'local_flutter_shortcuts.dart';
import 'relative_mouse_model.dart';
import '../common.dart';
import '../consts.dart';

/// Mouse button enum.
enum MouseButtons { left, right, wheel, back, forward }

const _kMouseEventDown = 'mousedown';
const _kMouseEventUp = 'mouseup';
const _kMouseEventMove = 'mousemove';

class CanvasCoords {
  double x = 0;
  double y = 0;
  double scale = 1.0;
  double? frameRatio;
  Offset? inset;
  double scrollX = 0;
  double scrollY = 0;
  ScrollStyle scrollStyle = ScrollStyle.scrollauto;
  Size size = Size.zero;

  CanvasCoords();

  // The painted origin in viewport units. A scroll fraction is relative to
  // the full image, not the length of the scrollbar track.
  Offset imageOrigin(Rect rect) {
    if (scrollStyle == ScrollStyle.scrollauto) return Offset(x, y);
    final width = rect.width * scale;
    final height = rect.height * scale;
    return Offset(
      width <= size.width ? (size.width - width) / 2 : -width * scrollX,
      height <= size.height ? (size.height - height) / 2 : -height * scrollY,
    );
  }

  Map<String, dynamic> toJson() {
    return {
      'x': x,
      'y': y,
      'scale': scale,
      'scrollX': scrollX,
      'scrollY': scrollY,
      if (frameRatio != null) 'ratio': frameRatio,
      if (inset != null) 'left': inset!.dx,
      if (inset != null) 'top': inset!.dy,
      'scrollStyle': scrollStyle.toJson(),
      'size': {
        'w': size.width,
        'h': size.height,
      }
    };
  }

  static CanvasCoords fromJson(Map<String, dynamic> json) {
    final model = CanvasCoords();
    model.x = json['x'];
    model.y = json['y'];
    model.scale = json['scale'];
    model.frameRatio = (json['ratio'] as num?)?.toDouble();
    if (json['left'] != null && json['top'] != null) {
      model.inset = Offset((json['left'] as num).toDouble(),
          (json['top'] as num).toDouble());
    }
    model.scrollX = json['scrollX'];
    model.scrollY = json['scrollY'];
    model.scrollStyle =
        ScrollStyle.fromJson(json['scrollStyle'], ScrollStyle.scrollauto);
    model.size = Size(json['size']['w'], json['size']['h']);
    return model;
  }

  static CanvasCoords forWindow(CanvasModel model) =>
      fromCanvasModel(model)
        ..frameRatio = isWindows ? model.devicePixelRatio : 1.0
        ..inset = Offset(CanvasModel.leftToEdge, CanvasModel.topToEdge);

  static CanvasCoords fromCanvasModel(CanvasModel model) {
    final coords = CanvasCoords();
    coords.x = model.x;
    coords.y = model.y;
    coords.scale = model.scale;
    coords.scrollStyle = model.scrollStyle;
    coords.size = model.size;
    if (coords.scrollStyle != ScrollStyle.scrollauto) {
      if (model.imageOverflow.value) {
        coords.scrollX = _scrollFraction(model.scrollHorizontal, model.scrollX);
        coords.scrollY = _scrollFraction(model.scrollVertical, model.scrollY);
      } else {
        // ImagePaint uses the pixel-aligned canvas origin when the image fits.
        coords.scrollStyle = ScrollStyle.scrollauto;
      }
    }
    return coords;
  }

  // Display refresh resets the cached fractions before the delayed layout
  // check. A mounted scroll view still paints at its current offset.
  static double _scrollFraction(ScrollController controller, double fallback) {
    if (controller.positions.length != 1) return fallback;
    final position = controller.position;
    if (!position.hasPixels ||
        !position.hasContentDimensions ||
        !position.hasViewportDimension) {
      return fallback;
    }
    final length = position.viewportDimension + position.maxScrollExtent;
    return length > 0 && length.isFinite && position.pixels.isFinite
        ? position.pixels / length
        : fallback;
  }
}

class RemoteWindowCoords {
  RemoteWindowCoords(
      this.peerId, this.windowRect, this.canvas, this.remoteRect);
  final String peerId;
  final Rect windowRect;
  final CanvasCoords canvas;
  final Rect remoteRect;
  Offset relativeOffset = Offset.zero;

  // Frame offsets on Windows are physical pixels. The destination may have
  // its own scale, border or tab bar (for example, a fullscreen monitor).
  Offset canvasPoint(Offset windowPoint, double sourceRatio, Offset sourceInset) {
    final relative = windowPoint * sourceRatio - relativeOffset;
    return relative / (canvas.frameRatio ?? sourceRatio) -
        (canvas.inset ?? sourceInset);
  }

  // Same inverse transform as CursorModel._getNewPos, without changing
  // the cursor or notifying listeners in the other window.
  Offset toRemote(Offset point) =>
      remoteRect.topLeft + (point - canvas.imageOrigin(remoteRect)) / canvas.scale;

  Offset? visibleRemotePoint(Offset point) {
    if (!canvas.scale.isFinite || canvas.scale <= 0 ||
        !(Offset.zero & canvas.size).contains(point)) return null;
    final remote = toRemote(point);
    return remoteRect.contains(remote) ? remote : null;
  }

  Map<String, dynamic> toJson() {
    return {
      'canvas': canvas.toJson(),
      'peerId': peerId,
      'windowRect': rectToJson(windowRect),
      'remoteRect': rectToJson(remoteRect),
    };
  }

  static Map<String, dynamic> rectToJson(Rect r) {
    return {
      'l': r.left,
      't': r.top,
      'w': r.width,
      'h': r.height,
    };
  }

  static Rect rectFromJson(Map<String, dynamic> json) {
    return Rect.fromLTWH(
      json['l'],
      json['t'],
      json['w'],
      json['h'],
    );
  }

  RemoteWindowCoords.fromJson(Map<String, dynamic> json)
      : peerId = json['peerId'] ?? '',
        windowRect = rectFromJson(json['windowRect']),
        canvas = CanvasCoords.fromJson(json['canvas']),
        remoteRect = rectFromJson(json['remoteRect']);
}

/// A snapshot belongs only to the drag that requested it. A peer can have
/// several display windows, and other peers can be open at the same time.
class RemoteDragWindows {
  Rect? _frame;
  List<RemoteWindowCoords> _windows = const [];
  int _generation = 0;

  void clear() {
    _generation++;
    _frame = null;
    _windows = const [];
  }

  @protected
  Future<List<RemoteWindowCoords>> readWindows() =>
      rustDeskWinManager.getOtherRemoteWindowCoordsFromMain();

  @protected
  Future<Rect> readFrame() =>
      WindowController.fromWindowId(kWindowId!).getFrame();

  Future<void> refresh(String peerId) async {
    clear();
    if (peerId.isEmpty) return;
    final generation = _generation;
    try {
      final others = await readWindows();
      if (generation != _generation) return;
      final matches = others
          .where((w) =>
              w.peerId == peerId &&
              w.canvas.scale.isFinite &&
              w.canvas.scale > 0 &&
              (w.canvas.frameRatio ?? 1).isFinite &&
              (w.canvas.frameRatio ?? 1) > 0 &&
              !w.remoteRect.isEmpty)
          .toList(growable: false);
      if (matches.isEmpty) return;
      final frame = await readFrame();
      if (generation != _generation) return;
      for (final w in matches) {
        w.relativeOffset = w.windowRect.topLeft - frame.topLeft;
      }
      _frame = frame;
      _windows = matches;
    } catch (e) {
      // A sibling may close between enumerating windows and getting its frame.
      if (generation == _generation) {
        debugPrint('Display window coordinates unavailable: $e');
      }
    }
  }

  RemoteWindowCoords? at(double x, double y, double ratio) {
    final frame = _frame;
    if (frame == null ||
        InputModel.windowContainsPoint(frame, Offset(x, y), ratio)) {
      return null;
    }
    x *= ratio;
    y *= ratio;
    for (final w in _windows) {
      final dx = x - w.relativeOffset.dx;
      final dy = y - w.relativeOffset.dy;
      if (dx >= 0 && dy >= 0 &&
          dx < w.windowRect.width && dy < w.windowRect.height) {
        return w;
      }
    }
    return null;
  }
}

extension ToString on MouseButtons {
  String get value {
    switch (this) {
      case MouseButtons.left:
        return 'left';
      case MouseButtons.right:
        return 'right';
      case MouseButtons.wheel:
        return 'wheel';
      case MouseButtons.back:
        return 'back';
      case MouseButtons.forward:
        return 'forward';
    }
  }
}

class PointerEventToRust {
  final String kind;
  final String type;
  final dynamic value;

  PointerEventToRust(this.kind, this.type, this.value);

  Map<String, dynamic> toJson() {
    return {
      'k': kind,
      'v': {
        't': type,
        'v': value,
      }
    };
  }
}

class ToReleaseRawKeys {
  RawKeyEvent? lastLShiftKeyEvent;
  RawKeyEvent? lastRShiftKeyEvent;
  RawKeyEvent? lastLCtrlKeyEvent;
  RawKeyEvent? lastRCtrlKeyEvent;
  RawKeyEvent? lastLAltKeyEvent;
  RawKeyEvent? lastRAltKeyEvent;
  RawKeyEvent? lastLCommandKeyEvent;
  RawKeyEvent? lastRCommandKeyEvent;
  RawKeyEvent? lastSuperKeyEvent;

  reset() {
    lastLShiftKeyEvent = null;
    lastRShiftKeyEvent = null;
    lastLCtrlKeyEvent = null;
    lastRCtrlKeyEvent = null;
    lastLAltKeyEvent = null;
    lastRAltKeyEvent = null;
    lastLCommandKeyEvent = null;
    lastRCommandKeyEvent = null;
    lastSuperKeyEvent = null;
  }

  updateKeyDown(LogicalKeyboardKey logicKey, RawKeyDownEvent e) {
    if (e.isAltPressed) {
      if (logicKey == LogicalKeyboardKey.altLeft) {
        lastLAltKeyEvent = e;
      } else if (logicKey == LogicalKeyboardKey.altRight) {
        lastRAltKeyEvent = e;
      }
    } else if (e.isControlPressed) {
      if (logicKey == LogicalKeyboardKey.controlLeft) {
        lastLCtrlKeyEvent = e;
      } else if (logicKey == LogicalKeyboardKey.controlRight) {
        lastRCtrlKeyEvent = e;
      }
    } else if (e.isShiftPressed) {
      if (logicKey == LogicalKeyboardKey.shiftLeft) {
        lastLShiftKeyEvent = e;
      } else if (logicKey == LogicalKeyboardKey.shiftRight) {
        lastRShiftKeyEvent = e;
      }
    } else if (e.isMetaPressed) {
      if (logicKey == LogicalKeyboardKey.metaLeft) {
        lastLCommandKeyEvent = e;
      } else if (logicKey == LogicalKeyboardKey.metaRight) {
        lastRCommandKeyEvent = e;
      } else if (logicKey == LogicalKeyboardKey.superKey) {
        lastSuperKeyEvent = e;
      }
    }
  }

  updateKeyUp(LogicalKeyboardKey logicKey, RawKeyUpEvent e) {
    if (e.isAltPressed) {
      if (logicKey == LogicalKeyboardKey.altLeft) {
        lastLAltKeyEvent = null;
      } else if (logicKey == LogicalKeyboardKey.altRight) {
        lastRAltKeyEvent = null;
      }
    } else if (e.isControlPressed) {
      if (logicKey == LogicalKeyboardKey.controlLeft) {
        lastLCtrlKeyEvent = null;
      } else if (logicKey == LogicalKeyboardKey.controlRight) {
        lastRCtrlKeyEvent = null;
      }
    } else if (e.isShiftPressed) {
      if (logicKey == LogicalKeyboardKey.shiftLeft) {
        lastLShiftKeyEvent = null;
      } else if (logicKey == LogicalKeyboardKey.shiftRight) {
        lastRShiftKeyEvent = null;
      }
    } else if (e.isMetaPressed) {
      if (logicKey == LogicalKeyboardKey.metaLeft) {
        lastLCommandKeyEvent = null;
      } else if (logicKey == LogicalKeyboardKey.metaRight) {
        lastRCommandKeyEvent = null;
      } else if (logicKey == LogicalKeyboardKey.superKey) {
        lastSuperKeyEvent = null;
      }
    }
  }

  release(KeyEventResult Function(RawKeyEvent e) handleRawKeyEvent) {
    for (final key in [
      lastLShiftKeyEvent,
      lastRShiftKeyEvent,
      lastLCtrlKeyEvent,
      lastRCtrlKeyEvent,
      lastLAltKeyEvent,
      lastRAltKeyEvent,
      lastLCommandKeyEvent,
      lastRCommandKeyEvent,
      lastSuperKeyEvent,
    ]) {
      if (key != null) {
        handleRawKeyEvent(RawKeyUpEvent(
          data: key.data,
          character: key.character,
        ));
      }
    }
  }
}

class ToReleaseKeys {
  KeyEvent? lastLShiftKeyEvent;
  KeyEvent? lastRShiftKeyEvent;
  KeyEvent? lastLCtrlKeyEvent;
  KeyEvent? lastRCtrlKeyEvent;
  KeyEvent? lastLAltKeyEvent;
  KeyEvent? lastRAltKeyEvent;
  KeyEvent? lastLCommandKeyEvent;
  KeyEvent? lastRCommandKeyEvent;
  KeyEvent? lastSuperKeyEvent;

  reset() {
    lastLShiftKeyEvent = null;
    lastRShiftKeyEvent = null;
    lastLCtrlKeyEvent = null;
    lastRCtrlKeyEvent = null;
    lastLAltKeyEvent = null;
    lastRAltKeyEvent = null;
    lastLCommandKeyEvent = null;
    lastRCommandKeyEvent = null;
    lastSuperKeyEvent = null;
  }

  release(KeyEventResult Function(KeyEvent e) handleKeyEvent) {
    for (final key in [
      lastLShiftKeyEvent,
      lastRShiftKeyEvent,
      lastLCtrlKeyEvent,
      lastRCtrlKeyEvent,
      lastLAltKeyEvent,
      lastRAltKeyEvent,
      lastLCommandKeyEvent,
      lastRCommandKeyEvent,
      lastSuperKeyEvent,
    ]) {
      if (key != null) {
        handleKeyEvent(key);
      }
    }
  }
}

/// A touch may end while its initial cursor movement is still pending.
/// Only the owner that actually pressed can release the button.
class TouchDrag {
  TouchDrag._(this._input);
  final InputModel _input;
  bool _pressed = false;

  bool get active => identical(_input._touchDrag, this);
  bool get pressed => active && _pressed;

  void press() {
    if (!active || _pressed || !_input.canControlPointer) return;
    _input._enqueueMouse({'type': 'down', 'buttons': MouseButtons.left.value});
    _pressed = true;
  }

  void end() {
    if (!active) return;
    _input._touchDrag = null;
    if (_pressed) {
      _input._enqueueMouse({'type': 'up', 'buttons': MouseButtons.left.value});
    }
  }
}

class InputModel {
  // Side mouse button support for Linux.
  // Flutter's Linux embedder drops X11 button 8/9 events, so we capture them
  // natively via GDK and forward through the platform channel.
  static InputModel? _activeSideButtonModel;
  // Tracks per-button which model received a side button down event, so the
  // matching up event is routed there even if the pointer has left the view
  // or a different button was pressed in between.
  static final Map<MouseButtons, InputModel> _sideButtonDownModels = {};
  static bool _sideButtonChannelInitialized = false;

  /// Each Flutter engine (main window + sub-windows from desktop_multi_window)
  /// runs its own Dart isolate with its own statics. Called from initEnv()
  /// which runs per-engine, so each isolate registers its own handler tied
  /// to its own set of InputModels.
  static void initSideButtonChannel() {
    if (!isLinux) return;
    if (_sideButtonChannelInitialized) return;
    _sideButtonChannelInitialized = true;

    const channel = MethodChannel('org.rustdesk.rustdesk/side_buttons');
    channel.setMethodCallHandler((call) async {
      if (call.method == 'onSideMouseButton') {
        final args = call.arguments as Map<dynamic, dynamic>;
        final button = args['button'] as String;
        final type = args['type'] as String;
        final mb = button == 'back' ? MouseButtons.back : MouseButtons.forward;

        if (type == 'down') {
          final model = _activeSideButtonModel;
          if (model != null &&
              !(model.isViewOnly && !model.showMyCursor) &&
              model.keyboardPerm &&
              !model.isViewCamera) {
            _sideButtonDownModels[mb] = model;
            // Fire-and-forget to avoid blocking the platform channel handler.
            unawaited(model._sendMouseUnchecked(type, mb).catchError((Object e) {
              debugPrint('[InputModel] failed to send side button $type for $mb: $e');
            }));
          }
        } else {
          // Only route 'up' when we recorded the matching 'down';
          // dropping avoids sending unpaired 'up' to an unrelated session.
          // Use _sendMouseUnchecked to bypass permission checks so the
          // release always goes through even if permissions changed.
          final model = _sideButtonDownModels.remove(mb);
          if (model != null) {
            unawaited(model._sendMouseUnchecked(type, mb).catchError((Object e) {
              debugPrint('[InputModel] failed to send side button $type for $mb: $e');
            }));
          }
        }
      }
      return null;
    });
  }

  /// Clear any static references to this model (prevents stale routing).
  /// Releases any held side buttons on the peer so closing a session
  /// mid-press does not leave a stuck button.
  void disposeSideButtonTracking() {
    if (_activeSideButtonModel == this) _activeSideButtonModel = null;
    final held = _sideButtonDownModels.entries
        .where((e) => e.value == this)
        .map((e) => e.key)
        .toList();
    for (final mb in held) {
      _sideButtonDownModels.remove(mb);
      // Best-effort release; session may already be tearing down.
      unawaited(_sendMouseUnchecked('up', mb).catchError((Object e) {
        debugPrint('[InputModel] failed to release side button $mb: $e');
      }));
    }
  }

  final WeakReference<FFI> parent;
  String keyboardMode = '';

  // keyboard
  var shift = false;
  var ctrl = false;
  var alt = false;
  var command = false;

  final ToReleaseRawKeys toReleaseRawKeys = ToReleaseRawKeys();
  final ToReleaseKeys toReleaseKeys = ToReleaseKeys();
  late final _localFlutterShortcuts = LocalFlutterShortcutDispatcher(
    onTriggered: (action) {
      final ffi = parent.target;
      if (ffi != null && !ffi.closed) {
        ffi.shortcutModel.onTriggered(action);
      }
    },
  );

  // trackpad
  var _trackpadLastDelta = Offset.zero;
  int? _panZoomPointer;
  Offset? _androidPanStart;
  bool _trackpadScaling = false;
  Timer? _flingTimer;
  static const _flingPeriod = Duration(milliseconds: 30);
  final _trackpadAdjustPeerLinux = 0.06;
  // This is an experience value.
  final _trackpadAdjustMacToWin = 2.50;
  // Ignore directional locking for very small deltas on both axes (including
  // tiny single-axis movement) to avoid over-filtering near zero.
  static const double _trackpadAxisNoiseThreshold = 0.2;
  // Lock to dominant axis only when one axis is clearly stronger.
  // 1.6 means the dominant axis must be >= 60% larger than the other.
  static const double _trackpadAxisLockRatio = 1.6;
  int _trackpadSpeed = kDefaultTrackpadSpeed;
  double _trackpadSpeedInner = kDefaultTrackpadSpeed / 100.0;
  var _trackpadScrollUnsent = Offset.zero;

  // Mobile relative mouse delta accumulators (for slow/fine movements).
  double _mobileDeltaRemainderX = 0.0;
  double _mobileDeltaRemainderY = 0.0;

  var _lastScale = 1.0;

  Point? _lastMouseTarget;
  bool _pointerInsideImage = false;

  // mouse
  bool _usingMouse = false;
  int _lastButtons = 0;
  int _pressedMouseButtons = 0;
  int? _mousePointer;
  int _mouseDevice = 0;
  Offset lastMousePos = Offset.zero;
  int? _lastWheelTsUs;
  double _wheelRemainder = 0;
  (int, bool, bool, bool, bool, bool)? _wheelSource;

  // Wheel acceleration thresholds.
  static const int _wheelAccelFastThresholdUs = 40000; // 40ms
  static const int _wheelAccelMediumThresholdUs = 80000; // 80ms
  static const double _wheelBurstVelocityThreshold =
      0.002; // delta units per microsecond
  // Wheel burst acceleration (empirical tuning).
  // Applies only to fast, non-smooth bursts to preserve single-step scrolling.
  // Flutter uses microseconds for dt, so velocity is in delta/us.

  // Relative mouse mode (for games/3D apps).
  final relativeMouseMode = false.obs;
  late final RelativeMouseModel _relativeMouse;
  // Callback to cancel external throttle timer when relative mouse mode is disabled.
  VoidCallback? onRelativeMouseModeDisabled;
  // Disposer for the relativeMouseMode observer (to prevent memory leaks).
  Worker? _relativeMouseModeDisposer;

  bool _queryOtherWindowCoords = false;
  final _dragWindows = RemoteDragWindows();

  late final SessionID sessionId;

  // Local gate for clipboard-assisted input flows on mobile Wayland dialogs.
  // It should not block physical keyboard events.
  bool keyboardInputAllowed = true;

  bool get keyboardPerm => parent.target!.ffiModel.keyboard;
  String get id => parent.target?.id ?? '';
  String? get peerPlatform => parent.target?.ffiModel.pi.platform;
  String get peerVersion => parent.target?.ffiModel.pi.version ?? '';
  bool get isViewOnly => parent.target!.ffiModel.viewOnly;
  bool get showMyCursor => parent.target!.ffiModel.showMyCursor;
  double get devicePixelRatio => parent.target!.canvasModel.devicePixelRatio;
  bool get isViewCamera => parent.target!.connType == ConnType.viewCamera;
  int get trackpadSpeed => _trackpadSpeed;
  bool get useEdgeScroll =>
      parent.target!.canvasModel.scrollStyle == ScrollStyle.scrolledge;

  /// Check if the connected server supports relative mouse mode.
  bool get isRelativeMouseModeSupported => _relativeMouse.isSupported;

  InputModel(this.parent) {
    initSideButtonChannel();
    sessionId = parent.target!.sessionId;
    _relativeMouse = RelativeMouseModel(
      sessionId: sessionId,
      enabled: relativeMouseMode,
      keyboardPerm: () => canControlPointer,
      isViewCamera: () => isViewCamera,
      peerVersion: () => peerVersion,
      peerPlatform: () => peerPlatform,
      modify: (msg) => modify(msg),
      getPointerInsideImage: () => _pointerInsideImage,
      setPointerInsideImage: (inside) => _pointerInsideImage = inside,
    );
    _relativeMouse.onDisabled = () => onRelativeMouseModeDisabled?.call();

    // Sync relative mouse mode state to global state for UI components (e.g., tab bar hint).
    _relativeMouseModeDisposer = ever(relativeMouseMode, (bool value) {
      _cancelMouseGesture();
      final peerId = id;
      if (peerId.isNotEmpty) {
        stateGlobal.relativeMouseModeState[peerId] = value;
      }
    });
  }

  // https://github.com/flutter/flutter/issues/157241
  // Infer CapsLock state from the character output.
  // This is needed because Flutter's HardwareKeyboard.lockModesEnabled may report
  // incorrect CapsLock state on iOS.
  bool _getIosCapsFromCharacter(KeyEvent e) {
    if (!isIOS) return false;
    final ch = e.character;
    return _getIosCapsFromCharacterImpl(
        ch, HardwareKeyboard.instance.isShiftPressed);
  }

  // RawKeyEvent version of _getIosCapsFromCharacter.
  bool _getIosCapsFromRawCharacter(RawKeyEvent e) {
    if (!isIOS) return false;
    final ch = e.character;
    return _getIosCapsFromCharacterImpl(ch, e.isShiftPressed);
  }

  // Shared implementation for inferring CapsLock state from character.
  // Uses Unicode-aware case detection to support non-ASCII letters (e.g., ü/Ü, é/É).
  //
  // Limitations:
  // 1. This inference assumes the client and server use the same keyboard layout.
  //    If layouts differ (e.g., client uses EN, server uses DE), the character output
  //    may not match expectations. For example, ';' on EN layout maps to 'ö' on DE
  //    layout, making it impossible to correctly infer CapsLock state from the
  //    character alone.
  // 2. On iOS, CapsLock+Shift produces uppercase letters (unlike desktop where it
  //    produces lowercase). This method cannot handle that case correctly.
  bool _getIosCapsFromCharacterImpl(String? ch, bool shiftPressed) {
    if (ch == null || ch.length != 1) return false;
    // Use Dart's built-in Unicode-aware case detection
    final upper = ch.toUpperCase();
    final lower = ch.toLowerCase();
    final isUpper = upper == ch && lower != ch;
    final isLower = lower == ch && upper != ch;
    // Skip non-letter characters (e.g., numbers, symbols, CJK characters without case)
    if (!isUpper && !isLower) return false;
    return isUpper != shiftPressed;
  }

  int _buildLockModes(bool iosCapsLock) {
    const capslock = 1;
    const numlock = 2;
    const scrolllock = 3;
    int lockModes = 0;
    if (isIOS) {
      if (iosCapsLock) {
        lockModes |= (1 << capslock);
      }
      // Ignore "NumLock/ScrollLock" on iOS for now.
    } else {
      if (HardwareKeyboard.instance.lockModesEnabled
          .contains(KeyboardLockMode.capsLock)) {
        lockModes |= (1 << capslock);
      }
      if (HardwareKeyboard.instance.lockModesEnabled
          .contains(KeyboardLockMode.numLock)) {
        lockModes |= (1 << numlock);
      }
      if (HardwareKeyboard.instance.lockModesEnabled
          .contains(KeyboardLockMode.scrollLock)) {
        lockModes |= (1 << scrolllock);
      }
    }
    return lockModes;
  }

  // This function must be called after the peer info is received.
  // Because `sessionGetKeyboardMode` relies on the peer version.
  updateKeyboardMode() async {
    // * Currently mobile does not enable map mode
    if (isDesktop || isWebDesktop) {
      keyboardMode = await bind.sessionGetKeyboardMode(sessionId: sessionId) ??
          kKeyLegacyMode;
    }
  }

  /// Updates the trackpad speed based on the session value.
  ///
  /// The expected format of the retrieved value is a string that can be parsed into a double.
  /// If parsing fails or the value is out of bounds (less than `kMinTrackpadSpeed` or greater
  /// than `kMaxTrackpadSpeed`), the trackpad speed is reset to the default
  /// value (`kDefaultTrackpadSpeed`).
  ///
  /// Bounds:
  /// - Minimum: `kMinTrackpadSpeed`
  /// - Maximum: `kMaxTrackpadSpeed`
  /// - Default: `kDefaultTrackpadSpeed`
  Future<void> updateTrackpadSpeed() async {
    _trackpadSpeed =
        (await bind.sessionGetTrackpadSpeed(sessionId: sessionId) ??
            kDefaultTrackpadSpeed);
    if (_trackpadSpeed < kMinTrackpadSpeed ||
        _trackpadSpeed > kMaxTrackpadSpeed) {
      _trackpadSpeed = kDefaultTrackpadSpeed;
    }
    _trackpadSpeedInner = _trackpadSpeed / 100.0;
  }

  void handleKeyDownEventModifiers(KeyEvent e) {
    KeyUpEvent upEvent(e) => KeyUpEvent(
          physicalKey: e.physicalKey,
          logicalKey: e.logicalKey,
          timeStamp: e.timeStamp,
        );
    if (e.logicalKey == LogicalKeyboardKey.altLeft) {
      if (!alt) {
        alt = true;
      }
      toReleaseKeys.lastLAltKeyEvent = upEvent(e);
    } else if (e.logicalKey == LogicalKeyboardKey.altRight) {
      if (!alt) {
        alt = true;
      }
      toReleaseKeys.lastRAltKeyEvent = upEvent(e);
    } else if (e.logicalKey == LogicalKeyboardKey.controlLeft) {
      if (!ctrl) {
        ctrl = true;
      }
      toReleaseKeys.lastLCtrlKeyEvent = upEvent(e);
    } else if (e.logicalKey == LogicalKeyboardKey.controlRight) {
      if (!ctrl) {
        ctrl = true;
      }
      toReleaseKeys.lastRCtrlKeyEvent = upEvent(e);
    } else if (e.logicalKey == LogicalKeyboardKey.shiftLeft) {
      if (!shift) {
        shift = true;
      }
      toReleaseKeys.lastLShiftKeyEvent = upEvent(e);
    } else if (e.logicalKey == LogicalKeyboardKey.shiftRight) {
      if (!shift) {
        shift = true;
      }
      toReleaseKeys.lastRShiftKeyEvent = upEvent(e);
    } else if (e.logicalKey == LogicalKeyboardKey.metaLeft) {
      if (!command) {
        command = true;
      }
      toReleaseKeys.lastLCommandKeyEvent = upEvent(e);
    } else if (e.logicalKey == LogicalKeyboardKey.metaRight) {
      if (!command) {
        command = true;
      }
      toReleaseKeys.lastRCommandKeyEvent = upEvent(e);
    } else if (e.logicalKey == LogicalKeyboardKey.superKey) {
      if (!command) {
        command = true;
      }
      toReleaseKeys.lastSuperKeyEvent = upEvent(e);
    }
  }

  void handleKeyUpEventModifiers(KeyEvent e) {
    if (e.logicalKey == LogicalKeyboardKey.altLeft) {
      toReleaseKeys.lastLAltKeyEvent = null;
      alt = toReleaseKeys.lastRAltKeyEvent != null;
    } else if (e.logicalKey == LogicalKeyboardKey.altRight) {
      toReleaseKeys.lastRAltKeyEvent = null;
      alt = toReleaseKeys.lastLAltKeyEvent != null;
    } else if (e.logicalKey == LogicalKeyboardKey.controlLeft) {
      ctrl = false;
      toReleaseKeys.lastLCtrlKeyEvent = null;
    } else if (e.logicalKey == LogicalKeyboardKey.controlRight) {
      ctrl = false;
      toReleaseKeys.lastRCtrlKeyEvent = null;
    } else if (e.logicalKey == LogicalKeyboardKey.shiftLeft) {
      shift = false;
      toReleaseKeys.lastLShiftKeyEvent = null;
    } else if (e.logicalKey == LogicalKeyboardKey.shiftRight) {
      shift = false;
      toReleaseKeys.lastRShiftKeyEvent = null;
    } else if (e.logicalKey == LogicalKeyboardKey.metaLeft) {
      command = false;
      toReleaseKeys.lastLCommandKeyEvent = null;
    } else if (e.logicalKey == LogicalKeyboardKey.metaRight) {
      command = false;
      toReleaseKeys.lastRCommandKeyEvent = null;
    } else if (e.logicalKey == LogicalKeyboardKey.superKey) {
      command = false;
      toReleaseKeys.lastSuperKeyEvent = null;
    }
  }

  // Safe: this only re-dispatches synthesized Shift key-up events.
  // The key-up path clears the tracked Shift state so this does not loop.
  void _releaseTrackedShiftKeyEventIfNeeded() {
    final leftShift = toReleaseKeys.lastLShiftKeyEvent;
    final rightShift = toReleaseKeys.lastRShiftKeyEvent;
    if (leftShift != null) {
      handleKeyEvent(leftShift);
    }
    if (rightShift != null) {
      handleKeyEvent(rightShift);
    }
  }

  // Safe: this only re-dispatches synthesized Shift key-up events.
  // The raw key-up path clears the tracked Shift state so this does not loop.
  void _releaseTrackedRawShiftKeyEventIfNeeded() {
    final leftShift = toReleaseRawKeys.lastLShiftKeyEvent;
    final rightShift = toReleaseRawKeys.lastRShiftKeyEvent;
    if (leftShift != null) {
      handleRawKeyEvent(RawKeyUpEvent(
        data: leftShift.data,
        character: leftShift.character,
      ));
    }
    if (rightShift != null) {
      handleRawKeyEvent(RawKeyUpEvent(
        data: rightShift.data,
        character: rightShift.character,
      ));
    }
  }

  KeyEventResult handleRawKeyEvent(RawKeyEvent e) {
    if (_localFlutterShortcuts.tryDispatchRaw(e)) return KeyEventResult.handled;
    if (isViewOnly) {
      if (isWeb && !isInputSourceFlutter) return KeyEventResult.ignored;
      _tryDispatchRawFlutterShortcut(e, releaseModifiers: false);
      return KeyEventResult.handled;
    }
    if (isViewCamera) return KeyEventResult.handled;
    if (!isInputSourceFlutter) {
      if (isDesktop) {
        return KeyEventResult.handled;
      } else if (isWeb) {
        return KeyEventResult.ignored;
      }
    }
    _syncFlutterShortcutModifiersAfterViewOnly(e.physicalKey, raw: true);

    if (_relativeMouse.handleRawKeyEvent(e)) {
      return KeyEventResult.handled;
    }

    bool iosCapsLock = false;
    if (isIOS && e is RawKeyDownEvent) {
      iosCapsLock = _getIosCapsFromRawCharacter(e);
    }

    final key = e.logicalKey;
    if (e is RawKeyDownEvent) {
      if (!e.repeat) {
        if (e.isAltPressed && !alt) {
          alt = true;
        } else if (e.isControlPressed && !ctrl) {
          ctrl = true;
        } else if (e.isShiftPressed && !shift) {
          shift = true;
        } else if (e.isMetaPressed && !command) {
          command = true;
        }
      }
      toReleaseRawKeys.updateKeyDown(key, e);
    }
    if (e is RawKeyUpEvent) {
      if (key == LogicalKeyboardKey.altLeft ||
          key == LogicalKeyboardKey.altRight) {
        alt = false;
      } else if (key == LogicalKeyboardKey.controlLeft ||
          key == LogicalKeyboardKey.controlRight) {
        ctrl = false;
      } else if (key == LogicalKeyboardKey.shiftRight ||
          key == LogicalKeyboardKey.shiftLeft) {
        shift = false;
      } else if (key == LogicalKeyboardKey.metaLeft ||
          key == LogicalKeyboardKey.metaRight ||
          key == LogicalKeyboardKey.superKey) {
        command = false;
      }

      toReleaseRawKeys.updateKeyUp(key, e);
    }

    // On some mobile soft-keyboard paths, Flutter may leave cached Shift state
    // set even though the current raw key event is not shifted anymore.
    if (e is RawKeyDownEvent &&
        shouldReleaseStaleMobileShift(
          isMobile: isMobile,
          cachedShiftPressed: shift,
          actualShiftPressed: e.isShiftPressed,
          logicalKey: e.logicalKey,
          hasTrackedShiftKeyDown: toReleaseRawKeys.lastLShiftKeyEvent != null ||
              toReleaseRawKeys.lastRShiftKeyEvent != null,
        )) {
      if (kDebugMode) {
        debugPrint(
          'input: releasing stale mobile Shift before replaying tracked raw '
          'key-up (logicalKey=${e.logicalKey.keyLabel}, '
          'actualShiftPressed=${e.isShiftPressed}, cachedShiftPressed=$shift)',
        );
      }
      _releaseTrackedRawShiftKeyEventIfNeeded();
    }

    // * Currently mobile does not enable map mode
    if ((isDesktop || isWebDesktop) && keyboardMode == kKeyMapMode) {
      _restoreRawFlutterShortcutModifiers(e);
      mapKeyboardModeRaw(e, iosCapsLock);
    } else {
      if (_tryDispatchRawFlutterShortcut(e)) return KeyEventResult.handled;
      _restoreRawFlutterShortcutModifiers(e, mapMode: false);
      _trackFlutterShortcutKey(e.physicalKey, e.logicalKey,
          down: e is RawKeyDownEvent && !e.repeat, up: e is RawKeyUpEvent);
      legacyKeyboardModeRaw(e);
    }

    return KeyEventResult.handled;
  }

  KeyEventResult handleKeyEvent(KeyEvent e) {
    if (_localFlutterShortcuts.tryDispatch(e)) return KeyEventResult.handled;
    if (isViewOnly) {
      if (isWeb && !isInputSourceFlutter) return KeyEventResult.ignored;
      _tryDispatchFlutterShortcut(e, releaseModifiers: false);
      return KeyEventResult.handled;
    }
    if (isViewCamera) return KeyEventResult.handled;
    if (!isInputSourceFlutter) {
      if (isDesktop) {
        return KeyEventResult.handled;
      } else if (isWeb) {
        return KeyEventResult.ignored;
      }
    }
    _syncFlutterShortcutModifiersAfterViewOnly(e.physicalKey);
    if (isWeb && _tryDispatchFlutterShortcut(e)) {
      return KeyEventResult.handled;
    }
    if (isWindows || isLinux) {
      // Ignore meta keys. Because flutter window will loose focus if meta key is pressed.
      if (e.physicalKey == PhysicalKeyboardKey.metaLeft ||
          e.physicalKey == PhysicalKeyboardKey.metaRight) {
        return KeyEventResult.handled;
      }
    }

    if (_relativeMouse.handleKeyEvent(
      e,
      ctrlPressed: ctrl,
      shiftPressed: shift,
      altPressed: alt,
      commandPressed: command,
    )) {
      return KeyEventResult.handled;
    }

    bool iosCapsLock = false;
    if (isIOS && (e is KeyDownEvent || e is KeyRepeatEvent)) {
      iosCapsLock = _getIosCapsFromCharacter(e);
    }

    // Update cached modifier state before sending the event. The stale mobile
    // Shift release check below relies on this cached state.
    if (e is KeyUpEvent) {
      handleKeyUpEventModifiers(e);
    } else if (e is KeyDownEvent) {
      handleKeyDownEventModifiers(e);
    }

    bool isMobileAndMapMode = false;
    if (isMobile) {
      // Do not use map mode if mobile -> Android. Android does not support map mode for now.
      // Because simulating the physical key events(uhid) which requires root permission is not supported.
      if (peerPlatform != kPeerPlatformAndroid) {
        if (isIOS) {
          isMobileAndMapMode = true;
        } else {
          // The physicalKey.usbHidUsage may be not correct for soft keyboard on Android.
          // iOS does not have this issue.
          // 1. Open the soft keyboard on Android
          // 2. Switch to input method like zh/ko/ja
          // 3. Click Backspace and Enter on the soft keyboard or physical keyboard
          // 4. The physicalKey.usbHidUsage is not correct.
          // PhysicalKeyboardKey#8ac83(usbHidUsage: "0x1100000042", debugName: "Key with ID 0x1100000042")
          // LogicalKeyboardKey#2604c(keyId: "0x10000000d", keyLabel: "Enter", debugName: "Enter")
          //
          // The correct PhysicalKeyboardKey should be
          // PhysicalKeyboardKey#e14a9(usbHidUsage: "0x00070028", debugName: "Enter")
          // https://github.com/flutter/flutter/issues/157771
          // We cannot use the debugName to determine the key is correct or not, because it's null in release mode.
          // The normal `usbHidUsage` for keyboard should be between [0x00000010, 0x000c029f]
          // https://github.com/flutter/flutter/blob/c051b69e2a2224300e20d93dbd15f4b91e8844d1/packages/flutter/lib/src/services/keyboard_key.g.dart#L5332 - 5600
          final isNormalHsbHidUsage = (e.physicalKey.usbHidUsage >> 20) == 0;
          isMobileAndMapMode = isNormalHsbHidUsage &&
              // No need to check `!['Backspace', 'Enter'].contains(e.logicalKey.keyLabel)`
              // But we still add it for more reliability.
              !['Backspace', 'Enter'].contains(e.logicalKey.keyLabel);
        }
      }
    }

    // On some mobile soft-keyboard paths, Flutter may leave cached Shift state
    // set even though the current key event is not shifted anymore.
    if (e is KeyDownEvent &&
        shouldReleaseStaleMobileShift(
          isMobile: isMobile,
          cachedShiftPressed: shift,
          actualShiftPressed: HardwareKeyboard.instance.isShiftPressed,
          logicalKey: e.logicalKey,
          hasTrackedShiftKeyDown: toReleaseKeys.lastLShiftKeyEvent != null ||
              toReleaseKeys.lastRShiftKeyEvent != null,
        )) {
      _releaseTrackedShiftKeyEventIfNeeded();
    }

    final isDesktopAndMapMode =
        isDesktop || (isWebDesktop && keyboardMode == kKeyMapMode);
    if (isMobileAndMapMode || isDesktopAndMapMode) {
      _restoreFlutterShortcutModifiers(e);
      // Native map input is matched and tracked by Rust before forwarding.
      if (isWeb) {
        _trackFlutterShortcutKey(e.physicalKey, e.logicalKey,
            down: e is KeyDownEvent || e is KeyRepeatEvent,
            up: e is KeyUpEvent,
            mapMode: true);
      }
      // FIXME: e.character is wrong for dead keys, eg: ^ in de
      newKeyboardMode(
          e.character ?? '',
          e.physicalKey.usbHidUsage & 0xFFFF,
          // Show repeat event be converted to "release+press" events?
          e is KeyDownEvent || e is KeyRepeatEvent,
          iosCapsLock);
    } else {
      if (!isWeb && _tryDispatchFlutterShortcut(e)) return KeyEventResult.handled;
      _restoreFlutterShortcutModifiers(e, mapMode: false);
      _trackFlutterShortcutKey(e.physicalKey, e.logicalKey,
          down: e is KeyDownEvent, up: e is KeyUpEvent);
      legacyKeyboardMode(e);
    }

    return KeyEventResult.handled;
  }

  void _trackFlutterShortcutKey(
      PhysicalKeyboardKey physical, LogicalKeyboardKey logical,
      {required bool down, required bool up, bool mapMode = false}) {
    if ((!down && !up) || (down && !keyboardPerm)) return;
    _localFlutterShortcuts.recordForwardedKey(physical,
        down: down,
        release: () => mapMode
            ? bind.sessionHandleFlutterKeyEvent(
                sessionId: sessionId,
                character: '',
                usbHid: physical.usbHidUsage & 0xFFFF,
                lockModes: _buildLockModes(false),
                downOrUp: false,
              )
            : bind.sessionInputKey(
                sessionId: sessionId,
                name: physicalKeyMap[physical.usbHidUsage] ??
                    logicalKeyMap[logical.keyId] ??
                    logical.keyLabel,
                down: false,
                press: false,
                alt: false,
                ctrl: false,
                shift: false,
                command: false,
              ));
  }

  bool _tryDispatchFlutterShortcut(KeyEvent e, {bool releaseModifiers = true}) {
    final keyboard = HardwareKeyboard.instance;
    return _localFlutterShortcuts.tryDispatch(
      e,
      viewOnly: isViewOnly,
      match: () {
        // AltGraph is text input on Windows/Linux; Apple Option stays bindable.
        if (!(isMacOS || isIOS || isWebOnMacOs) &&
            keyboard.logicalKeysPressed.contains(LogicalKeyboardKey.altGraph)) {
          return null;
        }
        return _matchFlutterShortcut(e.physicalKey,
            ctrlPressed: keyboard.isControlPressed,
            altPressed: keyboard.isAltPressed,
            shiftPressed: keyboard.isShiftPressed,
            commandPressed: keyboard.isMetaPressed);
      },
      releaseModifiers:
          releaseModifiers ? _releaseFlutterShortcutModifiers : null,
    );
  }

  bool _tryDispatchRawFlutterShortcut(RawKeyEvent e,
      {bool releaseModifiers = true}) {
    return _localFlutterShortcuts.tryDispatchRaw(
      e,
      viewOnly: isViewOnly,
      match: () {
        final data = e.data;
        const gtkMod5Mask = 1 << 7;
        // GTK's Mod5 (used by AltGr) is missing from the ordinary modifier flags.
        if (data is RawKeyEventDataLinux &&
            data.keyHelper is GtkKeyHelper &&
            (data.modifiers & gtkMod5Mask) != 0) {
          return null;
        }
        return _matchFlutterShortcut(e.physicalKey,
            ctrlPressed: e.isControlPressed,
            altPressed: e.isAltPressed,
            shiftPressed: e.isShiftPressed,
            commandPressed: e.isMetaPressed);
      },
      releaseModifiers: releaseModifiers
          ? () => _releaseFlutterShortcutModifiers(raw: true)
          : null,
    );
  }

  Future<void> _releaseFlutterShortcutModifiers({bool raw = false}) async {
    final releases = <Future<void>>[];
    // Release only on the remote: the modifiers are still physically held.
    final pressed = raw
        ? RawKeyboard.instance.keysPressed
        : HardwareKeyboard.instance.logicalKeysPressed;
    final swapCtrlCmd = peerPlatform == kPeerPlatformWindows &&
        bind.sessionGetToggleOptionSync(
            sessionId: sessionId, arg: 'allow_swap_key');
    final neutralizeMenu = _needsShortcutMenuGuard(pressed, swapCtrlCmd);
    if (neutralizeMenu)
      await _sendShortcutMenuControl(true, pressed, swapCtrlCmd);
    for (final entry in {
      LogicalKeyboardKey.controlLeft: PhysicalKeyboardKey.controlLeft,
      LogicalKeyboardKey.controlRight: PhysicalKeyboardKey.controlRight,
      LogicalKeyboardKey.altLeft: PhysicalKeyboardKey.altLeft,
      LogicalKeyboardKey.altRight: PhysicalKeyboardKey.altRight,
      LogicalKeyboardKey.shiftLeft: PhysicalKeyboardKey.shiftLeft,
      LogicalKeyboardKey.shiftRight: PhysicalKeyboardKey.shiftRight,
      LogicalKeyboardKey.metaLeft: PhysicalKeyboardKey.metaLeft,
      LogicalKeyboardKey.metaRight: PhysicalKeyboardKey.metaRight,
    }.entries) {
      if (!pressed.contains(entry.key)) continue;
      if (isWebDesktop) {
        // The action can switch from Legacy to Map while modifiers stay held.
        _localFlutterShortcuts.recordReleasedModifiers([entry.value]);
      }
      if (isWebDesktop && keyboardMode == kKeyMapMode) {
        releases.add(bind.sessionHandleFlutterKeyEvent(
          sessionId: sessionId,
          character: '',
          usbHid: entry.value.usbHidUsage & 0xFFFF,
          lockModes: _buildLockModes(false),
          downOrUp: false,
        ));
      } else {
        final label = physicalKeyMap[entry.value.usbHidUsage] ?? entry.key.keyLabel;
        releases.add(bind.sessionInputKey(
          sessionId: sessionId,
          name: label,
          down: false,
          press: false,
          alt: false,
          ctrl: false,
          shift: false,
          command: false,
        ));
      }
    }
    await Future.wait(releases).whenComplete(() => neutralizeMenu
        ? _sendShortcutMenuControl(false, pressed, swapCtrlCmd)
        : null);
  }

  bool _needsShortcutMenuGuard(
      Set<LogicalKeyboardKey> pressed, bool swapCtrlCmd) {
    if (peerPlatform != kPeerPlatformWindows) return false;
    // Web's legacy key-name API does not swap the key itself.
    final swapped =
        swapCtrlCmd && (!isWebDesktop || keyboardMode == kKeyMapMode);
    return pressed.any({
          LogicalKeyboardKey.altLeft,
          LogicalKeyboardKey.altRight,
          swapped
              ? LogicalKeyboardKey.controlLeft
              : LogicalKeyboardKey.metaLeft,
          swapped
              ? LogicalKeyboardKey.controlRight
              : LogicalKeyboardKey.metaRight,
        }.contains) &&
        !pressed.any({
          swapped
              ? LogicalKeyboardKey.metaLeft
              : LogicalKeyboardKey.controlLeft,
          swapped
              ? LogicalKeyboardKey.metaRight
              : LogicalKeyboardKey.controlRight,
          LogicalKeyboardKey.shiftLeft,
          LogicalKeyboardKey.shiftRight,
        }.contains);
  }

  Future<void> _sendShortcutMenuControl(
      bool down, Set<LogicalKeyboardKey> pressed, bool swapCtrlCmd) {
    // Choose the pre-swap key that reaches Windows as Ctrl.
    if (isWebDesktop) {
      return bind.sessionHandleFlutterKeyEvent(
        sessionId: sessionId,
        character: '',
        usbHid: (swapCtrlCmd
                    ? PhysicalKeyboardKey.metaLeft
                    : PhysicalKeyboardKey.controlLeft)
                .usbHidUsage &
            0xFFFF,
        lockModes: _buildLockModes(false),
        downOrUp: down,
      );
    }
    return bind.sessionInputKey(
      sessionId: sessionId,
      name: swapCtrlCmd ? 'Meta' : 'VK_CONTROL',
      down: down,
      press: false,
      // Legacy reconciles modifiers before key-down. Keep Alt/Meta held until
      // Ctrl is down, otherwise reconciliation can activate menus or Start.
      alt: down &&
          pressed.any({LogicalKeyboardKey.altLeft, LogicalKeyboardKey.altRight}
              .contains),
      ctrl: down &&
          pressed.any({
            LogicalKeyboardKey.controlLeft,
            LogicalKeyboardKey.controlRight
          }.contains),
      shift: false,
      command: down &&
          pressed.any({
            LogicalKeyboardKey.metaLeft,
            LogicalKeyboardKey.metaRight
          }.contains),
    );
  }

  void _syncFlutterShortcutModifiersAfterViewOnly(PhysicalKeyboardKey incoming,
      {bool raw = false}) {
    if (!isInputSourceFlutter) return;
    final pressed = raw
        ? RawKeyboard.instance.physicalKeysPressed
        : HardwareKeyboard.instance.physicalKeysPressed;
    if (!_localFlutterShortcuts.resumeModifiersAfterViewOnly(incoming, pressed)) {
      return;
    }
    ctrl = pressed.contains(PhysicalKeyboardKey.controlLeft) ||
        pressed.contains(PhysicalKeyboardKey.controlRight);
    alt = pressed.contains(PhysicalKeyboardKey.altLeft) ||
        pressed.contains(PhysicalKeyboardKey.altRight);
    shift = pressed.contains(PhysicalKeyboardKey.shiftLeft) ||
        pressed.contains(PhysicalKeyboardKey.shiftRight);
    command = pressed.contains(PhysicalKeyboardKey.metaLeft) ||
        pressed.contains(PhysicalKeyboardKey.metaRight);
  }

  void _restoreFlutterShortcutModifiers(KeyEvent e, {bool mapMode = true}) {
    final keys = _localFlutterShortcuts.takeModifiersToRestore(
        e, HardwareKeyboard.instance.physicalKeysPressed);
    if (!mapMode) return;
    for (final key in keys) {
      newKeyboardMode('', key.usbHidUsage & 0xFFFF, true, false);
    }
  }

  void _restoreRawFlutterShortcutModifiers(RawKeyEvent e, {bool mapMode = true}) {
    final keys = _localFlutterShortcuts.takeRawModifiersToRestore(
        e, RawKeyboard.instance.physicalKeysPressed);
    if (!mapMode) return;
    for (final key in keys) {
      newKeyboardMode('', key.usbHidUsage & 0xFFFF, true, false);
    }
  }

  String? _matchFlutterShortcut(PhysicalKeyboardKey key,
      {required bool ctrlPressed,
      required bool altPressed,
      required bool shiftPressed,
      required bool commandPressed}) {
    if (isViewCamera) return null;
    final keyName = physicalKeyName(key);
    if (keyName == null) return null;
    final config = ShortcutModel.config(active: true);
    if (!config.enabled || config.passThrough) return null;
    final mods = <String>[];
    if (isMacOS || isIOS || isWebOnMacOs) {
      if (commandPressed) mods.add('primary');
      if (ctrlPressed) mods.add('ctrl');
    } else if (ctrlPressed) {
      mods.add('primary');
    }
    if (altPressed) mods.add('alt');
    if (shiftPressed) mods.add('shift');
    for (final binding in config.bindings) {
      final action = binding['action'];
      final key = binding['key'];
      final bindingMods =
          canonicalShortcutModsForSave(shortcutModSetFrom(binding['mods']));
      if (action is String &&
          key == keyName &&
          bindingMods.isNotEmpty &&
          listEquals(bindingMods, mods)) {
        return action;
      }
    }
    return null;
  }

  /// Send Key Event
  void newKeyboardMode(
      String character, int usbHid, bool down, bool iosCapsLock) {
    final lockModes = _buildLockModes(iosCapsLock);
    bind.sessionHandleFlutterKeyEvent(
        sessionId: sessionId,
        character: character,
        usbHid: usbHid,
        lockModes: lockModes,
        downOrUp: down);
  }

  void mapKeyboardModeRaw(RawKeyEvent e, bool iosCapsLock) {
    int positionCode = -1;
    int platformCode = -1;
    bool down;

    if (e.data is RawKeyEventDataMacOs) {
      RawKeyEventDataMacOs newData = e.data as RawKeyEventDataMacOs;
      positionCode = newData.keyCode;
      platformCode = newData.keyCode;
    } else if (e.data is RawKeyEventDataWindows) {
      RawKeyEventDataWindows newData = e.data as RawKeyEventDataWindows;
      positionCode = newData.scanCode;
      platformCode = newData.keyCode;
    } else if (e.data is RawKeyEventDataLinux) {
      RawKeyEventDataLinux newData = e.data as RawKeyEventDataLinux;
      // scanCode and keyCode of RawKeyEventDataLinux are incorrect.
      // 1. scanCode means keycode
      // 2. keyCode means keysym
      positionCode = newData.scanCode;
      platformCode = newData.keyCode;
    } else if (e.data is RawKeyEventDataAndroid) {
      RawKeyEventDataAndroid newData = e.data as RawKeyEventDataAndroid;
      positionCode = newData.scanCode + 8;
      platformCode = newData.keyCode;
    } else {}

    if (e is RawKeyDownEvent) {
      down = true;
    } else {
      down = false;
    }
    inputRawKey(
        e.character ?? '', platformCode, positionCode, down, iosCapsLock);
  }

  /// Send raw Key Event
  void inputRawKey(String name, int platformCode, int positionCode, bool down,
      bool iosCapsLock) {
    final lockModes = _buildLockModes(iosCapsLock);
    bind.sessionHandleFlutterRawKeyEvent(
        sessionId: sessionId,
        name: name,
        platformCode: platformCode,
        positionCode: positionCode,
        lockModes: lockModes,
        downOrUp: down);
  }

  void legacyKeyboardModeRaw(RawKeyEvent e) {
    if (e is RawKeyDownEvent) {
      if (e.repeat) {
        sendRawKey(e, press: true);
      } else {
        sendRawKey(e, down: true);
      }
    }
    if (e is RawKeyUpEvent) {
      sendRawKey(e);
    }
  }

  void sendRawKey(RawKeyEvent e, {bool? down, bool? press}) {
    // for maximum compatibility
    final label = physicalKeyMap[e.physicalKey.usbHidUsage] ??
        logicalKeyMap[e.logicalKey.keyId] ??
        e.logicalKey.keyLabel;
    inputKey(label, down: down, press: press ?? false);
  }

  void legacyKeyboardMode(KeyEvent e) {
    if (e is KeyDownEvent) {
      sendKey(e, down: true);
    } else if (e is KeyRepeatEvent) {
      sendKey(e, press: true);
    } else if (e is KeyUpEvent) {
      sendKey(e);
    }
  }

  void sendKey(KeyEvent e, {bool? down, bool? press}) {
    // for maximum compatibility
    final label = physicalKeyMap[e.physicalKey.usbHidUsage] ??
        logicalKeyMap[e.logicalKey.keyId] ??
        e.logicalKey.keyLabel;
    inputKey(label, down: down, press: press ?? false);
  }

  /// Send key stroke event.
  /// [down] indicates the key's state(down or up).
  /// [press] indicates a click event(down and up).
  void inputKey(String name, {bool? down, bool? press}) {
    if (!keyboardPerm) return;
    if (isViewCamera) return;
    bind.sessionInputKey(
        sessionId: sessionId,
        name: name,
        down: down ?? false,
        press: press ?? true,
        alt: alt,
        ctrl: ctrl,
        shift: shift,
        command: command);
  }

  static Map<String, dynamic> getMouseEventMove() => {
        'type': _kMouseEventMove,
        'buttons': 0,
      };

  static const _supportedButtons = [
    kPrimaryMouseButton,
    kSecondaryMouseButton,
    kMiddleMouseButton,
    kBackMouseButton,
    kForwardMouseButton,
  ];
  static const _buttonMask = kPrimaryMouseButton |
      kSecondaryMouseButton |
      kMiddleMouseButton |
      kBackMouseButton |
      kForwardMouseButton;

  // Flutter reports chords through move events. The wire format carries one
  // button per edge. Release old buttons first, including a direct L -> R swap.
  void _deliverMouse(PointerEvent event) {
    final moving = event is PointerMoveEvent || event is PointerHoverEvent;
    final relative = _relativeMouse.enabled.value;
    if (relative) _relativeMouse.updatePointerRegionTopLeftGlobal(event);
    final consumed = moving &&
        _relativeMouse.handleRelativeMouseMove(event.localPosition);
    final previous = _lastButtons;
    // PointerUp ends the gesture even on platforms reporting a stale mask.
    final current = event is PointerUpEvent || event is PointerHoverEvent
        ? 0
        : event.buttons & _buttonMask;
    if (previous == current) {
      if (moving && !consumed) {
        handleMouse({'type': _kMouseEventMove, 'buttons': current},
            _pointerPositionForRemoteCanvas(event),
            edgeScroll: useEdgeScroll);
      }
      return;
    }
    _lastButtons = current;
    final released = previous & ~current & _pressedMouseButtons;
    final pressed = current & ~previous;
    if (released != 0) {
      _deliverButtons(event, _kMouseEventUp, released, relative);
    }
    if (pressed != 0 && _mousePointer == event.pointer) {
      _deliverButtons(event, _kMouseEventDown, pressed, relative);
    }
  }

  void _deliverButtons(
      PointerEvent event, String type, int mask, bool relative) {
    for (final button in _supportedButtons) {
      if ((mask & button) == 0) continue;
      final message = <String, dynamic>{'type': type, 'buttons': button};
      if (relative) {
        if (!_relativeMouse.sendRelativeMouseButton(message)) {
          _cancelMouseGesture();
          return;
        }
      } else if (handleMouse(message, _pointerPositionForRemoteCanvas(event)) ==
          null) {
        continue;
      }
      if (type == _kMouseEventDown) {
        _pressedMouseButtons |= button;
      } else {
        _pressedMouseButtons &= ~button;
      }
    }
  }

  /// Send a mouse tap event(down and up).
  Future<void> tap(MouseButtons button) async {
    if (!canControlPointer) return;
    // Both messages are queued synchronously. Two taps in one callback
    // must be down-up-down-up, including a fast touch double click.
    _enqueueMouse({'type': 'down', 'buttons': button.value});
    _enqueueMouse({'type': 'up', 'buttons': button.value});
  }

  Future<void> tapDown(MouseButtons button) async {
    await sendMouse('down', button);
  }

  Future<void> tapUp(MouseButtons button) async {
    await sendMouse('up', button);
  }

  /// Send scroll event with scroll distance [y].
  Future<void> scroll(int y) async {
    if (!canControlPointer || y == 0) return;
    _enqueueMouse({'type': 'wheel', 'y': '$y'});
  }

  /// Reset key modifiers to false, including [shift], [ctrl], [alt] and [command].
  void resetModifiers() {
    shift = ctrl = alt = command = false;
    if (parent.target?.closed == true) _localFlutterShortcuts.clear();
  }

  /// Modify the given modifier map [evt] based on current modifier key status.
  Map<String, dynamic> modify(Map<String, dynamic> evt) {
    if (ctrl) evt['ctrl'] = 'true';
    if (shift) evt['shift'] = 'true';
    if (alt) evt['alt'] = 'true';
    if (command) evt['command'] = 'true';
    return evt;
  }

  /// Send mouse event unconditionally (no permission checks).
  /// Used for side button releases that must go through even if permissions
  /// changed after the matching down was sent.
  Future<void> _sendMouseUnchecked(String type, MouseButtons button) async {
    bind.sessionEnqueueMouse(
        sessionId: sessionId,
        msg: json.encode(modify({'type': type, 'buttons': button.value})));
  }

  /// Send mouse press event.
  Future<void> sendMouse(String type, MouseButtons button) async {
    if (!keyboardPerm) return;
    if (isViewCamera) return;
    await _sendMouseUnchecked(type, button);
  }

  void enterOrLeave(bool enter, {bool windowFocusLost = false}) {
    // A camera preview never owns the system keyboard.
    if (enter && isViewCamera) return;
    toReleaseKeys.release(handleKeyEvent);
    toReleaseRawKeys.release(handleRawKeyEvent);
    if (windowFocusLost) endPointerInput();
    invalidateMouseTarget();
    _pointerInsideImage = enter;

    // Track active model for side button events (Linux).
    if (enter) {
      _activeSideButtonModel = this;
    } else if (_activeSideButtonModel == this) {
      _activeSideButtonModel = null;
    }

    // Fix status
    if (!enter) {
      resetModifiers();
    }
    _relativeMouse.onEnterOrLeaveImage(enter);
    _endTrackpad();
    if (!isInputSourceFlutter) {
      bind.sessionEnterOrLeave(
          sessionId: sessionId, enter: enter, windowFocusLost: windowFocusLost);
    } else if (!isWeb && enter) {
      bind.setCurSessionId(sessionId: sessionId);
    }
  }

  // A button event carries no position. Do not reuse a hover across a display
  // change, a peer taking control or an out-of-band absolute movement.
  void invalidateMouseTarget() {
    _lastMouseTarget = null;
    _lastWheelTsUs = null;
    _wheelRemainder = 0;
    _wheelSource = null;
  }

  void onMousePermissionChanged(bool enabled) {
    if (enabled) {
      invalidateMouseTarget();
    } else {
      _relativeMouse.cancelRelativeMouseMode();
      endPointerInput();
    }
  }

  void onDisplayOriginChanged(double x, double y) {
    if (isDesktop || isWebDesktop) {
      // Initializing a canvas must not move a desktop pointer to the corner.
      invalidateMouseTarget();
    } else {
      moveMouse(x, y);
    }
  }

  /// Send an absolute move to [x], [y].
  Future<void> moveMouse(double x, double y) async {
    if (!keyboardPerm) return;
    if (isViewCamera) return;
    if (isDesktop || isWebDesktop) invalidateMouseTarget();
    final x2 = x.toInt();
    final y2 = y.toInt();
    bind.sessionEnqueueMouse(
        sessionId: sessionId,
        msg: json.encode(modify({'x': '$x2', 'y': '$y2'})));
  }

  /// Send relative mouse movement for mobile clients (virtual joystick).
  /// This method is for touch-based controls that want to send delta values.
  /// Uses the 'move_relative' type which bypasses absolute position tracking.
  ///
  /// Accumulates fractional deltas to avoid losing slow/fine movements.
  /// Only sends events when relative mouse mode is enabled and supported.
  Future<void> sendMobileRelativeMouseMove(double dx, double dy) async {
    if (!keyboardPerm) return;
    if (isViewCamera) return;
    // Only send relative mouse events when relative mode is enabled and supported.
    if (!isRelativeMouseModeSupported || !relativeMouseMode.value) return;
    _mobileDeltaRemainderX += dx;
    _mobileDeltaRemainderY += dy;
    final x = _mobileDeltaRemainderX.truncate();
    final y = _mobileDeltaRemainderY.truncate();
    _mobileDeltaRemainderX -= x;
    _mobileDeltaRemainderY -= y;
    if (x == 0 && y == 0) return;
    bind.sessionEnqueueMouse(
        sessionId: sessionId,
        msg: json.encode(modify({
          'type': 'move_relative',
          'x': '$x',
          'y': '$y',
        })));
  }

  /// Update the pointer lock center position based on current window frame.
  Future<void> updatePointerLockCenter({Offset? localCenter}) {
    return _relativeMouse.updatePointerLockCenter(localCenter: localCenter);
  }

  /// Get the current image widget size (for comparison to avoid unnecessary updates).
  Size? get imageWidgetSize => _relativeMouse.imageWidgetSize;

  /// Update the image widget size for center calculation.
  void updateImageWidgetSize(Size size) {
    _relativeMouse.updateImageWidgetSize(size);
  }

  void toggleRelativeMouseMode() {
    _relativeMouse.toggleRelativeMouseMode();
  }

  bool setRelativeMouseMode(bool enabled) {
    return _relativeMouse.setRelativeMouseMode(enabled);
  }

  /// Exit relative mouse mode and release all modifier keys to the remote.
  /// This is called when the user presses the exit shortcut (Ctrl+Alt on Win/Linux, Cmd+G on macOS).
  /// We need to send key-up events for all modifiers because the shortcut itself may have
  /// blocked some key events, leaving the remote in a state where modifiers are stuck.
  void exitRelativeMouseModeWithKeyRelease() {
    if (!_relativeMouse.enabled.value) return;

    // First, send release events for all modifier keys to the remote.
    // This ensures the remote doesn't have stuck modifier keys after exiting.
    // Use press: false, down: false to send key-up events without modifiers attached.
    final modifiersToRelease = [
      'Control_L',
      'Control_R',
      'Alt_L',
      'Alt_R',
      'Shift_L',
      'Shift_R',
      'Meta_L', // Command/Super left
      'Meta_R', // Command/Super right
    ];

    for (final key in modifiersToRelease) {
      bind.sessionInputKey(
        sessionId: sessionId,
        name: key,
        down: false,
        press: false,
        alt: false,
        ctrl: false,
        shift: false,
        command: false,
      );
    }

    // Reset local modifier state
    resetModifiers();

    // Now exit relative mouse mode
    _relativeMouse.setRelativeMouseMode(false);
  }

  TouchDrag? _touchDrag;
  int _gestureEpoch = 0;
  int get gestureEpoch => _gestureEpoch;

  TouchDrag? beginTouchDrag() {
    _touchDrag?.end();
    if (!canControlPointer) return null;
    return _touchDrag = TouchDrag._(this);
  }

  void endPointerInput() {
    _gestureEpoch++;
    _touchDrag?.end();
    _endTrackpad();
    _cancelMouseGesture();
  }

  void endSessionInput() {
    endPointerInput();
    if (!isMobile) return;
    _relativeMouse.resetForReuse();
    _mobileDeltaRemainderX = _mobileDeltaRemainderY = 0;
    if (id.isNotEmpty) stateGlobal.relativeMouseModeState.remove(id);
  }

  void disposeRelativeMouseMode() {
    endPointerInput();
    _relativeMouse.dispose();
    onRelativeMouseModeDisabled = null;
    // Cancel the relative mouse mode observer and clean up global state.
    _relativeMouseModeDisposer?.dispose();
    _relativeMouseModeDisposer = null;
    final peerId = id;
    if (peerId.isNotEmpty) {
      stateGlobal.relativeMouseModeState.remove(peerId);
    }
  }

  void onWindowBlur() {
    endPointerInput();
    if (isLinux && !isWeb) disposeSideButtonTracking();
    _relativeMouse.onWindowBlur();
  }

  void onWindowFocus() {
    _relativeMouse.onWindowFocus();
  }

  void onPointHoverImage(PointerHoverEvent e) {
    _cancelFling();
    if (isViewOnly && !showMyCursor) return;
    if (e.kind != ui.PointerDeviceKind.mouse) return;

    // May fix https://github.com/rustdesk/rustdesk/issues/13009
    if (isIOS && e.synthesized && e.position == Offset.zero && e.buttons == 0) {
      // iOS may emit a synthesized hover event at (0,0) when the mouse is disconnected.
      // Ignore this event to prevent cursor jumping.
      debugPrint('Ignored synthesized hover at (0,0) on iOS');
      return;
    }

    // Only update pointer region when relative mouse mode is enabled.
    // This avoids unnecessary tracking when not in relative mode.
    if (isViewCamera || !keyboardPerm) return;
    if (_mousePointer != null) {
      if (e.synthesized || e.device != _mouseDevice) return;
      _cancelMouseGesture();
    }
    _usingMouse = true;
    _deliverMouse(e);
  }

  bool get canControlPointer =>
      parent.target?.closed == false && !isViewOnly && !isViewCamera && keyboardPerm;

  void onPointerPanZoomStart(PointerPanZoomStartEvent e) {
    _endTrackpad();
    if (!canControlPointer) return;
    _panZoomPointer = e.pointer;
    _lastScale = 1.0;
    if (peerPlatform == kPeerPlatformAndroid) {
      if (isWeb || !handlePointerEvent('touch', kMouseEventTypePanStart, e.position)) {
        _panZoomPointer = null;
        return;
      }
      _androidPanStart = e.position;
    }
  }

  // https://docs.flutter.dev/release/breaking-changes/trackpad-gestures
  void onPointerPanZoomUpdate(PointerPanZoomUpdateEvent e) {
    if (_panZoomPointer != e.pointer) return;
    if (!canControlPointer) {
      _endTrackpad();
      return;
    }
    if (peerPlatform != kPeerPlatformAndroid) {
      final scale = ((e.scale - _lastScale) * 1000).toInt();
      _lastScale = e.scale;

      if (scale != 0) {
        _trackpadLastDelta = Offset.zero;
        if (isWeb) return;
        _trackpadScaling = true;
        bind.sessionSendPointer(
            sessionId: sessionId,
            msg: json.encode(
                PointerEventToRust(kPointerEventKindTouch, 'scale', scale)
                    .toJson()));
        return;
      }
    }

    var delta = e.panDelta * _trackpadSpeedInner;
    if (isMacOS && peerPlatform == kPeerPlatformWindows) {
      delta *= _trackpadAdjustMacToWin;
    }
    delta = _filterTrackpadDeltaAxis(delta);
    _trackpadLastDelta = delta;

    var x = delta.dx.toInt();
    var y = delta.dy.toInt();
    if (peerPlatform == kPeerPlatformLinux) {
      _trackpadScrollUnsent += (delta * _trackpadAdjustPeerLinux);
      x = _trackpadScrollUnsent.dx.truncate();
      y = _trackpadScrollUnsent.dy.truncate();
      _trackpadScrollUnsent -= Offset(x.toDouble(), y.toDouble());
    } else {
      if (x == 0 && y == 0) {
        final thr = 0.1;
        if (delta.dx.abs() > delta.dy.abs()) {
          x = delta.dx > thr ? 1 : (delta.dx < -thr ? -1 : 0);
        } else {
          y = delta.dy > thr ? 1 : (delta.dy < -thr ? -1 : 0);
        }
      }
    }
    if (x != 0 || y != 0) {
      if (peerPlatform == kPeerPlatformAndroid) {
        handlePointerEvent('touch', kMouseEventTypePanUpdate,
            Offset(x.toDouble(), y.toDouble()));
      } else {
        if (isViewCamera) return;
        bind.sessionEnqueueMouse(
            sessionId: sessionId,
            msg: '{"type": "trackpad", "x": "$x", "y": "$y"}');
      }
    }
  }

  Offset _filterTrackpadDeltaAxis(Offset delta) {
    final absDx = delta.dx.abs();
    final absDy = delta.dy.abs();
    // Keep diagonal intent when movement is tiny on both axes.
    if (absDx < _trackpadAxisNoiseThreshold &&
        absDy < _trackpadAxisNoiseThreshold) {
      return delta;
    }
    // Dominant-axis lock to reduce accidental cross-axis scrolling noise.
    if (absDy >= absDx * _trackpadAxisLockRatio) {
      return Offset(0, delta.dy);
    }
    if (absDx >= absDy * _trackpadAxisLockRatio) {
      return Offset(delta.dx, 0);
    }
    return delta;
  }

  void _cancelFling() {
    _flingTimer?.cancel();
    _flingTimer = null;
  }

  void _endTrackpad([Offset? position]) {
    _cancelFling();
    final start = _androidPanStart;
    _androidPanStart = null;
    if (start != null && canControlPointer) {
      if (position == null ||
          !handlePointerEvent('touch', kMouseEventTypePanEnd, position)) {
        handlePointerEvent('touch', kMouseEventTypePanEnd, start);
      }
    }
    if (_trackpadScaling && canControlPointer) {
      bind.sessionSendPointer(
          sessionId: sessionId,
          msg: json.encode(
              PointerEventToRust(kPointerEventKindTouch, 'scale', 0).toJson()));
    }
    _trackpadScaling = false;
    _panZoomPointer = null;
    _trackpadLastDelta = Offset.zero;
    _trackpadScrollUnsent = Offset.zero;
  }

  void _startFling(Offset delta) {
    // Pointer events and timers share the UI isolate. Cancelling the timer is
    // synchronous. Waiting for its callback here would stall the next gesture.
    _cancelFling();
    _flingTimer = Timer.periodic(_flingPeriod, (_) {
      if (parent.target == null || !canControlPointer) {
        _cancelFling();
        return;
      }
      delta *= 0.97;
      final step = peerPlatform == kPeerPlatformLinux
          ? delta * _trackpadAdjustPeerLinux
          : delta;
      final dx = step.dx.toInt();
      final dy = step.dy.toInt();
      if (dx == 0 && dy == 0) {
        _cancelFling();
        return;
      }
      bind.sessionEnqueueMouse(
          sessionId: sessionId,
          msg: '{"type": "trackpad", "x": "$dx", "y": "$dy"}');
    });
  }

  void onPointerPanZoomEnd(PointerPanZoomEndEvent e) {
    if (_panZoomPointer != e.pointer) return;
    final delta = _trackpadLastDelta;
    _endTrackpad(e.position);
    if (!canControlPointer || peerPlatform == kPeerPlatformAndroid) return;

    double minFlingValue = 2.0 * _trackpadSpeedInner;
    if (isMacOS && peerPlatform == kPeerPlatformWindows) {
      minFlingValue *= _trackpadAdjustMacToWin;
    }
    if (delta.dx.abs() > minFlingValue || delta.dy.abs() > minFlingValue) {
      _startFling(delta);
    }
  }

  // iOS Magic Mouse duplicate event detection.
  // When using Magic Mouse on iPad, iOS may emit both mouse and touch events
  // for the same click in certain areas (like top-left corner).
  int _lastMouseDownTimeMs = 0;
  ui.Offset _lastMouseDownPos = ui.Offset.zero;

  /// Check if a touch tap event should be ignored because it's a duplicate
  /// of a recent mouse event (iOS Magic Mouse issue).
  bool shouldIgnoreTouchTap(ui.Offset pos) {
    if (!isIOS) return false;
    final nowMs = DateTime.now().millisecondsSinceEpoch;
    if (_usingMouse && _shouldIgnoreTouchAfterMouse(nowMs)) return true;
    final dt = nowMs - _lastMouseDownTimeMs;
    final distance = (_lastMouseDownPos - pos).distance;
    // If touch tap is within 2000ms and 80px of the last mouse down,
    // it's likely a duplicate event from the same Magic Mouse click.
    if (dt >= 0 && dt < 2000 && distance < 80.0) {
      debugPrint("shouldIgnoreTouchTap: IGNORED (dt=$dt, dist=$distance)");
      return true;
    }
    return false;
  }

  /// iOS may emit a synthesized touch event after a real mouse click.
  /// This helper ignores touch-down events that arrive shortly after a mouse down,
  /// even when the position is far (e.g., near the top edge).
  bool _shouldIgnoreTouchAfterMouse(int nowMs) {
    if (!isIOS) return false;
    const int kTouchAfterMouseWindowMs = 700;
    final dt = nowMs - _lastMouseDownTimeMs;
    return dt >= 0 && dt < kTouchAfterMouseWindowMs;
  }

  void onPointCancelImage(PointerCancelEvent event) {
    if (event.pointer == _mousePointer &&
        event.kind == ui.PointerDeviceKind.mouse) {
      _cancelMouseGesture();
    }
    if (event.pointer == _panZoomPointer) _endTrackpad();
  }

  void _cancelMouseGesture() {
    invalidateMouseTarget();
    _queryOtherWindowCoords = false;
    _dragWindows.clear();
    _mousePointer = null;
    if (_lastButtons == 0 && _pressedMouseButtons == 0) return;
    _lastButtons = 0;
    final pressed = _pressedMouseButtons;
    _pressedMouseButtons = 0;
    for (final button in _supportedButtons) {
      if (pressed & button == 0) continue;
      bind.sessionEnqueueMouse(
          sessionId: sessionId,
          msg: json.encode({
            'type': kMouseEventTypeUp,
            'buttons': mouseButtonsToPeer(button),
          }));
    }
  }

  void onPointDownImage(PointerDownEvent e) {
    _cancelFling();
    if (isViewOnly && !showMyCursor) return;
    if (isViewCamera) return;

    // Track mouse down events for duplicate detection on iOS.
    final nowMs = DateTime.now().millisecondsSinceEpoch;
    if (e.kind != ui.PointerDeviceKind.mouse) {
      if (_usingMouse && !_shouldIgnoreTouchAfterMouse(nowMs)) {
        _cancelMouseGesture();
        _usingMouse = false;
      }
      return;
    }
    _usingMouse = true;
    _lastMouseDownTimeMs = nowMs;
    _lastMouseDownPos = e.position;
    _touchDrag?.end();
    if (_mousePointer != null) _cancelMouseGesture();
    if (!keyboardPerm || isViewOnly) return;
    _mousePointer = e.pointer;
    _mouseDevice = e.device;
    _dragWindows.clear();
    _queryOtherWindowCoords = isDesktop && kWindowId != null;
    _deliverMouse(e);
  }

  void onPointUpImage(PointerUpEvent e) {
    if (_mousePointer != e.pointer || e.kind != ui.PointerDeviceKind.mouse) {
      return;
    }
    _queryOtherWindowCoords = false;
    _dragWindows.clear();
    if (isViewOnly || isViewCamera || !keyboardPerm) {
      _cancelMouseGesture();
      return;
    }
    _deliverMouse(e);
    _mousePointer = null;
  }

  void onPointMoveImage(PointerMoveEvent e) {
    if (_mousePointer != e.pointer || e.kind != ui.PointerDeviceKind.mouse) {
      return;
    }
    if (isViewOnly || isViewCamera || !keyboardPerm) {
      _cancelMouseGesture();
      return;
    }
    if (_queryOtherWindowCoords) {
      _queryOtherWindowCoords = false;
      if (!_relativeMouse.enabled.value) unawaited(_dragWindows.refresh(id));
    }
    _deliverMouse(e);
  }

  /// Convert pointer coordinates into the visible remote canvas space.
  ///
  /// On mobile, the remote page body is wrapped in `SafeArea`, but the pointer
  /// listener that feeds these events sits outside that subtree. As a result,
  /// `event.localPosition` still includes the top/left safe-area inset.
  ///
  /// When the keyboard-visible path shows `KeyHelpTools`, the remote canvas is
  /// also shifted downward by `CanvasModel.getAdjustY()`. The downstream mouse
  /// mapping logic expects coordinates relative to the visible canvas area, so
  /// we subtract both the mobile safe-area padding and the current canvas
  /// adjustment before passing the position into mouse mapping.
  ///
  /// Desktop and web desktop continue to use the global position directly
  /// because their pointer mapping is window-based.
  Offset _pointerPositionForRemoteCanvas(PointerEvent event) {
    if (isDesktop || isWebDesktop) {
      return event.position;
    }
    final mediaData = MediaQueryData.fromView(
        WidgetsBinding.instance.platformDispatcher.views.first);
    final adjustY = parent.target?.canvasModel.getAdjustY() ?? 0.0;
    return Offset(
      event.localPosition.dx - mediaData.padding.left,
      event.localPosition.dy - mediaData.padding.top - adjustY,
    );
  }

  void onPointerSignalImage(PointerSignalEvent e) {
    if (e is! PointerScrollEvent || !canControlPointer) return;
    final delta = e.scrollDelta;
    if (!delta.isFinite || delta == Offset.zero) return;
    _cancelFling();

    // Wheel packets carry deltas, not a target. The image may have moved
    // under a stationary pointer. Never warp a relative mouse or pan on scroll.
    Point? target;
    if ((isDesktop || isWebDesktop) && !_relativeMouse.enabled.value) {
      final p = e.position;
      if (_checkPeerControlProtected(p.dx, p.dy)) return;
      target = handlePointerDevicePos(
          kPointerEventKindMouse, p.dx, p.dy, false, kMouseEventTypeDefault);
      if (target == null) {
        invalidateMouseTarget();
        return;
      }
    }

    final horizontal = delta.dx.abs() > delta.dy.abs();
    final raw = horizontal ? delta.dx : delta.dy;
    final now = e.timeStamp.inMicroseconds;
    final source = (e.device, horizontal, ctrl, shift, alt, command);
    final last = _lastWheelTsUs;
    final interval = last == null ? 0 : now - last;
    final sameBurst = source == _wheelSource &&
        interval >= 0 && interval <= 200000;
    _lastWheelTsUs = now;
    _wheelSource = source;
    // Some precision wheels report fractions of a logical pixel. Keep
    // fractions within one gesture, without sending empty wheel events.
    var amount = raw;
    if (raw.abs() < 1 && sameBurst && raw.sign == _wheelRemainder.sign) {
      amount += _wheelRemainder;
    }
    _wheelRemainder = amount.remainder(1);
    if (amount.abs() < 1) return;

    var steps = 1;
    if (raw.abs() >= 1 &&
        sameBurst &&
        interval > 0 &&
        interval <= _wheelAccelMediumThresholdUs &&
        (isWindows || isLinux) &&
        peerPlatform == kPeerPlatformMacOS &&
        raw.abs() / interval >= _wheelBurstVelocityThreshold) {
      steps = interval < _wheelAccelFastThresholdUs ? 3 : 2;
    }
    if (target != null) _positionBeforeAction(target);
    final units = raw > 0 ? -steps : steps;
    _enqueueMouse({
      'type': 'wheel',
      'x': horizontal ? '$units' : '0',
      'y': horizontal ? '0' : '$units',
    });
  }

  void refreshMousePos() {
    if ((isDesktop || isWebDesktop) &&
        (!_pointerInsideImage || _relativeMouse.enabled.value)) {
      return;
    }
    handleMouse({
      'buttons': 0,
      'type': _kMouseEventMove,
    }, lastMousePos, edgeScroll: useEdgeScroll);
  }

  void tryMoveEdgeOnExit(Offset pos) => handleMouse(
        {
          'buttons': 0,
          'type': _kMouseEventMove,
        },
        pos,
        onExit: true,
      );

  static double tryGetNearestRange(double v, double min, double max, double n) {
    if (v < min && v >= min - n) {
      v = min;
    }
    if (v > max && v <= max + n) {
      v = max;
    }
    return v;
  }

  Offset setNearestEdge(double x, double y, Rect rect) {
    double left = x - rect.left;
    double right = rect.right - 1 - x;
    double top = y - rect.top;
    double bottom = rect.bottom - 1 - y;
    if (left < right && left < top && left < bottom) {
      x = rect.left;
    }
    if (right < left && right < top && right < bottom) {
      x = rect.right - 1;
    }
    if (top < left && top < right && top < bottom) {
      y = rect.top;
    }
    if (bottom < left && bottom < right && bottom < top) {
      y = rect.bottom - 1;
    }
    return Offset(x, y);
  }

  bool handlePointerEvent(String kind, String type, Offset offset) {
    double x = offset.dx;
    double y = offset.dy;
    if (_checkPeerControlProtected(x, y)) {
      return false;
    }
    // Only touch events are handled for now. So we can just ignore buttons.
    // to-do: handle mouse events

    late final dynamic evtValue;
    if (type == kMouseEventTypePanUpdate) {
      evtValue = {
        'x': x.toInt(),
        'y': y.toInt(),
      };
    } else {
      final isMoveTypes = [kMouseEventTypePanStart, kMouseEventTypePanEnd];
      final pos = handlePointerDevicePos(
        kPointerEventKindTouch,
        x,
        y,
        isMoveTypes.contains(type),
        type,
      );
      if (pos == null) {
        return false;
      }
      evtValue = {
        'x': pos.x.toInt(),
        'y': pos.y.toInt(),
      };
    }

    final evt = PointerEventToRust(kind, type, evtValue).toJson();
    if (isViewCamera) return false;
    bind.sessionSendPointer(
        sessionId: sessionId, msg: json.encode(modify(evt)));
    return true;
  }

  bool _checkPeerControlProtected(double x, double y) {
    if (isViewOnly && showMyCursor) {
      lastMousePos = ui.Offset(x, y);
      return false;
    }

    final cursorModel = parent.target!.cursorModel;
    if (cursorModel.isPeerControlProtected) {
      invalidateMouseTarget();
      lastMousePos = ui.Offset(x, y);
      return true;
    }

    if (!cursorModel.gotMouseControl) {
      invalidateMouseTarget();
      bool selfGetControl =
          (x - lastMousePos.dx).abs() > kMouseControlDistance ||
              (y - lastMousePos.dy).abs() > kMouseControlDistance;
      if (selfGetControl) {
        cursorModel.gotMouseControl = true;
      } else {
        lastMousePos = ui.Offset(x, y);
        return true;
      }
    }
    lastMousePos = ui.Offset(x, y);
    return false;
  }

  Map<String, dynamic>? processEventToPeer(
    Map<String, dynamic> evt,
    Offset offset, {
    bool onExit = false,
    bool moveCanvas = true,
    bool edgeScroll = false,
  }) {
    if (isViewCamera) return null;
    final buttons = evt['buttons'];
    final isMatchingMouseUp = evt['type'] == _kMouseEventUp &&
        buttons is int &&
        mouseButtonsToPeer(buttons).isNotEmpty &&
        _pressedMouseButtons & buttons != 0;
    double x = offset.dx;
    // Keep negative desktop coordinates when dragging to an upper screen.
    double y = (isDesktop || isWebDesktop) ? offset.dy : max(0.0, offset.dy);
    // Cursor ownership may change between a forwarded down and its up.
    final movedOnRelease =
        isMatchingMouseUp && (lastMousePos.dx != x || lastMousePos.dy != y);
    final peerHasControl = _checkPeerControlProtected(x, y);
    if (peerHasControl && !isMatchingMouseUp) return null;

    var type = kMouseEventTypeDefault;
    var isMove = false;
    switch (evt['type']) {
      case _kMouseEventDown:
        type = kMouseEventTypeDown;
        break;
      case _kMouseEventUp:
        type = kMouseEventTypeUp;
        break;
      case _kMouseEventMove:
        isMove = true;
        break;
      default:
        return null;
    }
    evt['type'] = type;

    if (type == kMouseEventTypeDown &&
        !isDesktop &&
        !isWebDesktop &&
        _lastMouseTarget == null) {
      // Keep the native mobile cursor's first-touch positioning.
      lastMousePos = ui.Offset(x, y);
      refreshMousePos();
    }

    final pos = handlePointerDevicePos(
      kPointerEventKindMouse,
      x,
      y,
      isMove,
      type,
      onExit: onExit,
      buttons: evt['buttons'],
      moveCanvas: moveCanvas,
      edgeScroll: edgeScroll,
    );
    // A release only needs the button. The image may have moved, resized or
    // disappeared since the press, including on secondary and middle drags.
    if (pos == null && !isMatchingMouseUp) return null;
    if (type != '' || pos == null) {
      evt['x'] = '0';
      evt['y'] = '0';
    } else {
      _lastMouseTarget = pos;
      evt['x'] = '${pos.x.toInt()}';
      evt['y'] = '${pos.y.toInt()}';
    }

    if (buttons is int) {
      evt['buttons'] = mouseButtonsToPeer(buttons);
      if ((isDesktop || isWebDesktop) &&
          pos != null &&
          evt['buttons'] != '' &&
          (type == kMouseEventTypeDown ||
              (movedOnRelease &&
                  !peerHasControl &&
                  _lastMouseTarget != null &&
                  _inDisplay(pos)))) {
        // Button messages have no coordinates. A resize, scroll or zoom can
        // change a stationary target. A final move may also arrive with up.
        _positionBeforeAction(pos);
      }
    } else {
      // Log warning if buttons exists but is not an int (unexpected caller).
      // Keep empty string fallback for missing buttons to preserve move/hover behavior.
      if (buttons != null) {
        debugPrint(
            '[InputModel] processEventToPeer: unexpected buttons type: ${buttons.runtimeType}, value: $buttons');
      }
      evt['buttons'] = '';
    }
    return evt;
  }

  Map<String, dynamic>? handleMouse(
    Map<String, dynamic> evt,
    Offset offset, {
    bool onExit = false,
    bool moveCanvas = true,
    bool edgeScroll = false,
  }) {
    final evtToPeer = processEventToPeer(evt, offset,
        onExit: onExit, moveCanvas: moveCanvas, edgeScroll: edgeScroll);
    if (evtToPeer != null) _enqueueMouse(evtToPeer);
    return evtToPeer;
  }

  bool _inDisplay(Point point) {
    final rect = parent.target?.ffiModel.rect;
    return rect != null &&
        rect.contains(Offset(point.x.toDouble(), point.y.toDouble()));
  }

  void _positionBeforeAction(Point pos) {
    final last = _lastMouseTarget;
    final x = pos.x.toInt();
    final y = pos.y.toInt();
    if (last != null && last.x.toInt() == x && last.y.toInt() == y) return;
    _enqueueMouse({'x': '$x', 'y': '$y'});
    _lastMouseTarget = pos;
  }

  void _enqueueMouse(Map<String, dynamic> event) {
    bind.sessionEnqueueMouse(
        sessionId: sessionId, msg: json.encode(modify(event)));
  }

  Point? handlePointerDevicePos(
    String kind,
    double x,
    double y,
    bool isMove,
    String evtType, {
    bool onExit = false,
    int buttons = kPrimaryMouseButton,
    bool moveCanvas = true,
    bool edgeScroll = false,
  }) {
    final canvasModel = parent.target!.canvasModel;
    final rect = parent.target!.ffiModel.rect;
    if (isMove) {
      final ratio = isWindows ? devicePixelRatio : 1.0;
      final coords = _dragWindows.at(x, y, ratio);
      if (coords != null) {
        final local = coords.canvasPoint(Offset(x, y), ratio,
            Offset(CanvasModel.leftToEdge, CanvasModel.topToEdge));
        return _handlePointerDevicePos(kind, local.dx, local.dy, coords.canvas,
            coords.remoteRect, evtType, onExit: onExit, buttons: buttons);
      }
    }

    y -= CanvasModel.topToEdge;
    x -= CanvasModel.leftToEdge;
    if (isMove) {
      if (edgeScroll) {
        canvasModel.edgeScrollMouse(x, y);
      } else if (moveCanvas) {
        canvasModel.moveDesktopMouse(x, y);
      }

      canvasModel.updateLocalCursor(x, y);
    }

    return _handlePointerDevicePos(
      kind,
      x,
      y,
      // Auto-pan can change the origin in this event.
      CanvasCoords.fromCanvasModel(canvasModel),
      rect,
      evtType,
      onExit: onExit,
      buttons: buttons,
    );
  }

  static bool windowContainsPoint(Rect frame, Offset point, double ratio) =>
      point.dx >= 0 &&
      point.dy >= 0 &&
      point.dx * ratio < frame.width &&
      point.dy * ratio < frame.height;

  Point? _handlePointerDevicePos(
    String kind,
    double x,
    double y,
    CanvasCoords canvas,
    Rect? rect,
    String evtType, {
    bool onExit = false,
    int buttons = kPrimaryMouseButton,
  }) {
    if (rect == null || rect.isEmpty || !canvas.scale.isFinite ||
        canvas.scale <= 0 || !x.isFinite || !y.isFinite) {
      return null;
    }

    final nearRight = canvas.size.width - x < 3;
    final nearBottom = canvas.size.height - y < 3;
    final origin = canvas.imageOrigin(rect);
    x -= origin.dx;
    y -= origin.dy;

    x /= canvas.scale;
    y /= canvas.scale;
    if (isDesktop) {
      // Input arrives in logical units. Only the last physical pixel of the
      // painted image may need to reach the end of a downscaled display.
      final ratio = canvas.frameRatio ?? devicePixelRatio;
      final span = 1 / (canvas.scale * ratio);
      if (!span.isFinite || span <= 0 || !x.isFinite || !y.isFinite) return null;
      double pixel(double value, double extent) {
        if (value < 0 || value > extent) return value;
        final remaining = extent - value;
        // Keep the explicit Windows snap boundary separate from the last
        // visible pixel, including a fractional-DPI round trip.
        if (remaining <= precisionErrorTolerance) return extent;
        if (remaining <= span + precisionErrorTolerance) return extent - 1;
        // Select the pixel before adding a possibly negative monitor origin.
        return (value + precisionErrorTolerance).floorToDouble();
      }

      x = pixel(x, rect.width);
      y = pixel(y, rect.height);
    } else if (canvas.scale < 1) {
      final step = 1.0 / canvas.scale - 1;
      if (nearRight) {
        x += step;
      }
      if (nearBottom) {
        y += step;
      }
    }
    x += rect.left;
    y += rect.top;

    if (onExit) {
      final pos = setNearestEdge(x, y, rect);
      x = pos.dx;
      y = pos.dy;
    }

    return InputModel.getPointInRemoteRect(
        true, peerPlatform, kind, evtType, x, y, rect,
        buttons: buttons);
  }

  static Point<double>? getPointInRemoteRect(
      bool isLocalDesktop,
      String? peerPlatform,
      String kind,
      String evtType,
      double evtX,
      double evtY,
      Rect rect,
      {int buttons = kPrimaryMouseButton}) {
    double minX = rect.left;
    // https://github.com/rustdesk/rustdesk/issues/6678
    // For Windows, [0,maxX], [0,maxY] should be set to enable window snapping.
    double maxX = (rect.left + rect.width) -
        (peerPlatform == kPeerPlatformWindows ? 0 : 1);
    double minY = rect.top;
    double maxY = (rect.top + rect.height) -
        (peerPlatform == kPeerPlatformWindows ? 0 : 1);
    evtX = InputModel.tryGetNearestRange(evtX, minX, maxX, 5);
    evtY = InputModel.tryGetNearestRange(evtY, minY, maxY, 5);
    if (isLocalDesktop) {
      if (kind == kPointerEventKindMouse) {
        if (evtX < minX || evtY < minY || evtX > maxX || evtY > maxY) {
          // If left mouse up, no early return.
          if (!(buttons == kPrimaryMouseButton &&
              evtType == kMouseEventTypeUp)) {
            return null;
          }
        }
      }
    } else {
      bool evtXInRange = evtX >= minX && evtX <= maxX;
      bool evtYInRange = evtY >= minY && evtY <= maxY;
      if (!(evtXInRange || evtYInRange)) {
        return null;
      }
      if (evtX < minX) {
        evtX = minX;
      } else if (evtX > maxX) {
        evtX = maxX;
      }
      if (evtY < minY) {
        evtY = minY;
      } else if (evtY > maxY) {
        evtY = maxY;
      }
    }

    return Point(evtX, evtY);
  }

  /// Web only
  void listenToMouse(bool yesOrNo) {
    if (yesOrNo) {
      platformFFI.startDesktopWebListener();
    } else {
      platformFFI.stopDesktopWebListener();
    }
  }

  void onMobileBack() {
    final minBackButtonVersion = "1.3.8";
    final peerVersion =
        parent.target?.ffiModel.pi.version ?? minBackButtonVersion;
    var btn = MouseButtons.back;
    // For compatibility with old versions
    if (versionCmp(peerVersion, minBackButtonVersion) < 0) {
      btn = MouseButtons.right;
    }
    tap(btn);
  }

  void onMobileHome() => tap(MouseButtons.wheel);
  Future<void> onMobileApps() async {
    final session = parent.target?.sessionEpoch;
    if (session == null) return;
    sendMouse('down', MouseButtons.wheel);
    await Future.delayed(const Duration(milliseconds: 500));
    if (parent.target?.sessionEpoch != session) return;
    sendMouse('up', MouseButtons.wheel);
  }

  // Simulate a key press event.
  // `usbHidUsage` is the USB HID usage code of the key.
  Future<void> tapHidKey(int usbHidUsage) async {
    final session = parent.target?.sessionEpoch;
    if (session == null) return;
    newKeyboardMode(kKeyFlutterKey, usbHidUsage, true, false);
    await Future.delayed(const Duration(milliseconds: 100));
    if (parent.target?.sessionEpoch != session) return;
    newKeyboardMode(kKeyFlutterKey, usbHidUsage, false, false);
  }

  Future<void> onMobileVolumeUp() async =>
      await tapHidKey(PhysicalKeyboardKey.audioVolumeUp.usbHidUsage & 0xFFFF);
  Future<void> onMobileVolumeDown() async =>
      await tapHidKey(PhysicalKeyboardKey.audioVolumeDown.usbHidUsage & 0xFFFF);
  Future<void> onMobilePower() async =>
      await tapHidKey(PhysicalKeyboardKey.power.usbHidUsage & 0xFFFF);
}
