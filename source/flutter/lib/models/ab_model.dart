import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart' show kIsWeb;
import 'package:flutter/material.dart';
import 'package:flutter_hbb/common/hbbs/hbbs.dart';
import 'package:flutter_hbb/common/widgets/peers_view.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/peer_model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:get/get.dart';
import 'package:uuid/uuid.dart';
import 'package:bot_toast/bot_toast.dart';

import '../utils/http_service.dart' as http;
import '../common.dart';

part 'geodom_recent_sync.dart';

final syncAbOption = 'sync-ab-with-recent-sessions';
bool shouldSyncAb() {
  return bind.mainGetLocalOption(key: syncAbOption) == 'Y';
}

final sortAbTagsOption = 'sync-ab-tags';
bool shouldSortTags() {
  return bind.mainGetLocalOption(key: sortAbTagsOption) == 'Y';
}

final filterAbTagOption = 'filter-ab-by-intersection';
bool filterAbTagByIntersection() {
  return bind.mainGetLocalOption(key: filterAbTagOption) == 'Y';
}

const _personalAddressBookName = "My address book";
const _legacyAddressBookName = "Legacy address book";

const kUntagged = "Untagged";

// Validate only new names. Existing tags may predate the filter or match its
// translation after a locale change and must still be readable and renamable.
String? abTagNameError(Iterable<String> names,
    {Iterable<String> existing = const []}) {
  if (names.isEmpty) return translate('Can not be empty');
  final untagged = translate(kUntagged).trim();
  for (final raw in names) {
    final name = raw.trim();
    if (name.isEmpty) return translate('Can not be empty');
    if (name == kUntagged || name == untagged || existing.contains(name)) {
      return "$name · ${translate('Already exists')}";
    }
  }
  return null;
}

enum ForcePullAb {
  listAndCurrent,
  current,
}

String get _abToken => bind.mainGetLocalOption(key: 'access_token');
String _sharedBookKey(String guid) => 'shared:$guid';

// All asynchronous requests and cached objects belong to the session that
// created them. An old response (including a 401) cannot affect its successor.
class _AbSession {
  final String token;
  bool active = true;
  _AbSession(this.token);

  bool get current => active && token.isNotEmpty && token == _abToken;

  void check() {
    if (!current) throw StateError('Address book session changed');
  }

  Map<String, String> headers() {
    check();
    return getHttpHeaders();
  }

  Future<http.Response> read(String path,
      {Map<String, String>? query, bool optional = false}) async {
    final base = await bind.mainGetApiServer();
    final uri = Uri.parse('$base/api/ab/$path').replace(queryParameters: query);
    final auth = headers()..['Content-Type'] = 'application/json';
    _setEmptyBody(auth);
    final response = await http.post(uri, headers: auth);
    check();
    if (response.statusCode == 401) {
      await gFFI.userModel.reset(resetOther: true);
    }
    if (response.statusCode != 200 && !(optional && response.statusCode == 404)) {
      throw 'HTTP ${response.statusCode}';
    }
    return response;
  }

  Future<Map<String, dynamic>?> optionalMap(String path) async {
    final response = await read(path, optional: true);
    check();
    if (response.statusCode == 404) return null;
    final data = _jsonDecodeRespMap(decode_http_response(response), response.statusCode);
    if (data['error'] != null) throw data['error'];
    return data;
  }

  Future<List<T>> pages<T>(
    String path,
    T Function(Map<String, dynamic>) parse,
    String Function(T) key, {
    String? guid,
    bool optional = false,
  }) async {
    const size = 100;
    int? total;
    final result = <T>[];
    final keys = <String>{};
    for (int page = 1; ; page++) {
      final response = await read(path, optional: optional && page == 1, query: {
        'current': '$page',
        'pageSize': '$size',
        if (guid != null) 'ab': guid,
      });
      check();
      if (response.statusCode == 404) return result;
      final json = _jsonDecodeRespMap(decode_http_response(response), response.statusCode);
      if (json['error'] != null) throw json['error'];
      final count = json['total'];
      final items = json['data'] ?? (count == 0 ? [] : null);
      if (count is! int || count < 0 || (total != null && count != total) ||
          items is! List || items.length != (count - result.length).clamp(0, size)) {
        throw const FormatException('Incomplete address book page');
      }
      total = count;
      for (final item in items) {
        final entry = parse(item as Map<String, dynamic>);
        final id = key(entry);
        if (id.isEmpty || !keys.add(id)) {
          throw const FormatException('Invalid or repeated address book entry');
        }
        result.add(entry);
      }
      if (result.length == total) return result;
    }
  }
}

class AbModel {
  late final recentDevices = GeodomRecentSync(this);
  final addressbooks = Map<String, BaseAb>.fromEntries([]).obs;
  final RxString _currentName = ''.obs;
  RxString get currentName => _currentName;
  final _dummyAb = DummyAb();
  BaseAb get current => addressbooks[_currentName.value] ?? _dummyAb;
  bool isCurrentBook(BaseAb book) =>
      identical(book, current) && book.sessionActive;

  RxList<Peer> get currentAbPeers => current.peers;
  RxList<String> get currentAbTags => current.tags;

  RxBool get currentAbLoading => current.abLoading;
  bool get currentAbEmpty => current.peers.isEmpty && current.tags.isEmpty;
  final _listPullError = ''.obs;
  RxString get abPullError =>
      _listPullError.value.isNotEmpty ? _listPullError : current.pullError;
  RxString get currentAbPushError => current.pushError;
  RxBool legacyMode = false.obs;

  // Only handles peers add/remove
  final Map<String, VoidCallback> _peerIdUpdateListeners = {};

  final sortTags = shouldSortTags().obs;
  final filterByIntersection = filterAbTagByIntersection().obs;

  var _syncAllFromRecent = true;
  var _syncFromRecentLock = false;
  Timer? _syncTimer;
  var _cacheLoadOnceFlag = false;
  bool get _contentReady =>
      current.initialized &&
      (addressbooks[_personalAddressBookName]?.initialized ?? true);
  var listInitialized = false;
  var _maxPeerOneAb = 0;

  late final Peers peersModel;

  WeakReference<FFI> parent;

  AbModel(this.parent) {
    addressbooks.clear();
    peersModel = Peers(
        name: PeersModelName.addressBook,
        getInitPeers: () => currentAbPeers,
        loadEvent: LoadEvent.addressBook);
    if (!isTest && !kIsWeb && (isMobile || desktopType == DesktopType.main)) {
      _scheduleSync();
    }
  }

  void _scheduleSync() {
    _syncTimer?.cancel();
    _syncTimer = Timer(const Duration(milliseconds: 500), () {
      _syncTimer = Timer.periodic(const Duration(seconds: 3), (_) => _checkSync());
      _checkSync();
    });
  }

  void _checkSync() {
    if (!gFFI.userModel.isLogin) return;
    // Settings can confirm recent sync before the shared-book list finishes.
    // A failed page must not stop retries for the verified recent store.
    if (listInitialized || recentDevices.enabled) recentDevices.schedule();
    if (!listInitialized || desktopType != DesktopType.main || !current.initialized ||
        !current.canWrite()) return;
    unawaited(_syncFromRecent());
  }

  _AbSession? _session;
  _AbSession? _pulling;
  final _cacheWrites = RecentLocalWrites();
  final _labels = <String, String>{};

  void _clearMemory() {
    _session?.active = false;
    _session = null;
    _pulling = null;
    peersModel.clearAccountData();
    addressbooks.clear();
    _labels.clear();
    _currentName.value = '';
    _listPullError.value = '';
    _cacheLoadOnceFlag = false;
    _syncAllFromRecent = true;
    _maxPeerOneAb = 0;
    listInitialized = false;
    legacyMode.value = false;
    recentDevices.resetSupport();
    _callbackPeerUpdate();
  }

  // Another window can replace the account before currentUser responds.
  // Invalidate the old in-memory views without deleting any on-disk cache.
  void discardStaleSession(String token) {
    if (_session != null && _session!.token != token) _clearMemory();
  }

