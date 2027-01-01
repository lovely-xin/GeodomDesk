part of 'ab_model.dart';

const _recentSyncAccount = 'geodom-recent-sync-account';
const _recentSyncDisabled = 'geodom-recent-sync-disabled';
const _recentSyncRemovals = 'geodom-recent-sync-removals';
const _recentSyncForgotten = 'geodom-recent-sync-forgotten';
const _recentCacheKey = 'geodom-recent-cache';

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

// A move is a single account write. No "id" or profile is sent, so a
// pre-move server cannot interpret this as a normal update or a deletion.
class RecentIdMove {
  final String from;
  final String to;
  final String operation;
  final int base;

  const RecentIdMove(this.from, this.to, this.operation, this.base);

  Map<String, dynamic> get request => {
    'move_from': from,
    'move_to': to,
    'move_id': operation,
    'base_revision': base,
  };

  static const unavailable =
      'Connect to a server that supports editing synced device IDs and try again.';
  static const conflict = 'Device record changed. Sync the list and try again.';
  static const uncertain =
      'Could not confirm the change. Sync the device list before trying again.';
  static const pending =
      'The ID was updated in the cloud. Close active connections and sync this device again.';

  static final _operation = RegExp(
      r'^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$');
  static bool valid(String id) => RegExp(r'^[a-zA-Z0-9_-]{6,64}$').hasMatch(id);

  static RecentIdMove? receipt(RecentPeerSnapshot snapshot, String from) {
    final revision = snapshot.removals[from];
    if (revision == null || !valid(from)) return null;
    final row = jsonDecode(snapshot.peers[from]!.geodomRecent) as Map;
    final to = row['moved_to'];
    final operation = row['move_id'];
    final base = row['move_base'];
    if (to is! String || !valid(to) || to == from ||
        operation is! String || !_operation.hasMatch(operation) ||
        base is! int || base <= 0 || base >= revision ||
        (snapshot.revisions[to] ?? 0) < revision) return null;
    // Older servers can retain the source receipt after deleting and
    // recreating its destination. A later visit is a different record.
    final target = jsonDecode(snapshot.peers[to]!.geodomRecent) as Map;
    final reset = target['reset_at'];
    if (reset is int && reset >= revision) return null;
    return RecentIdMove(from, to, operation, base);
  }

  bool confirmed(RecentPeerSnapshot snapshot) {
    final moved = receipt(snapshot, from);
    return moved?.operation == operation && moved?.to == to &&
        moved?.base == base && !snapshot.removals.containsKey(to);
  }

  // A timeout can mean a lost response. Read the complete snapshot once
  // before deciding, and never replay an uncertain write as a new request.
  Future<String?> submit({
    required RecentPeerSnapshot before,
    required bool Function() current,
    required Future<int> Function(Map<String, dynamic>) write,
    required Future<RecentPeerSnapshot?> Function() read,
    required Future<void> Function(RecentPeerSnapshot) apply,
  }) async {
    if (!current() || !valid(from) || !valid(to) || from == to ||
        !_operation.hasMatch(operation) || base <= 0 ||
        before.revisions[from] != base || before.removals.containsKey(from)) {
      return conflict;
    }
    if (before.peers.containsKey(to)) return 'Already exists';
    var status = 0;
    try {
      status = await write(request);
    } catch (_) {
      // A verified receipt, never the transport alone, establishes success.
    }
    if (!current()) return uncertain;
    if (status == 409) return conflict;
    if (status >= 400 && status < 500 && status != 408) return unavailable;
    RecentPeerSnapshot? after;
    try {
      after = await read();
    } catch (_) {
      return uncertain;
    }
    if (after == null || !current() || !confirmed(after)) return uncertain;
    try {
      await apply(after);
      return current() ? null : pending;
    } catch (_) {
      return pending;
    }
  }
}

class RecentPeerSnapshot {
  final Map<String, Peer> peers;
  late final revisions = peers.map(
      (id, peer) => MapEntry(id, _timestamp(peer.geodomRecent)));
  late final removals = <String, int>{
    for (final entry in peers.entries)
      if (_isRemoved(entry.value.geodomRecent)) entry.key: revisions[entry.key]!,
  };
  final int historyFloor;
  final String? version;

  RecentPeerSnapshot._(this.peers, this.historyFloor, this.version);

  String cache(String token) => jsonEncode({
    'access_token': token,
    'history_floor': historyFloor,
    'peers': peers.values.map((e) => {
      ...e.toCustomJson(includingHash: true),
      'geodom_recent_hash_present': e.geodomRecentHashPresent,
    }).toList(),
  });

  // Resolve consecutive changes while another device was offline. Only
  // follow increasing, complete receipts ending at a live record.
  late final Map<String, String> moves = _moves();

