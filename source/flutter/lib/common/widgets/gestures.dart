import 'dart:async';

import 'package:flutter/gestures.dart';
import 'package:flutter_hbb/consts.dart' show kTouchBasedDeviceKinds;

/// One continuous contact sequence may acquire more fingers. Releasing
/// fingers after a pinch must not start a new drag on the remaining finger.
class CustomTouchGestureRecognizer extends ScaleGestureRecognizer {
  CustomTouchGestureRecognizer() : super(supportedDevices: kTouchBasedDeviceKinds) {
    onUpdate = _update;
    onEnd = _end;
  }

  GestureDragStartCallback? onOneFingerPanStart;
  GestureDragUpdateCallback? onOneFingerPanUpdate;
  GestureDragEndCallback? onOneFingerPanEnd;
  GestureDragCancelCallback? onOneFingerPanCancel;
  GestureScaleStartCallback? onTwoFingerScaleStart;
  GestureScaleUpdateCallback? onTwoFingerScaleUpdate;
  GestureScaleEndCallback? onTwoFingerScaleEnd;
  GestureDragUpdateCallback? onThreeFingerVerticalDragUpdate;

  int _active = 0;
  int _peak = 0;
  PointerDeviceKind? _kind;

  @override
  void addAllowedPointer(PointerDownEvent event) {
    _kind = event.kind;
    super.addAllowedPointer(event);
  }

  void _update(ScaleUpdateDetails d) {
    final count = d.pointerCount;
    if (count < 1 || count < _peak) return;
    if (count != _active) {
      _end(ScaleEndDetails());
      _peak = _active = count;
      if (count == 1) {
        onOneFingerPanStart?.call(DragStartDetails(
            kind: _kind, localPosition: d.localFocalPoint, globalPosition: d.focalPoint));
      } else if (count == 2) {
        onTwoFingerScaleStart?.call(ScaleStartDetails(
            pointerCount: count, localFocalPoint: d.localFocalPoint,
            focalPoint: d.focalPoint));
      }
    }
    if (count == 2) {
      onTwoFingerScaleUpdate?.call(d);
    } else if (count == 1 || count == 3) {
      final update = count == 1 ? onOneFingerPanUpdate : onThreeFingerVerticalDragUpdate;
      update?.call(DragUpdateDetails(
          globalPosition: d.focalPoint,
          localPosition: d.localFocalPoint,
          delta: d.focalPointDelta));
    }
  }

  void _end(ScaleEndDetails d) {
    final previous = _active;
    _active = 0;
    if (previous == 1) {
      onOneFingerPanEnd?.call(DragEndDetails(velocity: d.velocity));
    } else if (previous == 2) {
      onTwoFingerScaleEnd?.call(d);
    }
  }

  @override
  void didStopTrackingLastPointer(int pointer) {
    super.didStopTrackingLastPointer(pointer);
    _peak = 0;
  }

  @override
  void rejectGesture(int pointer) {
    super.rejectGesture(pointer);
    final previous = _active;
    _active = 0;
    if (previous == 1) onOneFingerPanCancel?.call();
    if (previous == 2) onTwoFingerScaleEnd?.call(ScaleEndDetails());
  }
}

class _Contact {
  _Contact(this.down, this.entry);
  final PointerDownEvent down;
  final GestureArenaEntry entry;
  bool up = false;
}

/// A pair is either two overlapping contacts (right click) or a second
/// tap after release (double click, or tap-and-drag in mouse mode).
/// Only a released pointer waiting for its partner needs an arena hold.
class RemoteTapPairRecognizer extends GestureRecognizer {
  RemoteTapPairRecognizer() : super(supportedDevices: kTouchBasedDeviceKinds);

  GestureTapDownCallback? onDoubleTap;
  GestureTapDownCallback? onTwoFingerTap;
  GestureDragStartCallback? onHoldDragStart;
  GestureDragUpdateCallback? onHoldDragUpdate;
  GestureDragCancelCallback? onHoldDragCancel;
  GestureDragEndCallback? onHoldDragEnd;

  _Contact? _first;
  _Contact? _second;
  int? _held;
  Timer? _deadline;
  bool _overlap = false;
  bool _dragging = false;

  @override
  String get debugDescription => 'remote tap pair';

  @override
  bool isPointerAllowed(PointerDownEvent event) =>
      event.buttons == kPrimaryButton && super.isPointerAllowed(event);