  _AbSession _useSession() {
    final token = _abToken;
    if (_session?.token != token) {
      if (_session != null) _clearMemory();
      _session = _AbSession(token);
    }
    return _session!;
  }

  Future<void> reset() async {
    final token = _abToken;
    _clearMemory();
    await Future.wait([
      recentDevices._resetAccount(),
      _cacheWrites.run(() async {
        if (token == _abToken) await bind.mainClearAb();
      }),
    ]);
    if (token == _abToken) {
      await Future.wait([bind.mainLoadRecentPeers(), bind.mainLoadFavPeers()]);
    }
  }

  void clearPullErrors() {
    _listPullError.value = '';
    current.pullError.value = '';
  }

// #region ab
  /// Pulls the address book data from the server.
  ///
  /// If `force` is `ForcePullAb.listAndCurrent`, the function will pull the list of address books, current address book, and try initialize personal address book.
  /// If `force` is `ForcePullAb.current`, the function will only pull the current address book.
  /// If `quiet` is true, the function will not display any notifications or errors.
  Future<void> pullAb(
      {required ForcePullAb? force, required bool quiet}) async {
    final session = _useSession();
    if (bind.isDisableAb() || !gFFI.userModel.isLogin ||
        gFFI.userModel.networkError.isNotEmpty) return;
    if (!session.current ||
        _pulling == session ||
        (force == null && listInitialized && _contentReady)) {
      return;
    }
    _pulling = session;
    if (!quiet) clearPullErrors();
    try {
      if (!listInitialized || force == ForcePullAb.listAndCurrent) {
        await _pullList(session);
        session.check();
      }
      if (!current.initialized || force != null) {
        await current.pullAb(quiet: quiet);
        session.check();
      }
      final personal = addressbooks[_personalAddressBookName];
      if (!current.isPersonal() && personal != null && !personal.initialized) {
        await personal.pullAb(quiet: quiet);
        session.check();
      }
      _callbackPeerUpdate();
      _saveCache();
      _refreshTab();
    } catch (err) {
      if (!session.current) return;
      if (!quiet) {
        _listPullError.value =
            '${translate('pull_ab_failed_tip')}: ${translate(err.toString())}';
      }
    } finally {
      if (_pulling == session) _pulling = null;
      if (session.current) recentDevices.schedule();
    }
  }

  Future<void> _pullList(_AbSession session) async {
    final personal = await session.optionalMap('personal');
    session.check();
    final guid = personal?['guid'];
    if (personal != null && (guid is! String || guid.isEmpty)) {
      throw const FormatException('Invalid personal address book');
    }
    final next = <String, BaseAb>{};
    if (personal == null) {
      recentDevices.resetSupport();
      next[_legacyAddressBookName] =
          addressbooks[_legacyAddressBookName] ?? LegacyAb._forSession(session);
    } else {
      if (_maxPeerOneAb == 0) {
        final settings = await session.optionalMap('settings');
        session.check();
        await recentDevices.setSupport(
            !kIsWeb && (settings?['geodom_recent_store'] == 1 ||
                settings?['geodom_recent_sync'] == 2) &&
                Uri.parse(await bind.mainGetApiServer()).scheme == 'https',
            session.token, edits: settings?['geodom_recent_edits'] == 1,
                revisions: settings?['geodom_recent_revisions'] == 1,
                moves: settings?['geodom_recent_move'] == 1);
        session.check();
        _maxPeerOneAb = settings?['max_peer_one_ab'] ?? 0;
      }
      final shared = await session.pages<AbProfile>(
          'shared/profiles', AbProfile.fromJson, (book) => book.guid,
          optional: true);
      session.check();
      if (shared.any((book) => book.guid == guid || book.name.isEmpty)) {
        throw const FormatException('Invalid shared address book');
      }
      final profiles = [
        AbProfile(guid, _personalAddressBookName, gFFI.userModel.userName.value,
            null, ShareRule.read.value, null),
        ...shared,
      ];
      for (final profile in profiles) {
        final personal = profile.guid == guid;
        final key = personal ? _personalAddressBookName : _sharedBookKey(profile.guid);
        final old = addressbooks[key];
        if (old != null && old.sharedProfile()?.guid == profile.guid) {
          old.setSharedProfile(profile);
          next[key] = old;
        } else {
          next[key] = Ab._forSession(profile, personal, session);
        }
      }
    }
    legacyMode.value = personal == null;
    _replaceBooks(next);
    if (!listInitialized) trySetCurrentToLast();
    listInitialized = true;
    if (!addressbooks.containsKey(_currentName.value)) {
      _currentName.value = next.keys.first;
    }
  }

  // Use the GUID for selection and writes. A display name is neither unique
  // nor stable, and a shared book can be named like the personal book.
  void _replaceBooks(Map<String, BaseAb> next) {
    final counts = <String, int>{};
    for (final book in next.values) {
      final label = book.sharedProfile()?.name ?? book.name();
      counts[label] = (counts[label] ?? 0) + 1;
    }
    _labels.clear();
    final used = <String>{
      _personalAddressBookName, _legacyAddressBookName,
      translate(_personalAddressBookName), translate(_legacyAddressBookName),
    };
    next.forEach((key, book) {
      final profile = book.sharedProfile();
      if (profile == null || book.isPersonal()) return;
      var label = profile.name;
      if (counts[label] != 1 || used.contains(label)) {
        final owner = profile.owner.isEmpty ? profile.guid : profile.owner;
        label = '$label ($owner)';
      }
      if (!used.add(label)) {
        label = '$label [${profile.guid}]';
        used.add(label);
      }
      _labels[key] = label;
    });
    addressbooks.value = next;
  }

// #endregion

// #region rule
  List<String> addressBooksCanWrite() {
    List<String> list = [];
    addressbooks.forEach((key, value) async {
      if (value.canWrite()) {
        list.add(key);
      }
    });
    return list;
  }

// #endregion

// #region peer
  Future<String?> addIdToCurrent(String id, String alias, String password,
      List<dynamic> tags, String note) async {
    if (current.isLegacy() && note.isNotEmpty) {
      return translate('push_ab_failed_tip');
    }
    if (currentAbPeers.where((element) => element.id == id).isNotEmpty) {
      return "$id already exists in address book ${translatedName(_currentName.value)}";
    }
    Map<String, dynamic> peer = {
      'id': id,
      'alias': alias,
      'tags': tags,
    };
    // avoid set existing password to empty
    if (password.isNotEmpty) {
      peer['password'] = password;
    }
    if (note.isNotEmpty) {
      peer['note'] = note;
    }
    return addPeersTo([peer], _currentName.value);
  }

  // Use Map<String, dynamic> rather than Peer to distinguish between empty and null
  Future<String?> addPeersTo(
    List<Map<String, dynamic>> ps,
    String name,
  ) async {
    final ab = addressbooks[name];
    if (ab == null) {
      return 'no such addressbook: $name';
    }
    // A replacement account can use the very same personal book name.
    bool active() => ab._session.current && identical(addressbooks[name], ab);
    if (!active() || !ab.canWrite()) return translate('push_ab_failed_tip');
    for (var p in ps) {
      ab.removeNonExistentTags(p);
    }
    String? errMsg = await ab.addPeers(ps);
    if (!active()) return translate('push_ab_failed_tip');
    if (!ab.isLegacy()) await ab.pullAb(quiet: true);
    if (!active()) return translate('push_ab_failed_tip');
    if (name == _currentName.value) {
      _refreshTab();
    }
    _syncAllFromRecent = true;
    _saveCache();
    return errMsg;
  }