  Map<String, String> _moves() {
    final result = <String, String>{};
    final ids = removals.keys.toList()
      ..sort((a, b) => removals[b]!.compareTo(removals[a]!));
    for (final id in ids) {
      final receipt = RecentIdMove.receipt(this, id);
      if (receipt == null) continue;
      final next = receipt.to;
      if (!removals.containsKey(next)) {
        result[id] = next;
      } else if (removals[next]! > removals[id]! && result.containsKey(next)) {
        result[id] = result[next]!;
      }
    }
    return result;
  }

  // A rename, preference change or credential clear advances the row, not
  // the visit. Legacy writers may leave a marker from a previous revision.
  static int lastVisit(Map<String, dynamic> profile) {
    final revision = profile['timestamp'];
    if (revision is! int || profile['removed'] == true) return 0;
    final marker = profile['visit'];
    if (marker is! Map || marker['revision'] != revision) return revision;
    final at = marker['at'];
    final reset = profile['reset_at'];
    final floor = reset is int && reset > 0 ? reset : 0;
    return at is int && at > floor && at < revision ? at : revision;
  }

  // Another client may have reconnected after this deletion. A newer row
  // alone could just be a rename, so only trust its recorded deletion time.
  bool _coversRemoval(String id, int at) {
    final peer = peers[id];
    if (peer == null) return historyFloor >= at;
    final revision = revisions[id]!;
    if (revision <= 0 || revision < at) return false;
    if (removals.containsKey(id)) return true;
    final reset = (jsonDecode(peer.geodomRecent) as Map)['reset_at'];
    return reset is int && reset >= at && reset < revision;
  }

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
}

class GeodomRecentSync with WidgetsBindingObserver {
  GeodomRecentSync(this.model);

  final AbModel model;
  final _writes = RecentLocalWrites();
  final supported = false.obs;
  final syncing = false.obs;
  bool _supportsMoves = false;
  bool _retryMoves = false;
  Future<void>? _activeSync;
  bool _supportsEdits = false;
  bool _supportsRevisions = false;
  // File timestamps only. A new session checks older files for offline edits,
  // then leaves unchanged profiles encrypted during the regular poll.
  final _reviewed = <String, int>{};
  // A settings write may have a newer mtime than the cloud row. Skip
  // that file only until either the local file or the cloud revision changes.
  final _staleVisits = <String, ({int file, int cloud})>{};
  final _rejected = <(String, String), ({int revision, DateTime retry})>{};
  bool _running = false;
  bool _probing = false;
  bool _paused = false;
  bool _observerRegistered = false;
  int _consecutiveFailures = 0;
  String? _legacyState;
  RecentPeerSnapshot? _confirmed;
  ({String account, String token, Uri base})? _savedFor;

  void _forgetSnapshot() {
    _retryMoves = false;
    _savedFor = null;
    _rejected.clear();
    _reviewed.clear();
    _staleVisits.clear();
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

  String get _account => gFFI.userModel.accountKey;
  Future<void> _storeOption(
          String token, String account, String key, String value) =>
      bind.mainSetCommon(
          key: 'geodom-recent-option',
          value: jsonEncode({
            'expected': token,
            'account': account,
            'key': key,
            'value': value,
          }));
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

  Future<void> setSupport(bool available, String token,
      {bool edits = false, bool revisions = false, bool moves = false}) async {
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
    if (!available || _supportToken != token || _supportsRevisions != (edits && revisions) ||
        _supportsMoves != (edits && revisions && moves)) {
      _forgetSnapshot();
    }
    _supportsEdits = available && edits;
    _supportsRevisions = _supportsEdits && revisions;
    _supportsMoves = _supportsRevisions && moves;
    _supportToken = available ? token : null;
    supported.value = available;
  }

  void resetSupport() {
    _supportsMoves = false;
    _supportsEdits = false;
    _supportsRevisions = false;
    _supportToken = null;
    supported.value = false;
    _forgetSnapshot();
    _consecutiveFailures = 0;
    _next = DateTime.fromMillisecondsSinceEpoch(0);
    _nextProbe = DateTime.fromMillisecondsSinceEpoch(0);
  }

  Future<void> _resetAccount() {
    resetSupport();
    final token = _token;
    return _writes.run(() async {
      if (token == _token) await _discardCache();
    });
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

  Future<void> _reloadDeviceLists() async {
    await Future.wait([bind.mainLoadRecentPeers(), bind.mainLoadFavPeers()]);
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
      try {
        await _storeOption(token, account, _recentSyncDisabled,
            jsonEncode(disabled.toList()));
      } catch (_) {
        if (current()) showToast(translate('Failed'));
        return;
      }
      if (!current()) return;
      _forgetSnapshot();
      _next = DateTime.fromMillisecondsSinceEpoch(0);
      if (!value) await _discardCache();
    });
    if (!current()) return;
    await _reloadDeviceLists();
    if (current()) schedule();
  }

