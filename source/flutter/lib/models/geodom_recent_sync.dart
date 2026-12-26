part of 'ab_model.dart';

const _recentSyncAccount = 'geodom-recent-sync-account';
const _recentSyncLocalOwner = 'geodom-recent-sync-local-owner';
const _recentSyncDisabled = 'geodom-recent-sync-disabled';
const _recentSyncRemovals = 'geodom-recent-sync-removals';
const _recentSyncForgotten = 'geodom-recent-sync-forgotten';
const _recentCacheKey = 'geodom-recent-cache';

class RecentPeerSnapshot {
  final Map<String, Peer> peers;
  final int historyFloor;
  final String? version;

  RecentPeerSnapshot._(this.peers, this.historyFloor, this.version);

  static Future<RecentPeerSnapshot?> read(
      Future<dynamic> Function(Map<String, String>) fetchPage,
      {RecentPeerSnapshot? previous}) async {
    String? version;
    final fetched = <String, Peer>{};
    int? expectedTotal;
    const pageSize = 100;
    var maxPages = 100;
    var historyFloor = 0;
    for (var page = 1; page <= maxPages; page++) {
      final since = previous?.version;
      final decoded = await fetchPage({
        'current': '$page',
        'pageSize': '$pageSize',
        'history': '1',
        if (page == 1 && since != null) 'since': since,
      });
      if (decoded is! Map<String, dynamic>) return null;
      final snapshot = decoded['snapshot'];
      if (snapshot != null &&
          (snapshot is! String || !RegExp(r'^[a-f0-9]{32}$').hasMatch(snapshot))) {
        return null;
      }
      if (decoded['unchanged'] == true) {
        return page == 1 && since != null && since == snapshot ? previous : null;
      }
      if (page == 1) {
        version = snapshot as String?;
      } else if (snapshot != version) {
        return null;
      }
      if (decoded['data'] is! List) return null;
      final rows = decoded['data'] as List;
      if (rows.length > pageSize) return null;
      final total = decoded['total'];
      final floor = decoded['history_floor'];
      if (floor is int && floor > historyFloor) historyFloor = floor;
      // Absence acknowledges a deletion. Never infer it from a partial snapshot.
      if (total != null) {
        if (total is! int || total < 0 || total > 400 * pageSize) return null;
        if (expectedTotal != null && total != expectedTotal) return null;
        expectedTotal = total;
        maxPages = (total + pageSize - 1) ~/ pageSize;
      }
      for (final item in rows) {
        if (item is! Map<String, dynamic>) return null;
        final peer = Peer.fromJson(item);
        if (peer.id.isEmpty || fetched.containsKey(peer.id)) return null;
        fetched[peer.id] = peer;
      }
      if (rows.length < pageSize ||
          (expectedTotal != null && fetched.length >= expectedTotal)) {
        if (expectedTotal != null && fetched.length != expectedTotal) return null;
        return RecentPeerSnapshot._(fetched, historyFloor, version);
      }
    }
    return null;
  }
}

// The native options bridge reads synchronously but writes asynchronously.
// Serialize only local read-modify-write operations, never account HTTP traffic.
class RecentLocalWrites {
  Future<void>? _tail;

  Future<T> run<T>(Future<T> Function() action) async {
    final previous = _tail;
    final done = Completer<void>();
    final current = done.future;
    _tail = current;
    try {
      // Even an idle queue starts on a microtask in the caller's zone.
      await previous;
      return await action();
    } finally {
      // A completed future would schedule the next caller in the old zone.
      // Only the last writer can retire the chain.
      if (identical(_tail, current)) _tail = null;
      done.complete();
    }
  }

  static void mark(Map<String, int> pending, Iterable<String> ids, int now) {
    for (final id in ids) {
      final last = pending[id];
      // Distinguish another click in the same millisecond from a late ACK.
      pending[id] = last != null && last >= now ? last + 1 : now;
    }
  }

