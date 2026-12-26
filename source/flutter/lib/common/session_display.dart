import 'dart:async';

/// Zero suspends adaptive capture. An attached virtual display without usable
/// timing still supports input wakeups, at the normal 30 fps ceiling.
int sessionRefreshRate(double hz, {required bool minimized}) {
  if (minimized) return 0;
  final rate = hz.isFinite ? hz.round() : 0;
  return rate >= 10 && rate <= 1000 ? rate : 30;
}

/// One platform inhibit per isolate. Serialize platform calls and coalesce
/// changes while the previous call is in flight. Each page owns its own key.
class SessionWakeLock {
  SessionWakeLock(this._toggle, this._onError);

  final Future<void> Function(bool) _toggle;
  final void Function(Object) _onError;
  final _owners = <Object>{};
  bool _held = false;
  bool _busy = false;

  void request(Object key, bool enabled) {
    if (enabled) {
      _owners.add(key);
    } else {
      _owners.remove(key);
    }
    if (!_busy && _held != _owners.isNotEmpty) unawaited(_apply());
  }

  Future<void> _apply() async {
    _busy = true;
    try {
      var releaseRetried = false;
      while (_held != _owners.isNotEmpty) {
        final wanted = _owners.isNotEmpty;
        try {
          await _toggle(wanted);
          _held = wanted;
        } catch (error) {
          _onError(error);
          // A missing provider must not spin. Retry acquiring on the next
          // request. On last close there may be no next event to release it.
          if (wanted || releaseRetried) break;
          releaseRetried = true;
        }
      }
    } finally {
      _busy = false;
    }
  }
}