  Future<bool> _bindAccount(String account, bool Function() current) async {
    if (!current()) return false;
    final previousOwner = bind.mainGetLocalOption(key: _recentSyncAccount);
    if (previousOwner != account) {
      if (!current()) return false;
      _forgetSnapshot();
      // The native owner write swaps both offline queues under one lock.
      await _discardCache();
      if (!current()) return false;
      await _storeOption(_token, account, _recentSyncAccount, account);
    }
    return current();
  }

  Map<String, int> _pending(String key) {
    final value = bind.mainGetLocalOption(key: key);
    return value.isEmpty ? {} : Map<String, int>.from(jsonDecode(value) as Map);
  }

  Future<void> _deviceAction(
      String token, String account, String action, List<String> ids,
        {bool sync = false, int? movedAt}) =>
      bind.mainSetCommon(
          key: 'geodom-account-devices',
          value: jsonEncode({
            'expected': token,
            'account': account,
            'action': action,
            'ids': ids,
            'sync': sync,
            if (movedAt != null) 'moved_at': movedAt,
          }));

  Future<bool> editFavorites(Iterable<String> ids, {required bool add}) async {
    final selection = ids.toSet();
    final account = _account;
    final token = _token;
    try {
      if (kIsWeb) {
        final favorites = (await bind.mainGetFav()).toSet();
        if (add) {
          favorites.addAll(selection);
        } else {
          favorites.removeAll(selection);
        }
        if (_account != account || _token != token) return false;
        await bind.mainStoreFav(favs: favorites.toList());
      } else {
        await _deviceAction(token, account,
            add ? 'favorite' : 'unfavorite', selection.toList());
      }
      return _account == account && _token == token;
    } catch (_) {
      return false;
    }
  }

  // Matches PeerConfig::is_recent_id. Host strings, connection parameters
  // and local registration IDs have separate validation and storage.
  bool isDeviceId(String id) => RecentIdMove.valid(id);

  bool get canEditCloudId => enabled && _supportsMoves;

  Future<String?> _moveOnServer(String from, String to, bool favorite,
      String token, String account) async {
    bool current() => canEditCloudId && _token == token && _account == account;
    if (!current()) return RecentIdMove.unavailable;
    // Drain an earlier snapshot (including its queued cache write). Do not
    // let an HTTP result from before this move restore the old device.
    await _activeSync;
    if (!current() || _running) return RecentIdMove.conflict;
    _running = true;
    syncing.value = true;
    final service = http.HttpService(reuseConnection: true);
    try {
      if (_confirmed?.peers.containsKey(from) != true) await _sync();
      if (!current()) return RecentIdMove.unavailable;
      return await _writes.run(() async {
        if (!current()) return RecentIdMove.unavailable;
        final base = Uri.parse(await bind.mainGetApiServer());
        if (base.scheme != 'https' || !current()) return RecentIdMove.unavailable;
        final headers = getHttpHeaders()..['Content-Type'] = 'application/json';
        Future<RecentPeerSnapshot?> read() =>
            _fetchRecentPeers(service, base, headers, current);
        final before = await read();
        if (before == null || !current()) return RecentIdMove.unavailable;
        if (before.peers.containsKey(to)) return 'Already exists';
        final revision = before.revisions[from] ?? 0;
        if (revision <= 0 || before.removals.containsKey(from)) {
          return RecentIdMove.conflict;
        }
        final local = await bind.mainPeerExists(id: from);
        final kind = favorite ? 'favorite' : 'recent';
        final suffix = local ? '' : '-cloud';
        if (!current()) return RecentIdMove.unavailable;
        await _deviceAction(token, account, 'check-$kind$suffix', [from, to], sync: true);
        final prefix = base.path.replaceFirst(RegExp(r'/$'), '');
        final uri = base.replace(path: '$prefix/api/recent/peer');
        final move = RecentIdMove(from, to, const Uuid().v4(), revision);
        return move.submit(
          before: before,
          current: current,
          write: (body) async {
            final response = await service.sendRequest(uri, http.HttpMethod.put,
                headers: headers, body: jsonEncode(body));
            return response.statusCode;
          },
          read: read,
          apply: (after) async {
            await bind.mainSetCommon(key: _recentCacheKey, value: after.cache(token));
            if (!current()) throw StateError('Account changed');
            await _deviceAction(token, account, 'follow-recent$suffix', [from, to],
                sync: true, movedAt: after.removals[from]);
          },
        );
      });
    } finally {
      service.close();
      _running = false;
      syncing.value = false;
      if (current()) {
        _forgetSnapshot();
        schedule(force: true);
      }
    }
  }