  static bool confirm(Map<String, int> pending, Map<String, int> sent) {
    final count = pending.length;
    pending.removeWhere((id, revision) => sent[id] == revision);
    return count != pending.length;
  }
}

class GeodomRecentSync with WidgetsBindingObserver {
  GeodomRecentSync(this.model);

  final AbModel model;
  final _writes = RecentLocalWrites();
  final supported = false.obs;
  final syncing = false.obs;
  bool _running = false;
  bool _probing = false;
  bool _paused = false;
  bool _observerRegistered = false;
  int _consecutiveFailures = 0;
  String? _legacyState;
  RecentPeerSnapshot? _confirmed;
  ({String account, String token, Uri base})? _savedFor;

  void _forgetSnapshot() {
    _savedFor = null;
    _confirmed = null;
    _legacyState = null;
  }
  String? _supportToken;
  DateTime _next = DateTime.fromMillisecondsSinceEpoch(0);
  DateTime _nextProbe = DateTime.fromMillisecondsSinceEpoch(0);

  void _ensureObserver() {
    if (_observerRegistered) return;
    try {
      WidgetsBinding.instance.addObserver(this);
      _observerRegistered = true;
    } catch (_) {}
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    final inactive = state == AppLifecycleState.paused ||
        state == AppLifecycleState.hidden ||
        state == AppLifecycleState.detached;
    final resumed = _paused && !inactive;
    _paused = inactive;
    if (resumed && enabled) {
      _next = DateTime.fromMillisecondsSinceEpoch(0);
      schedule();
    }
  }

  String get _account => gFFI.userModel.userName.value;
  String get _token => bind.mainGetLocalOption(key: 'access_token');

  Set<String> get _disabledAccounts {
    try {
      return (jsonDecode(bind.mainGetLocalOption(key: _recentSyncDisabled))
              as List)
          .whereType<String>()
          .toSet();
    } catch (_) {
      return {};
    }
  }

  bool get _canQueue =>
      !kIsWeb &&
      gFFI.userModel.isLogin &&
      _account.isNotEmpty &&
      _token.isNotEmpty &&
      !_disabledAccounts.contains(_account);

  bool get enabled =>
      supported.value &&
      _canQueue &&
      _supportToken != null &&
      _supportToken == _token;

  Future<void> setSupport(bool available, String token) async {
    final account = _account;
    bool current() => token.isNotEmpty && _token == token && _account == account;
    if (!current()) return;
    if (available &&
        (account.isEmpty || !await _writes.run(() => _bindAccount(account, current)))) {
      return;
    }
    if (!current()) return;
    if (available) _ensureObserver();
    if (available && (!supported.value || _supportToken != token)) {
      _consecutiveFailures = 0;
      _next = DateTime.fromMillisecondsSinceEpoch(0);
    }
    if (!available || _supportToken != token) _forgetSnapshot();
    _supportToken = available ? token : null;
    supported.value = available;
  }

  void resetSupport() {
    _supportToken = null;
    supported.value = false;
    _forgetSnapshot();
    _consecutiveFailures = 0;
    _next = DateTime.fromMillisecondsSinceEpoch(0);
    _nextProbe = DateTime.fromMillisecondsSinceEpoch(0);
  }

  Future<void> _resetAccount() {
    resetSupport();
    return _writes.run(_discardCache);
  }

  Future<void> _discardCache() async {
    try {
      await bind.mainSetCommon(key: _recentCacheKey, value: '');
    } catch (_) {
      // Reads require the same account, enabled setting and token. A locked
      // old file must not interrupt logout. Saving a new snapshot still throws.
      debugPrint('Could not discard the previous recent device cache.');
    }
  }