  Future<bool> _changeBook(Future<bool> Function(BaseAb) change,
      {BaseAb? target}) async {
    final book = target ?? current;
    if (!book.sessionActive || !book.canWrite()) return false;
    final saved = await change(book);
    // Legacy edits are optimistic whole-book writes. After a failed POST,
    // read back the server state before another edit can overwrite it.
    if (!book.isLegacy() || !saved) await book.pullAb(quiet: true);
    if (!book.sessionActive) return false;
    if (book.isLegacy() && saved) book.peers.refresh();
    _saveCache();
    return saved;
  }

  Future<bool> changeTagForPeers(List<String> ids, List<dynamic> tags) =>
      _changeBook((book) => book.changeTagForPeers(ids, tags));

  Future<bool> changeAlias({required String id, required String alias}) =>
      _changeBook((book) => book.changeAlias(id: id, alias: alias));

  Future<bool> changeNote({required String id, required String note}) async {
    final book = current;
    if (!isCurrentBook(book) ||
        book.isLegacy() ||
        !book.canWrite() ||
        !idContainByCurrent(id)) return false;
    if (!await book.changeNote(id: id, note: note) || !isCurrentBook(book)) {
      return false;
    }
    await book.pullAb(quiet: true);
    if (!isCurrentBook(book)) return false;
    book.peers.refresh();
    return true;
  }

  BaseAb? get _ownBook =>
      addressbooks[_personalAddressBookName] ?? addressbooks[_legacyAddressBookName];

  bool get _bookOnline =>
      gFFI.userModel.isLogin &&
      gFFI.userModel.networkError.isEmpty &&
      !bind.isDisableAb();

  bool _canReloadLegacy(BaseAb book) =>
      book.isLegacy() &&
      listInitialized &&
      !book.initialized &&
      !book.abPulling &&
      _pulling == null;

  bool canForgetBookPassword(BaseAb book) =>
      isCurrentBook(book) &&
      identical(book, _ownBook) &&
      _bookOnline &&
      (book.canWrite() || _canReloadLegacy(book));

  // Older servers store recent credentials in the personal book. After a
  // failed upload the local copy is gone, but the same menu must allow retry.
  bool hasRecentBookPassword(String id) {
    if (recentDevices.supported.value) return false;
    final book = _ownBook;
    return book != null &&
        book.sessionActive &&
        book.peers.any((p) => p.id == id && p.hash.isNotEmpty);
  }

  // During a legacy POST the row already looks cleared. A repeated click must
  // join the original operation instead of reporting a local-only success.
  final _legacyForgets =
      <(BaseAb, String, bool), Future<({bool local, bool book})>>{};

  Future<({bool local, bool book})> forgetPeerPassword(String id,
      {required bool fromBook}) {
    final book = _ownBook;
    Future<({bool local, bool book})> forget() async {
      const cancelled = (local: false, book: false);
      var saved = true;
      if (fromBook || hasRecentBookPassword(id)) {
        if (book == null) return cancelled;
        final account = gFFI.userModel.accountKey;
        bool current() =>
            book.sessionActive &&
            identical(_ownBook, book) &&
            gFFI.userModel.accountKey == account &&
            (!fromBook || isCurrentBook(book));
        if (!current()) return cancelled;
        // After both a failed POST and a failed readback the displayed rows
        // are useful for retry, but never for a whole-book write.
        if (_bookOnline && _canReloadLegacy(book)) {
          await book.pullAb(quiet: true);
          if (!current()) return cancelled;
        }
        if (fromBook || !recentDevices.supported.value) {
          if (!_bookOnline || !book.canWrite()) {
            if (fromBook) return cancelled;
            saved = false;
          } else {
            saved = await changePersonalHashPassword(id, '');
            if (!current()) return cancelled;
          }
        }
      }
      final local = await recentDevices.forgetCredential(id, sync: !fromBook);
      return (local: local, book: saved);
    }

    if (book == null || !book.isLegacy() || !book.sessionActive) return forget();
    final key = (book, id, fromBook);
    return _legacyForgets.putIfAbsent(key, () => forget().whenComplete(() {
          _legacyForgets.remove(key);
        }));
  }

  Future<bool> changePersonalHashPassword(String id, String hash) async {
    final book = _ownBook;
    if (book == null) return false;
    return _changeBook((ab) => ab.changePersonalHashPassword(id, hash),
        target: book);
  }

  Future<bool> changeSharedPassword(
      String abName, String id, String password) async {
    final ab = addressbooks[abName];
    if (ab == null) return false;
    final ret = await ab.changeSharedPassword(id, password);
    await ab.pullAb(quiet: true);
    return ret;
  }

  Future<bool> deletePeers(List<String> ids) async {
    final book = current;
    final saved = await _changeBook((ab) => ab.deletePeers(ids));
    if (!isCurrentBook(book)) return saved;
    _refreshTab();
    _callbackPeerUpdate();
    if (saved && book.isLegacy()) unawaited(_checkLegacySync(book, ids));
    return saved;
  }

  Future<void> _checkLegacySync(BaseAb book, List<String> ids) async {
    bool enabled() =>
        isCurrentBook(book) && !recentDevices.supported.value && shouldSyncAb();
    if (!enabled()) return;
    try {
      for (final id in ids) {
        final exists = await bind.mainPeerExists(id: id);
        if (!enabled()) return;
        if (!exists) continue;
        BotToast.showText(
            contentColor: Colors.lightBlue,
            text: translate('synced_peer_readded_tip'));
        _syncAllFromRecent = true;
        return;
      }
    } catch (error) {
      debugPrint('Recent peer lookup failed (${error.runtimeType})');
    }
  }

// #endregion

// #region tags
  Future<bool> addTags(List<String> tagList) async {
    if (abTagNameError(tagList) != null) return false;
    return _changeBook((book) => book.addTags(tagList, {}));
  }

  Future<bool> renameTag(String oldTag, String newTag) async {
    if (abTagNameError([newTag], existing: currentAbTags) != null) return false;
    return _changeBook((book) async {
      if (!await book.renameTag(oldTag, newTag)) return false;
      final index = book.selectedTags.indexOf(oldTag);
      if (index >= 0) book.selectedTags[index] = newTag;
      return true;
    });
  }

  Future<bool> setTagColor(String tag, Color color) =>
      _changeBook((book) => book.setTagColor(tag, color));

  Future<bool> deleteTag(String tag) {
    return _changeBook((book) async {
      if (!await book.deleteTag(tag)) return false;
      book.selectedTags.remove(tag);
      return true;
    });
  }

// #endregion

// #region sync from recent
  Future<void> _syncFromRecent({bool push = true}) async {
    if (_syncFromRecentLock) return;
    _syncFromRecentLock = true;
    try {
      await _syncFromRecentWithoutLock(push: push);
    } finally {
      _syncFromRecentLock = false;
    }
  }

  Future<void> _syncFromRecentWithoutLock({bool push = true}) async {
    Future<List<Peer>> getRecentPeers() async {
      try {
        List<String> filteredPeerIDs;
        if (_syncAllFromRecent) {
          _syncAllFromRecent = false;
          filteredPeerIDs = [];
        } else {
          final new_stored_str = await bind.mainGetNewStoredPeers();
          if (new_stored_str.isEmpty) return [];
          filteredPeerIDs = (jsonDecode(new_stored_str) as List<dynamic>)
              .map((e) => e.toString())
              .toList();
          if (filteredPeerIDs.isEmpty) return [];
        }
        final loadStr = await bind.mainLoadRecentPeersForAb(
            filter: jsonEncode(filteredPeerIDs));
        if (loadStr.isEmpty) {
          return [];
        }
        List<dynamic> mapPeers = jsonDecode(loadStr);
        List<Peer> recents = List.empty(growable: true);
        for (var m in mapPeers) {
          if (m is Map<String, dynamic>) {
            recents.add(Peer.fromJson(m));
          }
        }
        return recents;
      } catch (e) {
        debugPrint('getRecentPeers: $e');
      }
      return [];
    }

    try {
      if (recentDevices.supported.value || !shouldSyncAb()) return;
      final book = current;
      final recents = await getRecentPeers();
      if (!identical(book, current) || !book._session.current ||
          recentDevices.supported.value || recents.isEmpty) return;
      debugPrint("sync from recent, len: ${recents.length}");
      if (current.canWrite() && current.initialized) {
        await current.syncFromRecent(recents);
      }
    } catch (e) {
      debugPrint('_syncFromRecentWithoutLock: $e');
    }
  }

