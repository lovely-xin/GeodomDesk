import 'dart:async';

/// A mobile page reuses one native ID. A desktop tab can instead hand off an
/// already registered ID to a new window. Only the owner may close the view.
class SessionRegistration {
  SessionRegistration(this._closeNative);

  final Future<void> Function() _closeNative;
  int _epoch = 0;
  bool _active = false;
  bool _owned = false;
  Future<bool>? _closing;

  int get epoch => _epoch;
  bool get ready => _active && _owned;
  bool current(int epoch) => epoch == _epoch && _active;

  void start({
    required String Function() register,
    required void Function(int) onReady,
    required void Function(int) onFailure,
  }) {
    // The replacement can mount before the retiring page's dispose runs.
    if (_owned) unawaited(close(_epoch));
    final epoch = ++_epoch;
    _active = true;
    void attach(bool closed) {
      if (!current(epoch)) return;
      final bool registered;
      try {
        registered = closed && register().isEmpty;
      } on Exception {
        onFailure(epoch);
        return;
      }
      if (!registered) {
        onFailure(epoch);
        return;
      }
      _owned = true;
      onReady(epoch);
    }

    final closing = _closing;
    if (closing == null) {
      attach(true);
    } else {
      unawaited(closing.then(attach));
    }
  }

  void rejectHandoff(int epoch) {
    // An attempted tab move owns nothing if native stream attachment fails.
    if (current(epoch)) _owned = false;
  }

  void detach(int epoch) {
    if (!current(epoch)) return;
    _active = false;
    _owned = false;
  }

  Future<bool> close(int epoch) {
    if (epoch != _epoch) return Future.value(true);
    final owned = _owned;
    detach(epoch);
    if (!owned) return _closing ?? Future.value(true);
    return _closing = Future.sync(_closeNative)
        .then((_) => true, onError: (Object _) => false)
        .whenComplete(() => _closing = null);
  }
}
