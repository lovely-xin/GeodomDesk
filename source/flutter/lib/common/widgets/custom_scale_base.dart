import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/utils/scale.dart';

abstract class CustomScaleControls<T extends StatefulWidget> extends State<T> {
  FFI get ffi;
  ValueChanged<int>? get onScaleChanged => null;

  late FFI _owner;
  int _scaleValue = pivotPercent;
  double _scalePos = pivotPos;
  late bool Function() _active;
  Timer? _sliderPause;
  bool _ready = false;

  bool get canEdit => _ready && _active();

  int get scaleValue => _scaleValue;
  double get scalePos => _scalePos;

  static const int minPercent = kScaleCustomMinPercent;
  static const int pivotPercent = kScaleCustomPivotPercent;
  static const int maxPercent = kScaleCustomMaxPercent;
  static const double pivotPos = kScaleCustomPivotPos;
  static const double detentEpsilon = kScaleCustomDetentEpsilon;

  int _clampScale(int v) => clampCustomScalePercent(v);

  // Map normalized position [0,1] → percent [5,1000] with 100 at 1/3 width.
  int mapPosToPercent(double p) {
    if (p <= 0.0) return minPercent;
    if (p >= 1.0) return maxPercent;
    if (p <= pivotPos) {
      final q = p / pivotPos; // 0..1
      final v = minPercent + q * (pivotPercent - minPercent);
      return _clampScale(v.round());
    } else {
      final q = (p - pivotPos) / (1.0 - pivotPos); // 0..1
      final v = pivotPercent + q * (maxPercent - pivotPercent);
      return _clampScale(v.round());
    }
  }

  // Map percent [5,1000] → normalized position [0,1]
  double _mapPercentToPos(int percent) {
    final p = _clampScale(percent);
    if (p <= pivotPercent) {
      final q = (p - minPercent) / (pivotPercent - minPercent);
      return q * pivotPos;
    } else {
      final q = (p - pivotPercent) / (maxPercent - pivotPercent);
      return pivotPos + q * (1.0 - pivotPos);
    }
  }

  // Snap normalized position to the pivot when close to it
  double _snapNormalizedPos(double p) {
    if ((p - pivotPos).abs() <= detentEpsilon) return pivotPos;
    if (p < 0.0) return 0.0;
    if (p > 1.0) return 1.0;
    return p;
  }

  @override
  void initState() {
    super.initState();
    _loadScale();
  }

  @override
  void didUpdateWidget(T oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (!_active() || _owner != ffi) {
      _sliderPause?.cancel();
      _sliderPause = null;
      _loadScale();
    }
  }

  Future<void> _loadScale() async {
    _owner = ffi;
    final active = _owner.dialogManager.sessionGuard(sameAttempt: true);
    _active = active;
    _ready = false;
    var percent = pivotPercent;
    try {
      percent = await _owner.canvasModel.readCustomScalePercent();
    } catch (error) {
      debugPrint('Could not load custom scale: $error');
    }
    if (!mounted || _active != active || !active()) return;
    setState(() {
      _scaleValue = percent;
      _scalePos = _mapPercentToPos(percent);
      _ready = true;
    });
  }

  void _save() {
    _sliderPause?.cancel();
    _sliderPause = null;
    if (!canEdit) return;
    unawaited(_owner.canvasModel.saveCustomScalePercent(_scaleValue));
  }

  void nudgeScale(int delta) {
    final next = _clampScale(_scaleValue + delta);
    if (!canEdit || next == _scaleValue) return;
    setState(() {
      _scaleValue = next;
      _scalePos = _mapPercentToPos(next);
    });
    _save();
    if (isMobile) HapticFeedback.selectionClick();
    onScaleChanged?.call(next);
  }

  void onSliderChanged(double value) {
    if (!canEdit) return;
    final snapped = _snapNormalizedPos(value);
    final next = mapPosToPercent(snapped);
    if (next == _scaleValue && snapped == _scalePos) return;
    final changed = next != _scaleValue;
    setState(() {
      _scalePos = snapped;
      _scaleValue = next;
    });
    if (!changed) return;
    _sliderPause?.cancel();
    _sliderPause = Timer(kDebounceCustomScaleDuration, _save);
    onScaleChanged?.call(next);
  }

  void onSliderEnd(double _) {
    if (_sliderPause == null) return;
    _save();
    if (isMobile) HapticFeedback.selectionClick();
  }

  @override
  void dispose() {
    // Dismissing a menu can interrupt a drag before onChangeEnd.
    if (_sliderPause != null) _save();
    super.dispose();
  }
}