  void setShouldAsync(bool v) async {
    await bind.mainSetLocalOption(
        key: syncAbOption, value: v ? 'Y' : defaultOptionNo);
    _syncAllFromRecent = true;
    if (_syncTimer != null) _scheduleSync();
  }

// #endregion

// #region cache
  void _saveCache() {
    final session = _session;
    if (session == null || !session.current || !_contentReady) return;
    unawaited(_cacheWrites.run(() async {
      if (!session.current || !_contentReady) return;
      try {
        await bind.mainSaveAb(json: jsonEncode({
          'access_token': session.token,
          'ab_entries': _serializeCache(),
        }));
      } catch (e) {
        debugPrint('Could not save address book cache (${e.runtimeType})');
      }
    }));
  }

  List<dynamic> _serializeCache() {
    final entries = [];
    addressbooks.forEach((key, value) {
      if (!value.isPersonal() && key != current.name()) return;
      final profile = value.sharedProfile();
      entries.add({
        'guid': profile?.guid ?? '',
        'name': key,
        if (!value.isPersonal()) ...{
          'display_name': profile?.name ?? '',
          'owner': profile?.owner ?? '',
        },
        'tags': value.tags,
        'peers': value.peers
            .map((e) => e.toCustomJson(includingHash: value.isPersonal()))
            .toList(),
        'tag_colors': jsonEncode(value.tagColors),
      });
    });
    return entries;
  }

  void trySetCurrentToLast() {
    final name = bind.getLocalFlutterOption(k: kOptionCurrentAbName);
    if (addressbooks.containsKey(name)) {
      _currentName.value = name;
    } else if (_currentName.value.isEmpty && name.isNotEmpty) {
      // Old clients persisted the display name. Only migrate an unambiguous
      // selection. A previously resolved GUID always takes precedence.
      final matching = addressbooks.entries
          .where((e) => e.value.sharedProfile()?.name == name);
      if (matching.length == 1) _currentName.value = matching.first.key;
    }
  }

  Future<void> loadCache() async {
    try {
      final session = _useSession();
      if (!session.current || _cacheLoadOnceFlag || currentAbLoading.value ||
          listInitialized || _pulling != null) return;
      _cacheLoadOnceFlag = true;
      final cache = await bind.mainLoadAb();
      if (!session.current || currentAbLoading.value ||
          listInitialized || _pulling != null || cache.isEmpty) return;
      final data = jsonDecode(cache);
      if (data is! Map || data['access_token'] != session.token) return;
      _deserializeCache(data['ab_entries'], session);
    } catch (e) {
      debugPrint('Could not load address book cache (${e.runtimeType})');
    }
  }

  void _deserializeCache(dynamic entries, _AbSession session) {
    if (entries is! List || entries.isEmpty) return;
    final next = <String, BaseAb>{};
    for (final entry in entries) {
      if (entry is! Map<String, dynamic>) return;
      final guid = entry['guid'];
      final name = entry['name'];
      final BaseAb ab;
      if (name == _legacyAddressBookName) {
        ab = LegacyAb._forSession(session);
      } else {
        if (name is! String || guid is! String || guid.isEmpty) return;
        final display = entry['display_name'];
        final label = display is String && display.isNotEmpty ? display : name;
        final profile = AbProfile(
            guid, label, entry['owner'] ?? '', '', ShareRule.read.value, null);
        ab = Ab._forSession(profile, name == _personalAddressBookName, session);
      }
      if (next.containsKey(ab.name())) return;
      next[ab.name()] = ab;
      if (entry['tags'] is List) {
        ab.tags.value = (entry['tags'] as List).cast<String>().toList();
      }
      if (entry['peers'] is List) {
        ab.peers.value = (entry['peers'] as List)
            .map((peer) => Peer.fromJson(peer)).toList();
      }
      if (entry['tag_colors'] is String && entry['tag_colors'].isNotEmpty) {
        ab.tagColors.value = Map<String, int>.from(jsonDecode(entry['tag_colors']));
      }
    }
    // Cache restore is an in-memory operation. Logout also removes files and
    // resets recent synchronization and must never be invoked from here.
    _replaceBooks(next);
    legacyMode.value = next.containsKey(_legacyAddressBookName);
    trySetCurrentToLast();
    if (!next.containsKey(_currentName.value)) _currentName.value = next.keys.first;
    _callbackPeerUpdate();
  }

// #endregion

// #region tools
  Peer? find(String id) {
    return currentAbPeers.firstWhereOrNull((e) => e.id == id);
  }

  bool idContainByCurrent(String id) {
    return currentAbPeers.where((element) => element.id == id).isNotEmpty;
  }

  bool matchesTagFilter(List<dynamic> tags) {
    final book = current;
    final selected = book.selectedTags;
    if (selected.isEmpty) return !book.includeUntagged.value || tags.isEmpty;
    if (tags.isEmpty) return book.includeUntagged.value;
    return filterByIntersection.value
        ? selected.every(tags.contains)
        : selected.any(tags.contains);
  }

  void unsetSelectedTags() {
    final book = current;
    book.selectedTags.clear();
    book.includeUntagged.value = false;
  }

  List<dynamic> getPeerTags(String id) {
    final it = currentAbPeers.where((p0) => p0.id == id);
    if (it.isEmpty) {
      return [];
    } else {
      return it.first.tags;
    }
  }

  String getPeerNote(String id) {
    final it = currentAbPeers.where((p0) => p0.id == id);
    if (it.isEmpty) {
      return '';
    } else {
      return it.first.note;
    }
  }

  Color getCurrentAbTagColor(String tag) {
    int? colorValue = current.tagColors[tag];
    if (colorValue != null) {
      return Color(colorValue);
    }
    return str2color2(tag, existing: current.tagColors.values.toList());
  }

  List<String> addressBookNames() {
    return addressbooks.keys.toList();
  }

  String personalAddressBookName() {
    return _personalAddressBookName;
  }

  Future<void> setCurrentName(String name) async {
    final oldName = _currentName.value;
    if (addressbooks.containsKey(name)) {
      _currentName.value = name;
    } else {
      if (addressbooks.containsKey(_personalAddressBookName)) {
        _currentName.value = _personalAddressBookName;
      } else if (addressbooks.containsKey(_legacyAddressBookName)) {
        _currentName.value = _legacyAddressBookName;
      } else {
        _currentName.value = '';
      }
    }
    final selected = current;
    if (!selected.initialized) await selected.pullAb(quiet: false);
    if (!identical(selected, current) || !selected._session.current) return;
    _refreshTab();
    if (oldName != _currentName.value) {
      _syncAllFromRecent = true;
      _saveCache();
    }
  }

  bool isCurrentAbFull(bool warn) {
    final res = current.isFull();
    if (res && warn) {
      BotToast.showText(
          contentColor: Colors.red, text: translate('exceed_max_devices'));
    }
    return res;
  }

  void _refreshTab() {
    platformFFI.tryHandle({'name': LoadEvent.addressBook});
  }

  List<String> idExistIn(String id) {
    List<String> v = [];
    addressbooks.forEach((key, value) {
      if (value.peers.any((e) => e.id == id)) {
        v.add(key);
      }
    });
    return v;
  }

  List<Peer> allPeers() {
    if (_session?.current != true) return [];
    List<Peer> v = [];
    addressbooks.forEach((key, value) {
      v.addAll(value.peers.map((e) => Peer.copy(e)).toList());
    });
    return v;
  }

  String translatedName(String name) {
    if (name == _personalAddressBookName || name == _legacyAddressBookName) {
      return translate(name);
    } else {
      return _labels[name] ?? name;
    }
  }