  // Reconcile a confirmed account move on another computer or after an
  // interrupted save. Only change an existing favorite/profile. The native
  // guard rejects occupied targets, active sessions and later visits.
  Future<bool> _followMoves(RecentPeerSnapshot snapshot, String token,
      String account, bool Function() current) async {
    var changed = false;
    final moves = snapshot.moves;
    if (moves.isEmpty) return false;
    final favorites = (await bind.mainGetFav()).toSet();
    for (final entry in moves.entries) {
      if (!current()) break;
      final from = entry.key;
      final to = entry.value;
      if (from == gFFI.recentPeersModel.localDeviceId ||
          to == gFFI.recentPeersModel.localDeviceId) continue;
      try {
        final local = await bind.mainPeerExists(id: from);
        if (!local && !favorites.contains(from)) continue;
        if (!current()) break;
        await _deviceAction(token, account,
            local ? 'follow-recent' : 'follow-recent-cloud', [from, to],
            sync: true, movedAt: snapshot.removals[from]);
        changed = true;
      } catch (_) {
        // A busy or read-only profile must not block unrelated records.
        _retryMoves = true;
      }
    }
    return changed;
  }

  Future<String?> replaceDeviceId(String id, String next,
      {required bool favorite}) async {
    if (kIsWeb || !isDeviceId(id) || !isDeviceId(next)) {
      return 'Use 6 to 64 letters, digits, hyphens or underscores.';
    }
    final token = _token;
    final account = _account;
    bool current() => _token == token && _account == account;
    final recent = gFFI.recentPeersModel;
    final favorites = gFFI.favoritePeersModel;
    const failed =
        'This entry cannot be changed. Check that the device is idle and the new ID is available.';
    try {
      if (next == recent.localDeviceId) return 'Invalid ID';
      if (recent.peers.any((p) => p.id == next) ||
          recent.restPeerIds.contains(next) ||
          favorites.peers.any((p) => p.id == next) ||
          (await bind.mainGetFav()).contains(next) ||
          await bind.mainPeerExists(id: next)) {
        return 'Already exists';
      }
      if (!current()) return failed;
      if (_canQueue) {
        final error = await _moveOnServer(id, next, favorite, token, account);
        if (error != null) return error;
      } else {
        final ok = await _changeDevices(
            favorite ? 'replace-favorite' : 'replace-recent', [id, next],
            sync: false);
        if (!ok) return failed;
      }
    } catch (_) {
      return failed;
    }
    // The native commit is durable. A refresh error cannot undo that write.
    if (current()) {
      try {
        await _reloadDeviceLists();
      } catch (_) {
        showToast(translate('Failed'));
      }
    }
    return null;
  }

  Future<bool> deleteDevices(Iterable<String> ids) =>
      _changeDevices('remove', ids.toSet().toList(), sync: true);

  Future<bool> forgetCredential(String id, {bool sync = true}) =>
      _changeDevices('forget', [id], sync: sync);

  // The native batch holds the account lock until the device files and their
  // pending edits agree. A locked row does not prevent other rows from syncing.
  Future<bool> _changeDevices(String action, List<String> ids,
      {required bool sync}) async {
    if (ids.isEmpty) return true;
    final account = _account;
    final token = _token;
    bool current() => _account == account && _token == token;
    var queued = false;
    try {
      if (kIsWeb) {
        for (final id in ids) {
          if (!current()) return false;
          if (action == 'remove') {
            await bind.mainRemovePeer(id: id);
          } else {
            await bind.mainForgetPassword(id: id);
          }
        }
        return current();
      }
      return await _writes.run(() async {
        if (!current()) return false;
        final persist = sync && _canQueue;
        if (persist &&
            bind.mainGetLocalOption(key: _recentSyncAccount) != account &&
            !await _bindAccount(account, current)) return false;
        if (!current()) return false;
        final before = persist && ids.length > 1
            ? bind.mainGetLocalOption(key: _recentSyncRemovals)
            : null;
        try {
          await _deviceAction(token, account, action, ids, sync: persist);
          queued = persist;
        } catch (_) {
          // On partial deletion, sync only if some removals were committed.
          queued = before != null &&
              current() &&
              before != bind.mainGetLocalOption(key: _recentSyncRemovals);
          return false;
        }
        return current();
      });
    } catch (_) {
      return false;
    } finally {
      if (current()) {
        if (queued) schedule(force: true);
        if (action == 'remove') await _reloadDeviceLists();
      }
    }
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
          await setSupport(available, token,
              edits: decoded['geodom_recent_edits'] == 1,
              revisions: decoded['geodom_recent_revisions'] == 1,
              moves: decoded['geodom_recent_move'] == 1);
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
    _activeSync = _sync().whenComplete(() {
      _running = false;
      syncing.value = false;
      // Coalesce changes made while the snapshot or confirmation was in flight.
      if (_next.millisecondsSinceEpoch == 0 && enabled) schedule();
    });
    unawaited(_activeSync);
  }

