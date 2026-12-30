import 'dart:async';
import 'dart:convert';
import 'dart:math';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter/gestures.dart';

import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/input_model.dart';

import './gestures.dart';

/// Apply the last valid layout once per frame, including monitor DPI changes.
class DesktopViewport extends StatefulWidget {
  final CanvasModel canvas;
  final InputModel input;
  final Widget child;

  const DesktopViewport({
    super.key,
    required this.canvas,
    required this.input,
    required this.child,
  });

  @override
  State<DesktopViewport> createState() => _DesktopViewportState();
}

class _DesktopViewportState extends State<DesktopViewport> {
  (Size, double)? _layout;
  bool _scheduled = false;

  @override
  void didUpdateWidget(covariant DesktopViewport oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.canvas != widget.canvas || oldWidget.input != widget.input) {
      _layout = null;
    }
  }

  @override
  Widget build(BuildContext context) {
    final ratio = MediaQuery.devicePixelRatioOf(context);
    return LayoutBuilder(builder: (context, constraints) {
      final size = constraints.biggest;
      if (!size.isFinite || size.isEmpty) {
        _layout = null;
      } else if (_layout != (size, ratio)) {
        _layout = (size, ratio);
        if (!_scheduled) {
          _scheduled = true;
          WidgetsBinding.instance.addPostFrameCallback((_) {
            _scheduled = false;
            if (!mounted || _layout == null) return;
            final (size, ratio) = _layout!;
            widget.canvas.setDesktopViewport(size, ratio);
            widget.input.updateImageWidgetSize(size);
            widget.canvas.updateViewStyle();
          });
        }
      }
      return widget.child;
    });
  }
}

class RawKeyFocusScope extends StatelessWidget {
  final FocusNode? focusNode;
  final ValueChanged<bool>? onFocusChange;
  final InputModel inputModel;
  final Widget child;

  RawKeyFocusScope({
    this.focusNode,
    this.onFocusChange,
    required this.inputModel,
    required this.child,
  });

  @override
  Widget build(BuildContext context) {
    // https://github.com/flutter/flutter/issues/154053
    final useRawKeyEvents = isLinux && !isWeb;
    // FIXME: On Windows, `AltGr` will generate `Alt` and `Control` key events,
    // while `Alt` and `Control` are separated key events for en-US input method.
    return FocusScope(
        autofocus: true,
        child: Focus(
            autofocus: true,
            canRequestFocus: true,
            focusNode: focusNode,
            onFocusChange: onFocusChange,
            onKey: useRawKeyEvents
                ? (FocusNode data, RawKeyEvent event) =>
                    inputModel.handleRawKeyEvent(event)
                : null,
            onKeyEvent: useRawKeyEvents
                ? null
                : (FocusNode node, KeyEvent event) =>
                    inputModel.handleKeyEvent(event),
            child: child));
  }
}

// For virtual mouse when using the mouse mode on mobile.
// Special hold-drag mode: one finger holds a button (left/right button), another finger pans.
// This flag is to override the scale gesture to a pan gesture.
bool isSpecialHoldDragActive = false;
// Cache the last focal point to calculate deltas in special hold-drag mode.
Offset _lastSpecialHoldDragFocalPoint = Offset.zero;

class RawTouchGestureDetectorRegion extends StatefulWidget {
  final Widget child;
  final FFI ffi;
  final bool isCamera;
  late final InputModel inputModel = ffi.inputModel;
  late final FfiModel ffiModel = ffi.ffiModel;

  RawTouchGestureDetectorRegion({
    required this.child,
    required this.ffi,
    this.isCamera = false,
  });

  @override
  State<RawTouchGestureDetectorRegion> createState() =>
      _RawTouchGestureDetectorRegionState();
}