  void _callbackPeerUpdate() {
    for (var listener in _peerIdUpdateListeners.values) {
      listener();
    }
  }

  void addPeerUpdateListener(String key, VoidCallback listener) {
    _peerIdUpdateListeners[key] = listener;
  }

  void removePeerUpdateListener(String key) {
    _peerIdUpdateListeners.remove(key);
  }

  String? getdefaultSharedPassword() {
    if (current.isPersonal()) {
      return null;
    }
    final profile = current.sharedProfile();
    if (profile == null) {
      return null;
    }
    try {
      if (profile.info is Map) {
        final password = (profile.info as Map)['password'];
        if (password is String && password.isNotEmpty) {
          return password;
        }
      }
      return null;
    } catch (e) {
      debugPrint("getdefaultSharedPassword: $e");
      return null;
    }
  }

// #endregion
}

abstract class BaseAb {
  final _AbSession _session;
  bool get sessionActive => _session.current;
  BaseAb() : _session = _AbSession(_abToken);
  BaseAb._forSession(this._session);

  final peers = List<Peer>.empty(growable: true).obs;
  final RxList<String> tags = <String>[].obs;
  final RxMap<String, int> tagColors = Map<String, int>.fromEntries([]).obs;
  final selectedTags = <String>[].obs;
  // Older books can contain a real tag with the same name as the filter.
  final includeUntagged = false.obs;

  final pullError = "".obs;
  final pushError = "".obs;
  final abLoading = false
      .obs; // Indicates whether the UI should show a loading state for the address book.
  var abPulling =
      false; // Tracks whether a pull operation is currently in progress to prevent concurrent pulls. Unlike abLoading, this is not tied to UI updates.
  final _initialized = false.obs;
  bool get initialized => _initialized.value;

  String name();

  bool isPersonal() {
    return name() == _personalAddressBookName ||
        name() == _legacyAddressBookName;
  }

  bool isLegacy() {
    return name() == _legacyAddressBookName;
  }

  Future<void> pullAb({quiet = false}) async {
    if (abPulling || !_session.current) return;
    abPulling = true;
    _initialized.value = false;
    if (!quiet) {
      abLoading.value = true;
      pullError.value = "";
    }
    debugPrint("pull ab \"${name()}\"");
    try {
      _initialized.value = await pullAbImpl(quiet: quiet);
    } catch (e) {
      debugPrint("Error occurred while pulling address book: $e");
    } finally {
      abLoading.value = false;
      abPulling = false;
    }
  }

  Future<bool> pullAbImpl({quiet = false});

  Future<String?> addPeers(List<Map<String, dynamic>> ps);
  removeHash(Map<String, dynamic> p) {
    p.remove('hash');
  }

  removePassword(Map<String, dynamic> p) {
    p.remove('password');
  }

  removeNonExistentTags(Map<String, dynamic> p) {
    try {
      final oldTags = p.remove('tags');
      if (oldTags is List) {
        final newTags = oldTags.where((e) => tagContainBy(e)).toList();
        p['tags'] = newTags;
      }
    } catch (e) {
      print("removeNonExistentTags: $e");
    }
  }

  Future<bool> changeTagForPeers(List<String> ids, List<dynamic> tags);

  Future<bool> changeAlias({required String id, required String alias});

  Future<bool> changeNote({required String id, required String note});

  Future<bool> changePersonalHashPassword(String id, String hash);

  Future<bool> changeSharedPassword(String id, String password);

  Future<bool> deletePeers(List<String> ids);

  Future<bool> addTags(List<String> tagList, Map<String, int> tagColorMap);

  bool tagContainBy(String tag) {
    return tags.where((element) => element == tag).isNotEmpty;
  }

  Future<bool> renameTag(String oldTag, String newTag);

  Future<bool> setTagColor(String tag, Color color);

  Future<bool> deleteTag(String tag);

  bool isFull();

  void setSharedProfile(AbProfile profile);

  AbProfile? sharedProfile();

  bool canWrite();

  bool fullControl();

  Future<void> syncFromRecent(List<Peer> recents);
}

class LegacyAb extends BaseAb {
  bool get emtpy => peers.isEmpty && tags.isEmpty;
  // licensedDevices is obtained from personal ab, shared ab restrict it in server
  var licensedDevices = 0;

  LegacyAb();
  LegacyAb._forSession(_AbSession session) : super._forSession(session);

  @override
  AbProfile? sharedProfile() {
    return null;
  }

  @override
  void setSharedProfile(AbProfile? profile) {}

  // A legacy POST replaces every peer. Cached or partially loaded data is
  // useful for display, but cannot be the basis for an edit.
  @override
  bool canWrite() {
    return initialized && _session.current;
  }

  @override
  bool fullControl() {
    return canWrite();
  }

  @override
  bool isFull() {
    return licensedDevices > 0 && peers.length >= licensedDevices;
  }

  @override
  String name() {
    return _legacyAddressBookName;
  }

  @override
  Future<bool> pullAbImpl({quiet = false}) async {
    bool ret = false;
    final api = "${await bind.mainGetApiServer()}/api/ab";
    int? statusCode;
    try {
      var authHeaders = _session.headers();
      authHeaders['Content-Type'] = "application/json";
      authHeaders['Accept-Encoding'] = "gzip";
      final resp = await http.get(Uri.parse(api), headers: authHeaders);
      _session.check();
      statusCode = resp.statusCode;
      if (statusCode != 200) throw 'HTTP $statusCode';
      if (resp.body.toLowerCase() == "null") {
        ret = true;
        // normal reply, empty ab return null
        tags.clear();
        tagColors.clear();
        peers.clear();
      } else {
        Map<String, dynamic> json =
            _jsonDecodeRespMap(decode_http_response(resp), resp.statusCode);
        if (json.containsKey('error')) {
          throw json['error'];
        }
        _deserialize(jsonDecode(json['data']));
        final limit = json['licensed_devices'];
        if (limit is int) licensedDevices = limit;
        ret = true;
      }
    } catch (err) {
      if (!quiet) {
        pullError.value =
            '${translate('pull_ab_failed_tip')}: ${translate(err.toString())}';
      }
    } finally {
      if (_session.current && statusCode == 401) {
        await gFFI.userModel.reset(resetOther: true);
      }
    }
    return ret;
  }

  Future<bool> pushAb(
      {bool toastIfFail = true, bool toastIfSucc = true}) async {
    debugPrint("pushAb: toastIfFail:$toastIfFail, toastIfSucc:$toastIfSucc");
    if (!gFFI.userModel.isLogin || !canWrite()) return false;
    pushError.value = '';
    bool ret = false;
    try {
      //https: //stackoverflow.com/questions/68249333/flutter-getx-updating-item-in-children-list-is-not-reactive
      peers.refresh();
      final api = "${await bind.mainGetApiServer()}/api/ab";
      if (!canWrite()) return false;
      var authHeaders = _session.headers();
      authHeaders['Content-Type'] = "application/json";
      final body = jsonEncode({"data": jsonEncode(_serialize())});
      http.Response resp =
          await http.post(Uri.parse(api), headers: authHeaders, body: body);
      _session.check();
      if (resp.statusCode == 200 &&
          (resp.body.isEmpty || resp.body.toLowerCase() == 'null')) {
        ret = true;
      } else {
        Map<String, dynamic> json =
            _jsonDecodeRespMap(decode_http_response(resp), resp.statusCode);
        if (json.containsKey('error')) {
          throw json['error'];
        } else if (resp.statusCode == 200) {
          ret = true;
        } else {
          throw 'HTTP ${resp.statusCode}';
        }
      }
    } catch (e) {
      if (!_session.current) return false;
      pushError.value =
          '${translate('push_ab_failed_tip')}: ${translate(e.toString())}';
    }

    if (!ret && toastIfFail) {
      BotToast.showText(contentColor: Colors.red, text: pushError.value);
    }
    if (ret && toastIfSucc) {
      showToast(translate('Successful'));
    }
    return ret;
  }

// #region Peer
  @override
  Future<String?> addPeers(List<Map<String, dynamic>> ps) async {
    if (!canWrite()) return translate('push_ab_failed_tip');
    final added = Map<Peer, Peer>.identity();
    bool full = false;
    for (var p in ps) {
      if (!isFull()) {
        // Neither field can be saved by the legacy whole-book serializer.
        p.remove('password');
        p.remove('note');
        final index = peers.indexWhere((e) => e.id == p['id']);
        if (index >= 0) {
          _merge(Peer.fromJson(p), peers[index]);
          _mergePeerFromGroup(peers[index]);
        } else {
          final peer = Peer.fromJson(p);
          added[peer] = Peer.copy(peer);
          peers.add(peer);
        }
      } else {
        full = true;
        break;
      }
    }
    if (!await pushAb()) {
      // Keep concurrent edits and refreshed rows, even if their IDs match.
      peers.removeWhere((peer) => added[peer]?.equal(peer) ?? false);
      return translate('push_ab_failed_tip');
    } else if (full) {
      return translate("exceed_max_devices");
    } else {
      return null;
    }
  }