  @override
  void addAllowedPointer(PointerDownEvent event) {
    if (_second != null) {
      _cancel();
      return;
    }
    final first = _first;
    if (first != null) {
      final start = first.down;
      final elapsed = event.timeStamp - start.timeStamp;
      if (event.kind != start.kind) {
        _cancel();
        return;
      }
      if (first.up &&
          (elapsed < kDoubleTapMinTime ||
              (event.position - start.position).distance > kDoubleTapSlop)) {
        _cancel();
      }
    }

    final tracker = _Contact(event,
        GestureBinding.instance.gestureArena.add(event.pointer, this));
    GestureBinding.instance.pointerRouter.addRoute(
        event.pointer, _handle, event.transform);
    if (_first == null) {
      _first = tracker;
      _deadline = Timer(kDoubleTapTimeout, _cancel);
    } else {
      _second = tracker;
      _overlap = !_first!.up;
      if (!_overlap) {
        _deadline?.cancel();
        _deadline = Timer(kDoubleTapTimeout, _beginDrag);
      }
    }
  }

  void _handle(PointerEvent event) {
    final tracker = event.pointer == _first?.down.pointer ? _first : _second;
    if (tracker == null || tracker.up || event.pointer != tracker.down.pointer) return;
    if (event is PointerCancelEvent) {
      _cancel();
    } else if (event is PointerMoveEvent) {
      if (!_dragging &&
          (event.position - tracker.down.position).distance > kDoubleTapTouchSlop) {
        if (_overlap || _second == null) {
          _cancel();
          return;
        }
        _beginDrag();
      }
      if (_dragging) {
        onHoldDragUpdate?.call(DragUpdateDetails(
            globalPosition: event.position,
            localPosition: event.localPosition,
            delta: event.localDelta));
      }
    } else if (event is PointerUpEvent) {
      tracker.up = true;
      GestureBinding.instance.pointerRouter.removeRoute(event.pointer, _handle);
      if (_dragging) {
        _finish(accepted: true);
        onHoldDragEnd?.call(DragEndDetails());
      } else if (_second == null && onDoubleTap == null && onHoldDragStart == null) {
        // Direct touch can send each tap to the peer immediately. Only
        // mouse mode needs to wait for a second tap that could become a drag.
        _cancel();
      } else if (_first!.up && _second?.up == true) {
        final down = _second!.down;
        final callback = _overlap ? onTwoFingerTap : onDoubleTap;
        _finish(accepted: callback != null);
        callback?.call(TapDownDetails(
            globalPosition: down.position,
            localPosition: down.localPosition,
            kind: down.kind));
      } else {
        _held = event.pointer;
        GestureBinding.instance.gestureArena.hold(event.pointer);
        if (_second == null) {
          _deadline?.cancel();
          _deadline = Timer(kDoubleTapTimeout, _cancel);
        }
      }
    }
  }

  void _beginDrag() {
    _deadline?.cancel();
    final start = onHoldDragStart;
    final second = _second;
    if (start == null || second == null || _overlap || second.up) {
      _cancel();
      return;
    }
    _dragging = true;
    _first!.entry.resolve(GestureDisposition.accepted);
    second.entry.resolve(GestureDisposition.accepted);
    _release();
    final d = second.down;
    start(DragStartDetails(
        kind: d.kind, globalPosition: d.position, localPosition: d.localPosition));
  }

  void _release() {
    final pointer = _held;
    _held = null;
    if (pointer != null) GestureBinding.instance.gestureArena.release(pointer);
  }

  void _finish({required bool accepted}) {
    _deadline?.cancel();
    _deadline = null;
    final first = _first;
    final second = _second;
    final dragging = _dragging;
    _first = _second = null;
    _dragging = _overlap = false;
    for (final tracker in [first, second]) {
      if (tracker == null) continue;
      if (!tracker.up) {
        GestureBinding.instance.pointerRouter.removeRoute(tracker.down.pointer, _handle);
      }
      if (!dragging) {
        tracker.entry.resolve(accepted
            ? GestureDisposition.accepted : GestureDisposition.rejected);
      }
    }
    _release();
    if (dragging && !accepted) onHoldDragCancel?.call();
  }

  void _cancel() => _finish(accepted: false);

  @override
  void acceptGesture(int pointer) {}

  @override
  void rejectGesture(int pointer) {
    if (_first?.down.pointer == pointer || _second?.down.pointer == pointer) {
      _cancel();
    }
  }

  @override
  void dispose() {
    _cancel();
    super.dispose();
  }
}