  Future<void> setEnabled(bool value) async {
    final account = _account;
    final token = _token;
    if (account.isEmpty || token.isEmpty || (value && _supportToken != token)) return;
    bool current() => _account == account && _token == token;
    await _writes.run(() async {
      if (!current()) return;
      final disabled = _disabledAccounts;
      if (value) {
        disabled.remove(account);
      } else {
        disabled.add(account);
      }
      await bind.mainSetLocalOption(
          key: _recentSyncDisabled, value: jsonEncode(disabled.toList()));
      if (!current()) return;
      _forgetSnapshot();
      _next = DateTime.fromMillisecondsSinceEpoch(0);
      if (!value) await _discardCache();
    });
    if (!current()) return;
    await bind.mainLoadRecentPeers();
    if (current()) schedule();
  }

  Future<bool> _bindAccount(String account, bool Function() current) async {
    if (!current()) return false;
    final previousOwner = bind.mainGetLocalOption(key: _recentSyncAccount);
    if (bind.mainGetLocalOption(key: _recentSyncLocalOwner).isEmpty) {
      // Only the original directory can own untagged pre-upgrade devices.
      final legacyOwner = previousOwner.isEmpty || previousOwner.startsWith('极点科技：')
          ? account
          : previousOwner;
      if (!legacyOwner.startsWith('极点科技：')) {
        await bind.mainSetLocalOption(key: _recentSyncLocalOwner, value: legacyOwner);
      }
    }
    if (previousOwner != account) {
      if (!current()) return false;
      _forgetSnapshot();
      // The native owner write swaps both offline queues under one lock.
      await _discardCache();
      if (!current()) return false;
      await bind.mainSetLocalOption(key: _recentSyncAccount, value: account);
    }
    return current();
  }

  Map<String, int> _pending(String key) {
    try {
      final value = jsonDecode(bind.mainGetLocalOption(key: key));
      return Map<String, int>.from(value as Map);
    } catch (_) {
      return {};
    }
  }

  // Use the same path for single and bulk deletion. A locked file is
  // retriable locally and must not delete that device on other machines.
  Future<bool> deleteDevices(Iterable<String> ids) async {
    final account = _account;
    final token = _token;
    bool current() => _account == account && _token == token;
    final selected = ids.toSet();
    final removed = <String>[];
    for (final id in selected) {
      if (!current()) return false;
      try {
        await bind.mainRemovePeer(id: id);
        removed.add(id);
      } catch (_) {
        // Finish independent rows and report a partial failure to the UI.
      }
    }
    if (!current()) return false;
    try {
      if (removed.isNotEmpty) await _queue(_recentSyncRemovals, removed);
      return current() && removed.length == selected.length;
    } catch (_) {
      return false;
    } finally {
      if (current()) await bind.mainLoadRecentPeers();
    }
  }

  Future<void> forgetCredential(String id) => _queue(_recentSyncForgotten, [id]);

  Future<void> _queue(String key, Iterable<String> ids) async {
    if (!_canQueue) return;
    final list = ids.where((id) => id.isNotEmpty).toSet();
    if (list.isEmpty) return;
    final account = _account;
    final token = _token;
    final now = DateTime.now().millisecondsSinceEpoch;
    bool current() => _token == token && _account == account && _canQueue;
    await _writes.run(() async {
      if (!current()) return;
      if (bind.mainGetLocalOption(key: _recentSyncAccount) != account &&
          !await _bindAccount(account, current)) return;
      final pending = _pending(key);
      RecentLocalWrites.mark(pending, list, now);
      await bind.mainSetLocalOption(key: key, value: jsonEncode(pending));
    });
    if (current()) schedule(force: true);
  }

  Future<void> _probeSupport() async {
    if (_probing || _paused || kIsWeb || !gFFI.userModel.isLogin) return;
    final token = _token;
    if (token.isEmpty || _account.isEmpty || _supportToken == token) return;
    _probing = true;
    _nextProbe = DateTime.now().add(const Duration(minutes: 5));
    try {
      final api = await bind.mainGetApiServer();
      final base = Uri.parse(api);
      if (base.scheme != 'https' || token != _token) return;
      final prefix = base.path.replaceFirst(RegExp(r'/$'), '');
      final uri = base.replace(path: '$prefix/api/ab/settings');
      final response = await http.post(uri, headers: getHttpHeaders());
      if (token != _token) return;
      if (response.statusCode >= 200 && response.statusCode < 300) {
        final decoded = jsonDecode(decode_http_response(response));
        if (decoded is Map<String, dynamic>) {
          final available = decoded['geodom_recent_store'] == 1 ||
              decoded['geodom_recent_sync'] == 2;
          await setSupport(available, token);
          if (enabled) schedule(force: true);
        }
      }
    } catch (_) {
      // Retry on the next probe interval.
    } finally {
      _probing = false;
    }
  }