/// Remote touch input is distinct from the physical mouse listener. A drag
/// owns just its own button press, even if another recognizer wins later.
class _RawTouchGestureDetectorRegionState
    extends State<RawTouchGestureDetectorRegion> {
  double _mouseScrollIntegral = 0;
  double _scale = 1;
  Offset? _start;
  int? _gestureEpoch;
  TouchDrag? _pan;
  TouchDrag? _hold;
  final _touches = <int>{};
  bool _multiTouch = false;
  Timer? _androidHold;
  Offset? _pendingDrag;

  // Scrollbar mode installs the listener inside the moving image. CursorModel
  // always accepts viewport coordinates, including on monitor-to-monitor drags.
  Offset _viewport(Offset local, Offset global) {
    if ((isDesktop || isWebDesktop) &&
        ffi.canvasModel.scrollStyle != ScrollStyle.scrollauto) {
      return global - Offset(CanvasModel.leftToEdge, CanvasModel.topToEdge);
    }
    return local;
  }

  FFI get ffi => widget.ffi;
  FfiModel get ffiModel => widget.ffiModel;
  InputModel get inputModel => widget.inputModel;
  bool get handleTouch => isDesktop || isWebDesktop || ffiModel.touchMode;
  bool get canvasLocked => isMobile && ffi.canvasModel.locked;
  bool get _directMobile => handleTouch && ffiModel.isPeerMobile;
  bool get _canPress => mounted && !widget.isCamera &&
      _gestureEpoch == inputModel.gestureEpoch && inputModel.canControlPointer;

  bool _allowed(Offset local, Offset global) =>
      _canPress &&
      !inputModel.shouldIgnoreTouchTap(global) &&
      !ffi.cursorModel.shouldBlock(local.dx, local.dy);

  void _releasePan() {
    _androidHold?.cancel();
    _androidHold = null;
    _pendingDrag = null;
    _pan?.end();
    _pan = null;
  }

  void _endPan() {
    _releasePan();
    _start = null;
    if (isDesktop || isWebDesktop) ffi.cursorModel.clearRemoteWindowCoords();
  }

  void _endHold() {
    _hold?.end();
    _hold = null;
  }

  @override
  void didUpdateWidget(RawTouchGestureDetectorRegion oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (!identical(oldWidget.ffi, ffi)) {
      _gestureEpoch = null;
      oldWidget.ffi.cursorModel.clearRemoteWindowCoords();
      _releasePan();
      _start = null;
      _endHold();
    }
  }

  @override
  void dispose() {
    _endPan();
    _endHold();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return Listener(
      onPointerDown: (event) {
        if (kTouchBasedDeviceKinds.contains(event.kind)) {
          if (_androidHold != null) _releasePan();
          if (_touches.isEmpty) _multiTouch = false;
          _touches.add(event.pointer);
          if (_touches.length > 1) _multiTouch = true;
          _gestureEpoch = inputModel.gestureEpoch;
          _mouseScrollIntegral = 0;
        }
      },
      onPointerUp: (event) => _touches.remove(event.pointer),
      onPointerCancel: (event) {
        if (kTouchBasedDeviceKinds.contains(event.kind)) {
          _touches.remove(event.pointer);
          _gestureEpoch = null;
          _endPan();
          _endHold();
        }
      },
      child: RawGestureDetector(
        gestures: makeGestures(context),
        child: widget.child,
      ),
    );
  }

  void _tap(Offset local, Offset global, {bool twice = false}) {
    _start = null;
    if (!_allowed(local, global)) return;
    if (handleTouch && !ffi.cursorModel.queueMove(local.dx, local.dy)) return;
    inputModel.tap(MouseButtons.left);
    if (twice) inputModel.tap(MouseButtons.left);
  }

  void onTapUp(TapUpDetails d) {
    if (_directMobile && _multiTouch) return;
    _tap(_viewport(d.localPosition, d.globalPosition), d.globalPosition);
  }

  void onDoubleTap(TapDownDetails d) {
    _tap(_viewport(d.localPosition, d.globalPosition), d.globalPosition, twice: true);
  }

  void onLongPressDown(LongPressDownDetails d) {
    final point = _viewport(d.localPosition, d.globalPosition);
    // Do not send a left press until a tap or drag has actually won. A
    // second contact may turn this pending press into a pinch instead.
    _start = _allowed(point, d.globalPosition) ? point : null;
  }

  void onLongPress() {
    final point = _start;
    if (point == null || !_canPress || _multiTouch) return;
    if (_directMobile) {
      if (!ffi.cursorModel.queueMove(point.dx, point.dy)) return;
      _pan = inputModel.beginTouchDrag();
      _pan?.press();
      if (_pan?.pressed != true) return;
      // Android InputService starts the stroke on the first move after
      // down. Keep that move stationary and coalesce motion until the peer
      // has had time to recognize the hold, even if the finger lifts early.
      ffi.cursorModel.queueMove(point.dx, point.dy);
      _androidHold = Timer(kLongPressTimeout + kPressTimeout, () {
        _androidHold = null;
        final target = _pendingDrag;
        _pendingDrag = null;
        if (!_canPress || _multiTouch || _pan?.pressed != true) {
          _endPan();
          return;
        }
        if (target != null) ffi.cursorModel.queueMove(target.dx, target.dy);
        if (_touches.isEmpty) _endPan();
      });
      return;
    }
    if (ffiModel.isPeerMobile) return;
    if (handleTouch && !ffi.cursorModel.queueMove(point.dx, point.dy)) return;
    inputModel.tap(MouseButtons.right);
  }

  void onLongPressUp() {
    if (_androidHold == null) _endPan();
  }

  void onLongPressMoveUpdate(LongPressMoveUpdateDetails d) {
    if (!_directMobile || _multiTouch || !_canPress || _pan?.pressed != true) {
      return;
    }
    final start = _start;
    final point = _viewport(d.localPosition, d.globalPosition);
    if (start != null && (point - start).distance < kTouchSlop) return;
    _start = null;
    if (_androidHold != null) {
      _pendingDrag = point;
    } else {
      ffi.cursorModel.queueMove(point.dx, point.dy);
    }
  }

  void onTwoFingerTap(TapDownDetails d) {
    _endPan();
    final point = _viewport(d.localPosition, d.globalPosition);
    if (isSpecialHoldDragActive || !_allowed(point, d.globalPosition)) return;
    if ((isMobile && !ffiModel.touchMode) ||
        ((isDesktop || isWebDesktop) &&
            ffi.cursorModel.isInRemoteRect(point))) {
      inputModel.tap(MouseButtons.right);
    }
  }

  void onHoldDragStart(DragStartDetails d) {
    if (handleTouch || isSpecialHoldDragActive ||
        !_allowed(d.localPosition, d.globalPosition)) return;
    _hold = inputModel.beginTouchDrag();
    _hold?.press();
  }

  void onHoldDragUpdate(DragUpdateDetails d) {
    if (_hold?.pressed == true && !isSpecialHoldDragActive) {
      ffi.cursorModel.updatePan(d.delta, d.localPosition, false);
    }
  }

  void onOneFingerPanStart(BuildContext context, DragStartDetails d) {
    final point = _viewport(d.localPosition, d.globalPosition);
    if (_directMobile && _multiTouch || !_allowed(point, d.globalPosition)) {
      _endPan();
      return;
    }
    if (handleTouch) {
      if (!ffi.cursorModel.isInRemoteRect(point)) {
        _endPan();
        return;
      }
      if (_pan?.active != true) _pan = inputModel.beginTouchDrag();
      if (isDesktop || isWebDesktop) {
        ffi.cursorModel.trySetRemoteWindowCoords();
      }
      if (!inputModel.relativeMouseMode.value && _pan?.pressed != true) {
        final origin = _start ?? point;
        if (!ffi.cursorModel.queueMove(origin.dx, origin.dy)) {
          _endPan();
          return;
        }
        _pan?.press();
      }
    } else {
      final visible = ffi.cursorModel.getVisibleRect().inflate(1);
      if (!visible.contains(ffi.cursorModel.offset)) {
        final canvas = ffi.canvasModel;
        final size = canvas.getSize();
        ffi.cursorModel.queueMove(
            size.width / 2, canvas.getAdjustY() + size.height / 2);
      }
    }
  }

  void onOneFingerPanUpdate(DragUpdateDetails d) {
    if (!_canPress || (handleTouch && _pan?.active != true)) return;
    final point = _viewport(d.localPosition, d.globalPosition);
    if (ffi.cursorModel.shouldBlock(point.dx, point.dy)) {
      return;
    }
    if (inputModel.relativeMouseMode.value) {
      inputModel.sendMobileRelativeMouseMove(d.delta.dx, d.delta.dy);
    } else {
      ffi.cursorModel.updatePan(d.delta, point, handleTouch);
    }
  }

  void onTwoFingerScaleStart(ScaleStartDetails d) {
    _endPan();
    _scale = 1;
    if (isSpecialHoldDragActive) _lastSpecialHoldDragFocalPoint = d.localFocalPoint;
  }

  void onTwoFingerScaleUpdate(ScaleUpdateDetails d) {
    if (isSpecialHoldDragActive) {
      final delta = d.localFocalPoint - _lastSpecialHoldDragFocalPoint;
      _lastSpecialHoldDragFocalPoint = d.localFocalPoint;
      if (_canPress) ffi.cursorModel.updatePan(delta * 2.0, d.localFocalPoint, handleTouch);
      return;
    }
    if (canvasLocked || !d.scale.isFinite || d.scale <= 0) return;
    if (isDesktop || isWebDesktop) {
      final scale = ((d.scale - _scale) * 1000).toInt();
      if (scale != 0 && _canPress) _sendScale(scale);
    } else {
      ffi.canvasModel.updateScale(
          d.scale / _scale, d.localFocalPoint - d.focalPointDelta);
      ffi.canvasModel.panX(d.focalPointDelta.dx);
      ffi.canvasModel.panY(d.focalPointDelta.dy);
    }
    _scale = d.scale;
  }

  void _sendScale(int scale) {
    if (isWeb) return;
    bind.sessionSendPointer(
        sessionId: ffi.sessionId,
        msg: json.encode(
            PointerEventToRust(kPointerEventKindTouch, 'scale', scale).toJson()));
  }

  void onTwoFingerScaleEnd(ScaleEndDetails d) {
    _scale = 1;
    if ((isDesktop || isWebDesktop) && _canPress) _sendScale(0);
  }

  void _scroll(DragUpdateDetails d) {
    if (!_canPress || ffiModel.isPeerAndroid) return;
    final delta = d.delta.dy / 4;
    if (delta == 0 || !delta.isFinite) return;
    if (delta.sign != _mouseScrollIntegral.sign) _mouseScrollIntegral = 0;
    _mouseScrollIntegral += delta;
    if (_mouseScrollIntegral.abs() >= 1) {
      inputModel.scroll(_mouseScrollIntegral.sign.toInt());
      _mouseScrollIntegral = _mouseScrollIntegral.remainder(1);
    }
  }

  Map<Type, GestureRecognizerFactory> makeGestures(BuildContext context) => {
        TapGestureRecognizer:
            GestureRecognizerFactoryWithHandlers<TapGestureRecognizer>(
                () => TapGestureRecognizer(supportedDevices: kTouchBasedDeviceKinds),
                (instance) => instance.onTapUp = onTapUp),
        LongPressGestureRecognizer:
            GestureRecognizerFactoryWithHandlers<LongPressGestureRecognizer>(
                () => LongPressGestureRecognizer(supportedDevices: kTouchBasedDeviceKinds),
                (instance) => instance
                  ..onLongPressDown = onLongPressDown
                  ..onLongPressUp = onLongPressUp
                  ..onLongPress = onLongPress
                  ..onLongPressMoveUpdate = onLongPressMoveUpdate),
        if (!_directMobile)
          RemoteTapPairRecognizer:
              GestureRecognizerFactoryWithHandlers<RemoteTapPairRecognizer>(
                  () => RemoteTapPairRecognizer(),
                  (instance) => instance
                    ..onDoubleTap = handleTouch ? null : onDoubleTap
                    ..onTwoFingerTap = onTwoFingerTap
                    ..onHoldDragStart = handleTouch ? null : onHoldDragStart
                    ..onHoldDragUpdate = onHoldDragUpdate
                    ..onHoldDragCancel = _endHold
                    ..onHoldDragEnd = (_) => _endHold()),
        CustomTouchGestureRecognizer:
            GestureRecognizerFactoryWithHandlers<CustomTouchGestureRecognizer>(
                () => CustomTouchGestureRecognizer(),
                (instance) {
                  instance.onOneFingerPanStart =
                      (d) => onOneFingerPanStart(context, d);
                  instance.onOneFingerPanUpdate = onOneFingerPanUpdate;
                  instance.onOneFingerPanEnd = (_) => _endPan();
                  instance.onOneFingerPanCancel = _endPan;
                  instance.onTwoFingerScaleStart = onTwoFingerScaleStart;
                  instance.onTwoFingerScaleUpdate = onTwoFingerScaleUpdate;
                  instance.onTwoFingerScaleEnd = onTwoFingerScaleEnd;
                  instance.onThreeFingerVerticalDragUpdate = _scroll;
                }),
      };
}