  List<String> _newerFields(
      Map<String, int> edits, Map<String, dynamic> remote, int revision,
      {int removedAt = 0}) {
    // A row-only writer can keep an old field map when it updates the device.
    final recordedAt = remote['edit_versions_at'];
    final versions = !remote.containsKey('edit_versions_at') || recordedAt == revision
        ? remote['edit_versions']
        : null;
    final protected = remote['edited_fields'];
    final reset = remote['removed'] == true ? revision : remote['reset_at'];
    return edits.keys.where((key) {
      if (key == 'hash' || edits[key]! <= removedAt) return false;
      if (!_supportsRevisions) return edits[key]! > revision;
      if (protected is List && protected.contains(key)) {
        final v = versions is Map ? versions[key] : null;
        if (edits[key]! <= (v is int && v > 0 && v <= revision ? v : revision)) return false;
      }
      return edits[key]! > (reset is int ? reset : 0);
    }).toList();
  }

  void _writeVisit(Map<String, dynamic> profile, int previous, int local) {
    profile.remove('visit');
    if (!_supportsRevisions) return;
    final at = local > previous ? local : previous;
    final revision = profile['timestamp'] as int;
    if (at > 0 && at < revision) {
      profile['visit'] = {'at': at, 'revision': revision};
    }
  }