  void schedule({bool force = false}) {
    _ensureObserver();
    if (isDesktop && desktopType != DesktopType.main) return;
    if (force) _next = DateTime.fromMillisecondsSinceEpoch(0);
    if (_paused || _running) return;
    if (!enabled) {
      if (_canQueue &&
          _supportToken != _token &&
          (force || !DateTime.now().isBefore(_nextProbe))) {
        unawaited(_probeSupport());
      }
      return;
    }
    if (!force && DateTime.now().isBefore(_next)) {
      return;
    }
    _running = true;
    syncing.value = true;
    _next = DateTime.now().add(const Duration(seconds: 30));
    unawaited(_sync().whenComplete(() {
      _running = false;
      syncing.value = false;
      // Coalesce changes made while the snapshot or confirmation was in flight.
      if (_next.millisecondsSinceEpoch == 0 && enabled) schedule();
    }));
  }

  int _timestamp(String profile) {
    try {
      return (jsonDecode(profile) as Map)['timestamp'] as int;
    } catch (_) {
      return 0;
    }
  }

  bool _isRemoved(String profile) {
    try {
      return (jsonDecode(profile) as Map)['removed'] == true;
    } catch (_) {
      return false;
    }
  }

  Future<RecentPeerSnapshot?> _fetchRecentPeers(http.HttpService service, Uri base,
      Map<String, String> headers, bool Function() current,
      {RecentPeerSnapshot? previous}) {
    final prefix = base.path.replaceFirst(RegExp(r'/$'), '');
    return RecentPeerSnapshot.read((query) async {
      if (!current()) return null;
      final uri = base.replace(path: '$prefix/api/recent/peers', queryParameters: query);
      final response = await service.sendRequest(uri, http.HttpMethod.post,
          headers: headers, body: '{}');
      if (!current() || response.statusCode < 200 || response.statusCode >= 300) {
        return null;
      }
      return jsonDecode(decode_http_response(response));
    }, previous: previous);
  }

