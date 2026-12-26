import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

/// One native stream per engine. New tabs see the current focus immediately.
class LinuxWindowInput extends ValueNotifier<bool> {
  static final current = LinuxWindowInput(
      const EventChannel('org.geodomdesk/window_input_focus')
          .receiveBroadcastStream());

  final Stream<dynamic> _events;
  StreamSubscription<dynamic>? _subscription;

  LinuxWindowInput(this._events) : super(false);

  @override
  void addListener(VoidCallback listener) {
    super.addListener(listener);
    _subscription ??= _events.listen(
      (event) => value = event == true,
      onError: (Object _) => value = false,
      onDone: () => value = false,
    );
  }

  @override
  void removeListener(VoidCallback listener) {
    super.removeListener(listener);
    if (!hasListeners) {
      unawaited(_subscription?.cancel());
      _subscription = null;
      value = false;
    }
  }

  @override
  void dispose() {
    unawaited(_subscription?.cancel());
    super.dispose();
  }
}