  int _credentialRevision(Peer? peer, int floor) {
    if (peer == null) return floor;
    try {
      final profile = jsonDecode(peer.geodomRecent) as Map;
      return profile['hash_updated_at'] as int? ?? profile['timestamp'] as int;
    } catch (_) {
      return _timestamp(peer.geodomRecent);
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
      final revisited = <String, int>{};
      final cleared = <String, int>{};
      final verifyCleared = <String>{};
      var wrote = false;
      var failed = false;
      var changedDuringWrite = false;
      var deferred = false;
      final now = DateTime.now();
      _rejected.removeWhere((_, value) => !now.isBefore(value.retry));
      Iterable<MapEntry<String, int>> batch(String action, Map<String, int> queue) =>
          queue.entries.where((entry) =>
              _rejected[(action, entry.key)]?.revision != entry.value).take(32);
      final deletes = batch('remove', pending).toList();
      final forgets = batch('forget', forgotten).toList();
      Future<bool> send(String action, int revision, Map<String, dynamic> update) async {
        if (!current()) return false;
        final prefix = base.path.replaceFirst(RegExp(r'/$'), '');
        final uri = base.replace(path: '$prefix/api/recent/peer');
        final response = await service.sendRequest(uri, http.HttpMethod.put,
            headers: headers, body: jsonEncode(update));
        if (!current()) return false;
        final status = response.statusCode;
        final key = (action, update['id'] as String);
        if (status >= 200 && status < 300 &&
            (response.body.isEmpty || _jsonDecodeActionResp(response).isEmpty)) {
          _rejected.remove(key);
          return true;
        }
        if (status == 409 && _supportsRevisions && saved.containsKey(key.$2)) {
          // Refresh the base now. Retain the action for the next poll.
          changedDuringWrite = true;
          return false;
        }
        if (const {400, 404, 409, 413, 422}.contains(status)) {
          // A bad row or a full account must not block other devices. An
          // actual edit changes the revision and can retry immediately.
          _rejected[key] = (revision: revision, retry: now.add(const Duration(minutes: 5)));
          deferred = true;
        } else {
          // Authentication, throttling and server errors affect the session.
          failed = true;
        }
        return false;
      }

      final known = initialList.revisions;
      _reviewed.removeWhere((id, _) => !known.containsKey(id));
      _staleVisits.removeWhere((id, row) => known[id] != row.cloud);
      final skip = <String, int>{};
      for (final entry in _rejected.entries) {
        final (action, id) = entry.key;
        if (action == 'update' && (_supportsRevisions ||
            entry.value.revision > (known[id] ?? initialList.historyFloor))) {
          skip[id] = entry.value.revision;
        }
      }
      // Defer non-selected actions too. They otherwise occupy the native
      // export window despite being ineligible for an update in this round.
      final ceiling = now.millisecondsSinceEpoch + 300000;
      for (final id in pending.keys.followedBy(forgotten.keys)) {
        skip[id] = ceiling;
      }
      // A clock correction can give a later visit an earlier file timestamp.
      // Match only that exact file and keep queued actions in control.
      final unchanged = <String, int>{
        for (final entry in _staleVisits.entries)
          if (!skip.containsKey(entry.key)) entry.key: entry.value.file,
      };
      // The forget write can have the same mtime as the queued action even
      // when an earlier rename is still outstanding.
      final urgent = <String, int>{
        for (final entry in deletes) entry.key: entry.value,
        for (final entry in forgets) entry.key: 0,
      };
      final raw = await bind.mainLoadRecentPeersForAb(filter: jsonEncode({
        'token': token,
        'account': account,
        'known': skip.isEmpty ? known : {...known, ...skip},
        if (_supportsRevisions)
          'reviewed': skip.isEmpty ? _reviewed : {..._reviewed, ...skip},
        if (unchanged.isNotEmpty) 'unchanged': unchanged,
        'removed': initialList.removals,
        'floor': initialList.historyFloor,
        'urgent': urgent,
      }));
      if (!current() || raw.isEmpty) return;
      final records = jsonDecode(raw) as List;
      final local = <String, ({
        Peer peer,
        int timestamp,
        int visited,
        int legacyOrder,
        Map<String, int> edits,
      })>{};
      for (final row in records) {
        if (row is! Map<String, dynamic>) continue;
        final peer = Peer.fromJson(row);
        final timestamp = _timestamp(peer.geodomRecent);
        if (timestamp <= 0) continue;
        final visited = int.tryParse(row['geodom_visited_at'] as String? ?? '') ?? 0;
        // Urgent actions override the metadata filter, not deletion history.
        final deleted = initialList.removals[peer.id] ??
            (known.containsKey(peer.id) ? 0 : initialList.historyFloor);
        if (deleted > 0 && visited <= deleted) continue;
        final times = row['geodom_edit_times'];
        final edits = times is String
            ? Map<String, int>.from(jsonDecode(times) as Map)
            : const <String, int>{};
        local[peer.id] = (
          peer: peer,
          timestamp: timestamp,
          visited: visited,
          legacyOrder: int.tryParse(row['geodom_legacy_order'] as String? ?? '') ?? 0,
          edits: edits,
        );
      }

      for (final entry in deletes) {
        final remote = saved[entry.key];
        final revisiting = (local[entry.key]?.visited ?? 0) > entry.value;
        if ((remote == null && !revisiting) ||
            initialList._coversRemoval(entry.key, entry.value)) {
          acknowledged[entry.key] = entry.value;
          continue;
        }
        if (revisiting) {
          // A successful reconnect supersedes the removal, but the previous
          // credential and preferences still have to be cleared on the server.
          revisited[entry.key] = entry.value;
          continue;
        }
        final remoteRevision = known[entry.key]!;
        final now = DateTime.now().millisecondsSinceEpoch;
        if (remoteRevision >= now + 299000) continue;
        final revision = remoteRevision >= entry.value
            ? (remoteRevision >= now ? remoteRevision + 1 : now)
            : entry.value;
        if (await send('remove', entry.value, {
          'id': entry.key,
          'hash': '',
          'geodom_recent': jsonEncode({
            'timestamp': revision,
            'removed': true,
            if (_supportsRevisions) 'base_revision': remoteRevision,
          }),
        })) {
          wrote = true;
          acknowledged[entry.key] = entry.value;
          verifyRemoved.add(entry.key);
        } else if (failed) {
          break;
        }
      }

      if (!failed) {
        for (final entry in forgets) {
          final record = local[entry.key];
          if (record != null && (record.edits['hash'] ?? 0) > entry.value &&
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
          if (remote == null || _isRemoved(remote.geodomRecent)) {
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
          final profile = remoteRevision > 0
              ? jsonDecode(remote.geodomRecent) as Map<String, dynamic>
              : <String, dynamic>{};
          final credentialAt = profile['hash_updated_at'];
          // Older servers can supply a credential clock without supporting
          // conditional writes. A later save still supersedes this forget.
          if (credentialAt is int && credentialAt > entry.value) {
            cleared[entry.key] = entry.value;
            continue;
          }
          final now = DateTime.now().millisecondsSinceEpoch;
          if (remoteRevision > now + 299000) continue;
          var revision = remoteRevision >= now ? remoteRevision + 1 : now;
          if (entry.value > revision) revision = entry.value;
          // A second PUT with the original mtime would be stale as soon as
          // the server accepts this clear. Include local edits in the same PUT.
          final fields = <String>[];
          final previousVisit = RecentPeerSnapshot.lastVisit(profile);
          final visited = record != null && record.visited > remoteRevision;
          if (record != null) {
            final source = jsonDecode(record.peer.geodomRecent) as Map<String, dynamic>;
            final newer = _newerFields(record.edits, profile, remoteRevision);
            if (visited) profile.addAll(source);
            for (final key in newer) {
              if (key != 'alias') {
                if (!source.containsKey(key)) continue;
                profile[key] = source[key];
              }
              fields.add(key);
            }
            if (record.timestamp > revision) revision = record.timestamp;
          }
          profile.remove('hash_updated_at');
          profile.remove('edit_fields');
          profile.remove('edit_times');
          profile.remove('removed_at');
          profile.remove('edited_fields');
          profile.remove('edit_versions');
          profile.remove('edit_versions_at');
          profile.remove('reset_at');
          if (_supportsRevisions) profile['base_revision'] = remoteRevision;
          if (_supportsEdits && fields.isNotEmpty) profile['edit_fields'] = fields;
          if (_supportsRevisions) {
            profile['edit_times'] = {
              for (final key in fields) key: record!.edits[key]!,
              'hash': entry.value,
            };
          }
          profile['timestamp'] = revision;
          _writeVisit(profile, previousVisit, record?.visited ?? 0);
          if (await send('forget', entry.value, {
            'id': entry.key,
            'hash': '',
            if (fields.contains('alias')) 'alias': record!.peer.alias,
            if (visited) ...{
              'username': record.peer.username,
              'hostname': record.peer.hostname,
              'platform': record.peer.platform,
            },
            'geodom_recent': jsonEncode(profile),
          })) {
            wrote = true;
            cleared[entry.key] = entry.value;
            verifyCleared.add(entry.key);
          } else if (failed) {
            break;
          }
        }
      }

      var changes = 0;
      var more = false;
      if (!failed) {
        for (final record in local.values) {
          final peer = record.peer;
          final timestamp = record.timestamp;
          // A confirmed delete must not re-upload a stale local row in this pass.
          final removedAt = pending[peer.id];
          final replacing = revisited[peer.id];
          if (removedAt != null &&
              (record.visited <= removedAt ||
                  (replacing == null && !acknowledged.containsKey(peer.id)))) continue;
          if (verifyCleared.contains(peer.id) ||
              (replacing == null && forgotten.containsKey(peer.id) && !cleared.containsKey(peer.id))) continue;
          final previous = saved[peer.id];
          final previousTime = known[peer.id] ?? initialList.historyFloor;
          if (_rejected[('update', peer.id)]?.revision == timestamp) continue;
          final edits = record.edits;
          final remote = previousTime > 0 && previous != null
              ? jsonDecode(previous.geodomRecent) as Map<String, dynamic>
              : const <String, dynamic>{};
          final fields = _newerFields(edits, remote, previousTime,
              removedAt: replacing ?? (previous == null ? initialList.historyFloor : 0));
          // Never reassert a credential on an alias edit, a passive visit or
          // a preference change. Legacy saved access can bootstrap an unknown
          // device only when there is no compacted deletion history.
          final savedAt = edits['hash'] ?? 0;
          final firstSync = previous == null && replacing == null && initialList.historyFloor == 0;
          final bootstrap = firstSync && !forgotten.containsKey(peer.id);
          final credentialAt = _credentialRevision(previous, initialList.historyFloor);
          final reset = remote['reset_at'];
          final restored = _supportsRevisions && reset is int && reset > 0 &&
              reset < previousTime && record.visited <= reset;
          final changed = savedAt > (forgotten[peer.id] ?? 0) && savedAt > (replacing ?? 0) &&
              savedAt > credentialAt && (!restored || savedAt > reset);
          final sendHash = (bootstrap || changed) && _savedCredential(peer.hash);
          // File writes can advance the timestamp without a visit. A timestamp-only
          // update would reorder other clients' lists and hide a later connection.
          final rebase = timestamp <= previousTime;
          final editOnly = rebase || (previous != null && record.visited <= previousTime);
          final previousVisit = RecentPeerSnapshot.lastVisit(remote);
          // A later edit from another host can overtake an offline visit.
          // Report that visit without resending the old host or settings.
          final advancesVisit = _supportsRevisions && previousVisit > 0 &&
              record.visited > previousVisit && record.visited <= previousTime;
          if (editOnly && replacing == null &&
              ((rebase && (!_supportsRevisions || previous == null)) ||
                  (fields.isEmpty && !sendHash && !advancesVisit))) {
            if (timestamp > previousTime) {
              _staleVisits[peer.id] = (file: timestamp, cloud: previousTime);
            } else if (_supportsRevisions) {
              _reviewed[peer.id] = timestamp;
            }
            continue;
          }
          if (changes >= 32) {
            more = true;
            break;
          }

          final source = jsonDecode(peer.geodomRecent) as Map<String, dynamic>;
          final profile = editOnly
              ? <String, dynamic>{
                  'timestamp': timestamp > previousTime ? timestamp : previousTime + 1,
                  for (final key in fields)
                    if (key != 'alias' && source.containsKey(key)) key: source[key],
                }
              : source;
          if (_supportsEdits && fields.isNotEmpty) profile['edit_fields'] = fields;
          if (_supportsRevisions) {
            // A pre-upgrade file time can seed the first display position.
            // It cannot advance an existing row or authorize a return after deletion.
            final order = firstSync && record.visited == 0 ? record.legacyOrder : previousVisit;
            _writeVisit(profile, order, record.visited);
            profile['base_revision'] = previous == null ? 0 : previousTime;
            if (replacing != null) profile['removed_at'] = replacing;
            if (fields.isNotEmpty || (sendHash && savedAt > 0)) {
              profile['edit_times'] = {
                for (final key in fields) key: edits[key]!,
                if (sendHash && savedAt > 0) 'hash': savedAt,
              };
            }
          }
          final update = <String, dynamic>{
            'id': peer.id,
            if (!editOnly) ...{
              'username': peer.username,
              'hostname': peer.hostname,
              'platform': peer.platform,
            },
            if (fields.contains('alias') ||
                (!editOnly && (peer.alias.isNotEmpty || previous != null)))
              'alias': peer.alias,
            'geodom_recent': jsonEncode(profile),
            if (sendHash)
              'hash': peer.hash
            else if (replacing != null && credentialAt <= replacing)
              'hash': '',
          };
          changes++;
          if (await send('update', timestamp, update)) {
            if (_supportsRevisions) _reviewed[peer.id] = timestamp;
            if (replacing != null) acknowledged[peer.id] = replacing;
            wrote = true;
          } else if (failed) {
            break;
          }
        }
      }

      if (!current()) return;
      final latestList = wrote || changedDuringWrite
          ? await _fetchRecentPeers(service, base, headers, current)
          : initialList;
      if (latestList == null || !current()) return;
      final latest = latestList.peers;
      acknowledged.removeWhere((id, at) {
        final peer = latest[id];
        if (revisited.containsKey(id)) {
          if (peer == null) return true;
          if (!_supportsRevisions && !latestList.removals.containsKey(id)) {
            return _timestamp(peer.geodomRecent) < local[id]!.timestamp;
          }
        } else if (!verifyRemoved.contains(id) || peer == null) {
          return false;
        }
        return !latestList._coversRemoval(id, at);
      });
      cleared.removeWhere(
          (id, _) => verifyCleared.contains(id) && latest[id]?.hash.isNotEmpty == true);
      final newSnapshot = !identical(latestList, _confirmed);
      final follow = _supportsMoves && (newSnapshot || _retryMoves);
      if (acknowledged.isNotEmpty || cleared.isNotEmpty || newSnapshot || follow) {
        final cacheJson = newSnapshot ? latestList.cache(token) : null;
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
          if (follow) {
            _retryMoves = false;
            if (await _followMoves(latestList, token, account, current)) changed = true;
            if (!current()) return false;
          }
          if (acknowledged.isNotEmpty || cleared.isNotEmpty) {
            await bind.mainSetCommon(
              key: 'geodom-recent-confirm',
              value: jsonEncode({
                'expected': token,
                'account': account,
                'removed': acknowledged,
                'forgotten': cleared,
              }),
            );
            if (!current()) return false;
            changed = true;
          }
          _savedFor = scope;
          _legacyState = latestList.version == null ? cacheJson : null;
          _confirmed = latestList.version == null ? null : latestList;
          return changed;
        });
        if (!current()) return;
        if (reload) await _reloadDeviceLists();
      }
      if (!failed && current() && (more ||
          (pending.length > 32 && (acknowledged.isNotEmpty || deferred)) ||
          (forgotten.length > 32 && (cleared.isNotEmpty || deferred)))) {
        // Only an advanced confirmation may drive an immediate next batch.
        // A full quota or a no-op server waits for the normal polling timer.
        final advanced = local.entries.any((entry) {
          final confirmed = latestList.revisions[entry.key] ?? 0;
          return confirmed >= entry.value.timestamp &&
              confirmed > (known[entry.key] ?? 0);
        });
        if (advanced || acknowledged.isNotEmpty || cleared.isNotEmpty) {
          _next = DateTime.fromMillisecondsSinceEpoch(0);
        }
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