  _mergePeerFromGroup(Peer p) {
    final g = gFFI.groupModel.peers.firstWhereOrNull((e) => p.id == e.id);
    if (g == null) return;
    if (p.username.isEmpty) {
      p.username = g.username;
    }
    if (p.hostname.isEmpty) {
      p.hostname = g.hostname;
    }
    if (p.platform.isEmpty) {
      p.platform = g.platform;
    }
  }

  @override
  Future<bool> changeTagForPeers(List<String> ids, List<dynamic> tags) async {
    if (!canWrite()) return false;
    final selected = ids.toSet();
    for (final peer in peers) {
      if (selected.contains(peer.id)) peer.tags = List.of(tags);
    }
    return await pushAb();
  }

  @override
  Future<bool> changeAlias({required String id, required String alias}) async {
    if (!canWrite()) return false;
    final it = peers.where((element) => element.id == id);
    if (it.isEmpty) {
      return false;
    }
    it.first.alias = alias;
    return await pushAb();
  }

  @override
  Future<bool> changeNote({required String id, required String note}) async {
    // no need to implement
    return false;
  }

  @override
  Future<bool> changeSharedPassword(String id, String password) async {
    // no need to implement
    return false;
  }

  @override
  Future<void> syncFromRecent(List<Peer> recents) async {
    bool peerSyncEqual(Peer a, Peer b) {
      return a.hash == b.hash &&
          a.username == b.username &&
          a.platform == b.platform &&
          a.hostname == b.hostname &&
          a.alias == b.alias;
    }

    bool needSync = false;
    for (var i = 0; i < recents.length; i++) {
      var r = recents[i];
      var index = peers.indexWhere((e) => e.id == r.id);
      if (index < 0) {
        if (!isFull()) {
          peers.add(r);
          needSync = true;
        }
      } else {
        Peer old = Peer.copy(peers[index]);
        _merge(r, peers[index]);
        if (!peerSyncEqual(peers[index], old)) {
          needSync = true;
        }
      }
    }
    if (needSync) {
      await pushAb(toastIfSucc: false, toastIfFail: false);
      gFFI.abModel._refreshTab();
    }
    // Pull cannot be used for sync to avoid cyclic sync.
  }

  void _merge(Peer r, Peer p) {
    p.hash = r.hash.isEmpty ? p.hash : r.hash;
    p.username = r.username.isEmpty ? p.username : r.username;
    p.hostname = r.hostname.isEmpty ? p.hostname : r.hostname;
    p.platform = r.platform.isEmpty ? p.platform : r.platform;
    p.alias = p.alias.isEmpty ? r.alias : p.alias;
  }

  @override
  Future<bool> changePersonalHashPassword(String id, String hash) async {
    if (!canWrite()) return false;
    final peer = peers.firstWhereOrNull((p) => p.id == id);
    if (peer == null || peer.hash == hash) return true;
    final previous = peer.hash;
    peer.hash = hash;
    if (await pushAb(toastIfSucc: false, toastIfFail: false)) return true;
    // Preserve retry state if the readback also fails. A refresh replaces the row.
    if (peer.hash == hash) {
      peer.hash = previous;
      peers.refresh();
    }
    return false;
  }

  @override
  Future<bool> deletePeers(List<String> ids) async {
    if (!canWrite()) return false;
    peers.removeWhere((e) => ids.contains(e.id));
    return await pushAb();
  }
// #endregion

// #region Tag
  @override
  Future<bool> addTags(
      List<String> tagList, Map<String, int> tagColorMap) async {
    if (!canWrite() || abTagNameError(tagList) != null) return false;
    for (var e in tagList) {
      if (!tagContainBy(e)) {
        tags.add(e);
      }
      if (tagColors[e] == null) {
        tagColors[e] = str2color2(e, existing: tagColors.values.toList()).value;
      }
    }
    return await pushAb();
  }

  @override
  Future<bool> renameTag(String oldTag, String newTag) async {
    if (!canWrite() || abTagNameError([newTag], existing: tags) != null) {
      return false;
    }
    final index = tags.indexOf(oldTag);
    if (index < 0) return false;
    tags[index] = newTag;
    for (final peer in peers) {
      if (!peer.tags.contains(oldTag)) continue;
      peer.tags = peer.tags.map((e) => e == oldTag ? newTag : e).toList();
    }
    int? oldColor = tagColors[oldTag];
    if (oldColor != null) {
      tagColors.remove(oldTag);
      tagColors.addAll({newTag: oldColor});
    }
    return await pushAb();
  }

  @override
  Future<bool> setTagColor(String tag, Color color) async {
    if (!canWrite()) return false;
    if (tags.contains(tag)) {
      tagColors[tag] = color.value;
    }
    return await pushAb();
  }

  @override
  Future<bool> deleteTag(String tag) async {
    if (!canWrite()) return false;
    tags.removeWhere((element) => element == tag);
    tagColors.remove(tag);
    for (var peer in peers) {
      if (peer.tags.contains(tag)) {
        peer.tags = peer.tags.where((name) => name != tag).toList();
      }
    }
    return await pushAb();
  }

// #endregion

  Map<String, dynamic> _serialize() {
    final peersJsonData =
        peers.map((e) => e.toCustomJson(includingHash: true)).toList();
    for (var e in tags) {
      if (tagColors[e] == null) {
        tagColors[e] = str2color2(e, existing: tagColors.values.toList()).value;
      }
    }
    final tagColorJsonData = jsonEncode(tagColors);
    return {
      "tags": tags,
      "peers": peersJsonData,
      "tag_colors": tagColorJsonData
    };
  }

  void _deserialize(dynamic data) {
    if (data is! Map || data['peers'] is! List) {
      throw const FormatException('Incomplete legacy address book');
    }
    final nextTags = List<String>.from(data['tags'] ?? const []);
    final encoded = data['tag_colors'];
    final colors = encoded == null || encoded == ''
        ? <String, int>{}
        : Map<String, int>.from(jsonDecode(encoded));
    for (final tag in nextTags) {
      colors[tag] ??= str2color2(tag, existing: colors.values.toList()).value;
    }
    final online = peers.where((p) => p.online).map((p) => p.id).toSet();
    final ids = <String>{};
    final nextPeers = <Peer>[];
    for (final row in data['peers']) {
      final peer = Peer.fromJson(row);
      if (peer.id.trim().isEmpty || !ids.add(peer.id)) {
        throw const FormatException('Invalid or repeated legacy peer');
      }
      peer.online = online.contains(peer.id);
      nextPeers.add(peer);
    }
    // Publish only after validating every entry. A lower quota limits additions
    // but must never drop existing IDs from the next whole-book update.
    tags.value = nextTags;
    tagColors.value = colors;
    peers.value = nextPeers;
  }
}

