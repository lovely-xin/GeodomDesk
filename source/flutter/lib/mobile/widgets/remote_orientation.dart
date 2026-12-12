import 'dart:async';

import 'package:flutter/widgets.dart';

/// Coalesce repeated layouts while the phone rotates. Each page owns its timer.
class RemoteOrientation {
  Orientation? _orientation;
  Timer? _pending;

  void update(Orientation orientation, VoidCallback onSettled) {
    if (_orientation == orientation) return;
    _orientation = orientation;
    _pending?.cancel();
    _pending = Timer(const Duration(milliseconds: 200), onSettled);
  }

  void dispose() => _pending?.cancel();
}
