import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/desktop/widgets/tabbar_widget.dart';
import 'package:flutter_hbb/models/platform_model.dart';

// Match Rust's peer_key for tab lookup. Pass the original ID to FFI.start.
String desktopSessionPeer(String id) {
  final parts = id.split('@');
  var peer = parts.first;
  if (peer.endsWith('/r') || peer.endsWith(r'\r')) {
    peer = peer.substring(0, peer.length - 2);
  }
  return parts.length == 1 ? peer : '$peer@${parts[1].split('?').first}';
}

/// One per reusable file transfer or forwarding window. Rust shares a
/// connection by peer and mode, even when a new view has a different UUID.
class DesktopSessionReleases<K> {
  static const _timeout = Duration(seconds: 3);
  final _releases = <K, ({SessionID id, Future<bool>? pending})>{};

  Future<bool> track(K key, SessionID id, Future<bool> close) {
    final pending = close.onError<Object>((_, __) => false);
    _releases[key] = (id: id, pending: pending);
    return pending.then((released) {
      if (!identical(_releases[key]?.pending, pending)) return released;
      if (released) {
        _releases.remove(key);
      } else {
        // Keep only the UUID. The old page and its credentials can be collected.
        _releases[key] = (id: id, pending: null);
      }
      return released;
    });
  }

  // SessionRegistration has detached the old view already. Native close by
  // desktop UUID is idempotent, including when only the reply was lost.
  Future<bool> _retry(SessionID id) async {
    await bind.sessionClose(sessionId: id);
    return true;
  }

  Future<bool> _wait(K key) {
    final release = _releases[key];
    if (release == null) return Future.value(true);
    final pending =
        release.pending ?? track(key, release.id, _retry(release.id));
    // Bound the UI wait only. A timeout must never clear the native release.
    return pending.timeout(_timeout, onTimeout: () => false);
  }

  Widget afterRelease(K key, Widget page, {required bool Function() isCurrent}) {
    if (!_releases.containsKey(key)) return page;
    var pending = _wait(key);
    return StatefulBuilder(
      key: UniqueKey(),
      builder: (_, setState) => FutureBuilder<bool>(
        future: pending,
        builder: (_, result) {
          if (!isCurrent()) return const SizedBox.shrink();
          if (result.connectionState != ConnectionState.done) {
            return const Center(child: CircularProgressIndicator());
          }
          if (result.data == true) return page;
          return Center(
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                Text(
                  translate(
                      'Could not start this session. Close the previous window and try again.'),
                  textAlign: TextAlign.center,
                ),
                OutlinedButton(
                  onPressed: () {
                    if (!isCurrent()) return;
                    setState(() {
                      pending = _wait(key);
                    });
                  },
                  child: Text(translate('Retry')),
                ),
              ],
            ),
          );
        },
      ),
    );
  }

  Future<void> waitForWindow(
      DesktopTabController tabs, List<Future<void>> closes) async {
    final previous = tabs.pendingWindowClose;
    if (previous != null) closes.add(previous);
    final closing = Future.wait(closes).then<void>((_) {}).timeout(
          _timeout,
          onTimeout: () => debugPrint('Session window cleanup timed out.'),
        );
    tabs.pendingWindowClose = closing;
    try {
      await closing;
    } finally {
      if (identical(tabs.pendingWindowClose, closing)) {
        tabs.pendingWindowClose = null;
      }
    }
  }
}