class Ab extends BaseAb {
  AbProfile profile;
  late final bool personal;
  bool get emtpy => peers.isEmpty && tags.isEmpty;

  Ab(this.profile, this.personal);
  Ab._forSession(this.profile, this.personal, _AbSession session)
      : super._forSession(session);

  @override
  String name() {
    if (personal) {
      return _personalAddressBookName;
    } else {
      return _sharedBookKey(profile.guid);
    }
  }

  @override
  AbProfile? sharedProfile() {
    return profile;
  }

  @override
  void setSharedProfile(AbProfile profile) {
    this.profile = profile;
  }

  @override
  bool isFull() {
    return gFFI.abModel._maxPeerOneAb > 0 &&
        peers.length >= gFFI.abModel._maxPeerOneAb;
  }

  @override
  bool canWrite() {
    if (personal) {
      return true;
    } else {
      return profile.rule == ShareRule.readWrite.value ||
          profile.rule == ShareRule.fullControl.value;
    }
  }

  @override
  bool fullControl() {
    if (personal) {
      return true;
    } else {
      return profile.rule == ShareRule.fullControl.value;
    }
  }

  @override
  Future<bool> pullAbImpl({quiet = false}) async {
    try {
      final tmpPeers = await _session.pages<Peer>(
          'peers', Peer.fromJson, (peer) => peer.id, guid: profile.guid);
      final response = await _session.read('tags/${profile.guid}');
      _session.check();
      final items = _jsonDecodeRespList(decode_http_response(response), response.statusCode);
      final colors = <String, int>{};
      for (final item in items) {
        final tag = AbTag.fromJson(item);
        if (tag.name.isEmpty || colors.containsKey(tag.name)) {
          throw const FormatException('Invalid or repeated address book tag');
        }
        colors[tag.name] = tag.color;
      }
      // Publish one complete snapshot only after all pages and tags validate.
      peers.value = tmpPeers;
      tags.value = colors.keys.toList();
      tagColors.value = colors;
      return true;
    } catch (err) {
      if (!quiet && _session.current) {
        pullError.value =
            '${translate('pull_ab_failed_tip')}: ${translate(err.toString())}';
      }
      return false;
    }
  }

// #region Peers
  @override
  Future<String?> addPeers(List<Map<String, dynamic>> ps) async {
    try {
      final api =
          "${await bind.mainGetApiServer()}/api/ab/peer/add/${profile.guid}";
      var headers = _session.headers();
      headers['Content-Type'] = "application/json";
      for (var p in ps) {
        if (peers.firstWhereOrNull((e) => e.id == p['id']) != null) {
          continue;
        }
        if (isFull()) {
          return translate("exceed_max_devices");
        }
        if (personal) {
          removePassword(p);
        } else {
          removeHash(p);
        }
        String body = jsonEncode(p);
        final resp =
            await http.post(Uri.parse(api), headers: headers, body: body);
        _session.check();
        final errMsg = _jsonDecodeActionResp(resp);
        if (errMsg.isNotEmpty) {
          return errMsg;
        }
      }
    } catch (err) {
      return err.toString();
    }
    return null;
  }

  @override
  Future<bool> changeTagForPeers(List<String> ids, List<dynamic> tags) async {
    try {
      final api =
          "${await bind.mainGetApiServer()}/api/ab/peer/update/${profile.guid}";
      var headers = _session.headers();
      headers['Content-Type'] = "application/json";
      var ret = true;
      for (var id in ids) {
        final body = jsonEncode({"id": id, "tags": tags});
        final resp =
            await http.put(Uri.parse(api), headers: headers, body: body);
        _session.check();
        final errMsg = _jsonDecodeActionResp(resp);
        if (errMsg.isNotEmpty) {
          BotToast.showText(contentColor: Colors.red, text: errMsg);
          ret = false;
          break;
        }
      }
      return ret;
    } catch (err) {
      debugPrint('changeTagForPeers err: ${err.toString()}');
      return false;
    }
  }

  @override
  Future<bool> changeAlias({required String id, required String alias}) async {
    try {
      final api =
          "${await bind.mainGetApiServer()}/api/ab/peer/update/${profile.guid}";
      var headers = _session.headers();
      headers['Content-Type'] = "application/json";
      final body = jsonEncode({"id": id, "alias": alias});
      final resp = await http.put(Uri.parse(api), headers: headers, body: body);
      _session.check();
      final errMsg = _jsonDecodeActionResp(resp);
      if (errMsg.isNotEmpty) {
        BotToast.showText(contentColor: Colors.red, text: errMsg);
        return false;
      }
      return true;
    } catch (err) {
      debugPrint('changeAlias err: ${err.toString()}');
      return false;
    }
  }

  @override
  Future<bool> changeNote({required String id, required String note}) async {
    try {
      final api =
          "${await bind.mainGetApiServer()}/api/ab/peer/update/${profile.guid}";
      var headers = _session.headers();
      headers['Content-Type'] = "application/json";
      final body = jsonEncode({"id": id, "note": note});
      final resp = await http.put(Uri.parse(api), headers: headers, body: body);
      _session.check();
      final errMsg = _jsonDecodeActionResp(resp);
      if (errMsg.isNotEmpty) {
        BotToast.showText(contentColor: Colors.red, text: errMsg);
        return false;
      }
      return true;
    } catch (err) {
      debugPrint('changeNote err: ${err.toString()}');
      return false;
    }
  }

  Future<bool> _setPassword(Object bodyContent) async {
    try {
      final api =
          "${await bind.mainGetApiServer()}/api/ab/peer/update/${profile.guid}";
      var headers = _session.headers();
      headers['Content-Type'] = "application/json";
      final body = jsonEncode(bodyContent);
      final resp = await http.put(Uri.parse(api), headers: headers, body: body);
      _session.check();
      final errMsg = _jsonDecodeActionResp(resp);
      if (errMsg.isNotEmpty) {
        BotToast.showText(contentColor: Colors.red, text: errMsg);
        return false;
      }
      return true;
    } catch (err) {
      debugPrint('changeSharedPassword err: ${err.toString()}');
      return false;
    }
  }

  @override
  Future<bool> changePersonalHashPassword(String id, String hash) async {
    if (!personal) return false;
    if (!peers.any((e) => e.id == id)) return true;
    return await _setPassword({"id": id, "hash": hash});
  }

  @override
  Future<bool> changeSharedPassword(String id, String password) async {
    if (personal) return false;
    return await _setPassword({"id": id, "password": password});
  }

  @override
  Future<void> syncFromRecent(List<Peer> recents) async {
    bool uiUpdate = false;
    bool saveCache = false;
    final api =
        "${await bind.mainGetApiServer()}/api/ab/peer/update/${profile.guid}";
    var headers = _session.headers();
    headers['Content-Type'] = "application/json";

    Future<bool> trySyncOnePeer(Peer p, Peer r) async {
      var map = Map<String, String>.fromEntries([]);
      if (p.sameServer != true &&
          r.username.isNotEmpty &&
          p.username != r.username) {
        p.username = r.username;
        map['username'] = r.username;
      }
      if (p.sameServer != true &&
          r.hostname.isNotEmpty &&
          p.hostname != r.hostname) {
        p.hostname = r.hostname;
        map['hostname'] = r.hostname;
      }
      if (p.sameServer != true &&
          r.platform.isNotEmpty &&
          p.platform != r.platform) {
        p.platform = r.platform;
        map['platform'] = r.platform;
      }
      if (personal && r.hash.isNotEmpty && p.hash != r.hash) {
        p.hash = r.hash;
        map['hash'] = r.hash;
        saveCache = true;
      }
      if (map.isEmpty) {
        // no need to sync
        return false;
      }
      map['id'] = p.id;
      final body = jsonEncode(map);
      final resp = await http.put(Uri.parse(api), headers: headers, body: body);
      _session.check();
      final errMsg = _jsonDecodeActionResp(resp);
      if (errMsg.isNotEmpty) {
        debugPrint('syncOnePeer errMsg: $errMsg');
        return false;
      }
      uiUpdate = true;
      return true;
    }

    try {
      // Not add new peers because IDs that are not on the server can't be synced, then sync will happen every startup.
      for (var p in peers) {
        Peer? r = recents.firstWhereOrNull((e) => e.id == p.id);
        if (r != null) {
          await trySyncOnePeer(p, r);
        }
      }
      // Pull cannot be used for sync to avoid cyclic sync.
      if (uiUpdate && gFFI.abModel.currentName.value == name()) {
        peers.refresh();
      }
      if (saveCache) {
        gFFI.abModel._saveCache();
      }
    } catch (err) {
      debugPrint('syncFromRecent err: ${err.toString()}');
    }
  }