  Future<void> _sync() async {
    final account = _account;
    final token = _token;
    bool current() => enabled && _account == account && _token == token;
    final service = http.HttpService(reuseConnection: true);
    var synced = false;
    try {
      final base = Uri.parse(await bind.mainGetApiServer());
      if (token.isEmpty || !current() || base.scheme != 'https') return;
      final headers = getHttpHeaders();
      headers['Content-Type'] = 'application/json';
      final scope = (account: account, token: token, base: base);
      if (_savedFor != scope) _forgetSnapshot();
      final initialList = await _fetchRecentPeers(service, base, headers, current,
          previous: _confirmed);
      if (initialList == null || !current()) return;

      final saved = initialList.peers;
      final pending = _pending(_recentSyncRemovals);
      final forgotten = _pending(_recentSyncForgotten);
      final acknowledged = <String, int>{};
      final verifyRemoved = <String>{};
      final cleared = <String, int>{};
      final verifyCleared = <String>{};
      var wrote = false;
      var failed = false;
      Future<bool> send(Map<String, dynamic> update) async {
        if (!current()) return false;
        final prefix = base.path.replaceFirst(RegExp(r'/$'), '');
        final uri = base.replace(path: '$prefix/api/recent/peer');
        final response = await service.sendRequest(uri, http.HttpMethod.put,
            headers: headers, body: jsonEncode(update));
        if (response.statusCode < 200 || response.statusCode >= 300) {
          return false;
        }
        return _jsonDecodeActionResp(response).isEmpty;
      }

      final raw = await bind.mainLoadRecentPeersForAb(filter: '[]');
      if (!current()) return;
      final records = raw.isEmpty ? const [] : jsonDecode(raw) as List;
      final local = <String, ({Peer peer, int timestamp})>{};
      for (final row in records) {
        if (row is! Map<String, dynamic>) continue;
        final peer = Peer.fromJson(row);
        final timestamp = _timestamp(peer.geodomRecent);
        if (timestamp > 0) local[peer.id] = (peer: peer, timestamp: timestamp);
      }

      for (final entry in pending.entries.take(32)) {
        final remote = saved[entry.key];
        final localTime = local[entry.key]?.timestamp ?? 0;
        if (localTime > entry.value) {
          acknowledged[entry.key] = entry.value;
          continue;
        }
        if (remote == null) {
          acknowledged[entry.key] = entry.value;
          continue;
        }
        final remoteRevision = _timestamp(remote.geodomRecent);
        if (_isRemoved(remote.geodomRecent) && remoteRevision >= entry.value) {
          acknowledged[entry.key] = entry.value;
          continue;
        }
        final now = DateTime.now().millisecondsSinceEpoch;
        if (remoteRevision >= now + 299000) continue;
        final revision = remoteRevision >= entry.value
            ? (remoteRevision >= now ? remoteRevision + 1 : now)
            : entry.value;
        if (await send({
          'id': entry.key,
          'hash': '',
          'geodom_recent':
              jsonEncode({'timestamp': revision, 'removed': true}),
        })) {
          wrote = true;
          acknowledged[entry.key] = entry.value;
          verifyRemoved.add(entry.key);
        } else {
          failed = true;
          break;
        }
      }

      if (!failed) {
        for (final entry in forgotten.entries.take(32)) {
          final record = local[entry.key];
          if (record != null && record.timestamp > entry.value &&
              _savedCredential(record.peer.hash)) {
            cleared[entry.key] = entry.value;
            continue;
          }
          if (verifyRemoved.contains(entry.key)) {
            cleared[entry.key] = entry.value;
            verifyCleared.add(entry.key);
            continue;
          }
          if (pending.containsKey(entry.key) &&
              !acknowledged.containsKey(entry.key)) {
            continue;
          }
          final remote = saved[entry.key];
          if (remote == null) {
            cleared[entry.key] = entry.value;
            continue;
          }
          final remoteRevision = _timestamp(remote.geodomRecent);
          if (remoteRevision >= entry.value &&
              remote.geodomRecentHashPresent &&
              remote.hash.isEmpty) {
            cleared[entry.key] = entry.value;
            continue;
          }
          final profile = <String, dynamic>{};
          if (remoteRevision > 0) {
            profile.addAll(jsonDecode(remote.geodomRecent) as Map<String, dynamic>);
          }
          final now = DateTime.now().millisecondsSinceEpoch;
          if (remoteRevision > now + 299000) continue;
          profile['timestamp'] =
              remoteRevision >= now ? remoteRevision + 1 : now;
          if (await send({
            'id': entry.key,
            'hash': '',
            'geodom_recent': jsonEncode(profile),
          })) {
            wrote = true;
            cleared[entry.key] = entry.value;
            verifyCleared.add(entry.key);
          } else {
            failed = true;
            break;
          }
        }
      }

      var changes = 0;
      if (!failed) {
        for (final record in local.values) {
          if (changes >= 32) break;
          final peer = record.peer;
          final timestamp = record.timestamp;
          // A confirmed delete must not re-upload a stale local row in this pass.
          final removedAt = pending[peer.id];
          if (removedAt != null &&
              (timestamp <= removedAt || !acknowledged.containsKey(peer.id))) continue;
          if (forgotten.containsKey(peer.id) && !cleared.containsKey(peer.id)) continue;
          final previous = saved[peer.id];
          if (previous == null && timestamp <= initialList.historyFloor) continue;
          if (previous != null && timestamp <= _timestamp(previous.geodomRecent))
            continue;
          final update = <String, dynamic>{
            'id': peer.id,
            'username': peer.username,
            'hostname': peer.hostname,
            'platform': peer.platform,
            if (peer.alias.isNotEmpty ||
                (previous != null && previous.geodomRecent.isNotEmpty))
              'alias': peer.alias,
            'geodom_recent': peer.geodomRecent,
            if (timestamp > (forgotten[peer.id] ?? 0) && _savedCredential(peer.hash))
              'hash': peer.hash,
          };
          changes++;
          if (await send(update)) {
            wrote = true;
          } else {
            failed = true;
            break;
          }
        }
      }

      if (!current()) return;
      final latestList = wrote
          ? await _fetchRecentPeers(service, base, headers, current)
          : initialList;
      if (latestList == null || !current()) return;
      final latest = latestList.peers;
      acknowledged.removeWhere((id, _) {
        if (!verifyRemoved.contains(id)) return false;
        final peer = latest[id];
        return peer != null && !_isRemoved(peer.geodomRecent);
      });
      cleared.removeWhere(
          (id, _) => verifyCleared.contains(id) && latest[id]?.hash.isNotEmpty == true);
      final newSnapshot = !identical(latestList, _confirmed);
      if (acknowledged.isNotEmpty || cleared.isNotEmpty || newSnapshot) {
        final cacheJson = newSnapshot
            ? jsonEncode({
                'access_token': token,
                'peers': latest.values
                    .map((e) => {
                          ...e.toCustomJson(includingHash: true),
                          'geodom_recent_hash_present': e.geodomRecentHashPresent,
                        })
                    .toList(),
              })
            : null;
        final reload = await _writes.run(() async {
          if (!current()) return false;
          // Persist the new snapshot before releasing local removal markers.
          // A failed write must leave the old cache hidden on the next launch.
          var changed = false;
          if (cacheJson != null && cacheJson != _legacyState) {
            await bind.mainSetCommon(key: _recentCacheKey, value: cacheJson);
            if (!current()) return false;
            changed = true;
          }
          for (final completed in {
            _recentSyncRemovals: acknowledged,
            _recentSyncForgotten: cleared,
          }.entries) {
            if (completed.value.isEmpty) continue;
            final remaining = _pending(completed.key);
            if (RecentLocalWrites.confirm(remaining, completed.value)) {
              await bind.mainSetLocalOption(
                  key: completed.key, value: jsonEncode(remaining));
              if (!current()) return false;
              changed = true;
            }
          }
          _savedFor = scope;
          _legacyState = latestList.version == null ? cacheJson : null;
          _confirmed = latestList.version == null ? null : latestList;
          return changed;
        });
        if (!current()) return;
        if (reload) await bind.mainLoadRecentPeers();
      }
      if (!failed && current() &&
          ((pending.length > 32 && acknowledged.isNotEmpty) ||
              (forgotten.length > 32 && cleared.isNotEmpty))) {
        _next = DateTime.fromMillisecondsSinceEpoch(0);
      }
      if (!failed) synced = true;
    } catch (_) {
      // Local recent records remain available while the account API is offline.
    } finally {
      service.close();
      if (current()) {
        if (synced) {
          _consecutiveFailures = 0;
          if (_next.millisecondsSinceEpoch != 0) {
            _next = DateTime.now().add(const Duration(seconds: 30));
          }
        } else if (_next.millisecondsSinceEpoch != 0) {
          _consecutiveFailures = (_consecutiveFailures + 1).clamp(1, 4);
          const delays = [30, 60, 120, 300];
          _next = DateTime.now()
              .add(Duration(seconds: delays[_consecutiveFailures - 1]));
        }
      }
    }
  }

  bool _savedCredential(String encoded) {
    if (encoded.length != 44) return false;
    try {
      return base64Decode(encoded).length == 32;
    } on FormatException {
      return false;
    }
  }
}