class RawPointerMouseRegion extends StatelessWidget {
  final InputModel inputModel;
  final Widget child;
  final MouseCursor? cursor;
  final PointerEnterEventListener? onEnter;
  final PointerExitEventListener? onExit;
  final PointerDownEventListener? onPointerDown;
  final PointerUpEventListener? onPointerUp;

  RawPointerMouseRegion({
    this.onEnter,
    this.onExit,
    this.cursor,
    this.onPointerDown,
    this.onPointerUp,
    required this.inputModel,
    required this.child,
  });

  @override
  Widget build(BuildContext context) {
    return Listener(
      onPointerHover: inputModel.onPointHoverImage,
      onPointerDown: (evt) {
        onPointerDown?.call(evt);
        inputModel.onPointDownImage(evt);
      },
      onPointerUp: (evt) {
        onPointerUp?.call(evt);
        inputModel.onPointUpImage(evt);
      },
      onPointerCancel: inputModel.onPointCancelImage,
      onPointerMove: inputModel.onPointMoveImage,
      onPointerSignal: inputModel.onPointerSignalImage,
      onPointerPanZoomStart: inputModel.onPointerPanZoomStart,
      onPointerPanZoomUpdate: inputModel.onPointerPanZoomUpdate,
      onPointerPanZoomEnd: inputModel.onPointerPanZoomEnd,
      child: MouseRegion(
        cursor: inputModel.isViewOnly
            ? MouseCursor.defer
            : (cursor ?? MouseCursor.defer),
        onEnter: onEnter,
        onExit: onExit,
        child: child,
      ),
    );
  }
}

class CameraRawPointerMouseRegion extends StatelessWidget {
  final InputModel inputModel;
  final Widget child;
  final PointerEnterEventListener? onEnter;
  final PointerExitEventListener? onExit;
  final PointerDownEventListener? onPointerDown;
  final PointerUpEventListener? onPointerUp;

  CameraRawPointerMouseRegion({
    this.onEnter,
    this.onExit,
    this.onPointerDown,
    this.onPointerUp,
    required this.inputModel,
    required this.child,
  });

  @override
  Widget build(BuildContext context) {
    return Listener(
      onPointerHover: (evt) {
        final offset = evt.position;
        double x = offset.dx;
        double y = max(0.0, offset.dy);
        inputModel.handlePointerDevicePos(
            kPointerEventKindMouse, x, y, true, kMouseEventTypeDefault);
      },
      onPointerDown: (evt) {
        onPointerDown?.call(evt);
      },
      onPointerUp: (evt) {
        onPointerUp?.call(evt);
      },
      child: MouseRegion(
        cursor: MouseCursor.defer,
        onEnter: onEnter,
        onExit: onExit,
        child: child,
      ),
    );
  }
}