  @override
  Future<bool> deletePeers(List<String> ids) async {
    try {
      final api =
          "${await bind.mainGetApiServer()}/api/ab/peer/${profile.guid}";
      var headers = _session.headers();
      headers['Content-Type'] = "application/json";
      final body = jsonEncode(ids);
      final resp =
          await http.delete(Uri.parse(api), headers: headers, body: body);
      _session.check();
      final errMsg = _jsonDecodeActionResp(resp);
      if (errMsg.isNotEmpty) {
        BotToast.showText(contentColor: Colors.red, text: errMsg);
        return false;
      }
      return true;
    } catch (err) {
      debugPrint('deletePeers err: ${err.toString()}');
      return false;
    }
  }
// #endregion

// #region Tags
  @override
  Future<bool> addTags(
      List<String> tagList, Map<String, int> tagColorMap) async {
    if (abTagNameError(tagList) != null) return false;
    try {
      final api =
          "${await bind.mainGetApiServer()}/api/ab/tag/add/${profile.guid}";
      var headers = _session.headers();
      headers['Content-Type'] = "application/json";
      for (var t in tagList) {
        final body = jsonEncode({
          "name": t,
          "color": tagColorMap[t] ??
              str2color2(t, existing: tagColors.values.toList()).value,
        });
        final resp =
            await http.post(Uri.parse(api), headers: headers, body: body);
        _session.check();
        final errMsg = _jsonDecodeActionResp(resp);
        if (errMsg.isNotEmpty) {
          BotToast.showText(contentColor: Colors.red, text: errMsg);
          return false;
        }
      }
      return true;
    } catch (err) {
      debugPrint('addTags err: ${err.toString()}');
      return false;
    }
  }

  @override
  Future<bool> renameTag(String oldTag, String newTag) async {
    if (abTagNameError([newTag], existing: tags) != null) return false;
    try {
      final api =
          "${await bind.mainGetApiServer()}/api/ab/tag/rename/${profile.guid}";
      var headers = _session.headers();
      headers['Content-Type'] = "application/json";
      final body = jsonEncode({
        "old": oldTag,
        "new": newTag,
      });
      final resp = await http.put(Uri.parse(api), headers: headers, body: body);
      _session.check();
      final errMsg = _jsonDecodeActionResp(resp);
      if (errMsg.isNotEmpty) {
        BotToast.showText(contentColor: Colors.red, text: errMsg);
        return false;
      }
      return true;
    } catch (err) {
      debugPrint('renameTag err: ${err.toString()}');
      return false;
    }
  }

  @override
  Future<bool> setTagColor(String tag, Color color) async {
    try {
      final api =
          "${await bind.mainGetApiServer()}/api/ab/tag/update/${profile.guid}";
      var headers = _session.headers();
      headers['Content-Type'] = "application/json";
      final body = jsonEncode({
        "name": tag,
        "color": color.value,
      });
      final resp = await http.put(Uri.parse(api), headers: headers, body: body);
      _session.check();
      final errMsg = _jsonDecodeActionResp(resp);
      if (errMsg.isNotEmpty) {
        BotToast.showText(contentColor: Colors.red, text: errMsg);
        return false;
      }
      return true;
    } catch (err) {
      debugPrint('setTagColor err: ${err.toString()}');
      return false;
    }
  }

  @override
  Future<bool> deleteTag(String tag) async {
    try {
      final api = "${await bind.mainGetApiServer()}/api/ab/tag/${profile.guid}";
      var headers = _session.headers();
      headers['Content-Type'] = "application/json";
      final body = jsonEncode([tag]);
      final resp =
          await http.delete(Uri.parse(api), headers: headers, body: body);
      _session.check();
      final errMsg = _jsonDecodeActionResp(resp);
      if (errMsg.isNotEmpty) {
        BotToast.showText(contentColor: Colors.red, text: errMsg);
        return false;
      }
      return true;
    } catch (err) {
      debugPrint('deleteTag err: ${err.toString()}');
      return false;
    }
  }

// #endregion
}

// DummyAb is for current ab is null
class DummyAb extends BaseAb {
  @override
  bool isFull() {
    return false;
  }

  @override
  Future<String?> addPeers(List<Map<String, dynamic>> ps) async {
    return "dummpy";
  }

  @override
  Future<bool> addTags(
      List<String> tagList, Map<String, int> tagColorMap) async {
    return false;
  }

  @override
  bool canWrite() {
    return false;
  }

  @override
  bool fullControl() {
    return false;
  }

  @override
  Future<bool> changeAlias({required String id, required String alias}) async {
    return false;
  }

  @override
  Future<bool> changeNote({required String id, required String note}) async {
    return false;
  }

  @override
  Future<bool> changePersonalHashPassword(String id, String hash) async {
    return false;
  }

  @override
  Future<bool> changeSharedPassword(String id, String password) async {
    return false;
  }

  @override
  Future<bool> changeTagForPeers(List<String> ids, List tags) async {
    return false;
  }

  @override
  Future<bool> deletePeers(List<String> ids) async {
    return false;
  }

  @override
  Future<bool> deleteTag(String tag) async {
    return false;
  }

  @override
  String name() {
    return "dummpy";
  }

  @override
  Future<bool> pullAbImpl({quiet = false}) async {
    return false;
  }

  @override
  Future<bool> renameTag(String oldTag, String newTag) async {
    return false;
  }

  @override
  Future<bool> setTagColor(String tag, Color color) async {
    return false;
  }

  @override
  AbProfile? sharedProfile() {
    return null;
  }

  @override
  void setSharedProfile(AbProfile profile) {}

  @override
  Future<void> syncFromRecent(List<Peer> recents) async {}
}

Map<String, dynamic> _jsonDecodeRespMap(String body, int statusCode) {
  try {
    Map<String, dynamic> json = jsonDecode(body);
    return json;
  } catch (e) {
    final err = body.isNotEmpty && body.length < 128 ? body : e.toString();
    if (statusCode != 200) {
      throw 'HTTP $statusCode, $err';
    }
    throw err;
  }
}

List<dynamic> _jsonDecodeRespList(String body, int statusCode) {
  try {
    List<dynamic> json = jsonDecode(body);
    return json;
  } catch (e) {
    final err = body.isNotEmpty && body.length < 128 ? body : e.toString();
    if (statusCode != 200) {
      throw 'HTTP $statusCode, $err';
    }
    throw err;
  }
}

String _jsonDecodeActionResp(http.Response resp) {
  var errMsg = '';
  if (resp.statusCode == 200 && resp.body.isEmpty) {
    // ok
  } else {
    try {
      errMsg = jsonDecode(resp.body)['error'].toString();
    } catch (_) {}
    if (errMsg.isEmpty) {
      if (resp.statusCode != 200) {
        errMsg = 'HTTP ${resp.statusCode}';
      }
      if (resp.body.isNotEmpty) {
        if (errMsg.isNotEmpty) {
          errMsg += ', ';
        }
        errMsg += resp.body;
      }
      if (errMsg.isEmpty) {
        errMsg = "unknown error";
      }
    }
  }
  return errMsg;
}

// https://github.com/seanmonstar/reqwest/issues/838
void _setEmptyBody(Map<String, String> headers) {
  headers['Content-Length'] = '0';
}
