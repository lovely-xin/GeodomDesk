import 'dart:convert';
import 'package:flutter/foundation.dart';
import 'package:get/get.dart';
import 'platform_model.dart';
import '../common/hbbs/hbbs.dart' show UserPayload;
// ignore: depend_on_referenced_packages
import 'package:collection/collection.dart';

class Peer {
  final String id;
  String geodomRecent;
  bool geodomRecentHashPresent;
  String hash; // personal ab hash password
  String password; // shared ab password
  String username; // pc username
  String hostname;
  String platform;
  String alias;
  List<dynamic> tags;
  bool forceAlwaysRelay = false;
  String rdpPort;
  String rdpUsername;
  bool online = false;
  String loginName; //login username
  String device_group_name;
  String note;
  bool? sameServer;

  String getId() {
    if (alias != '') {
      return alias;
    }
    return id;
  }

  Peer.fromJson(Map<String, dynamic> json)
      : id = json['id'] ?? '',
        geodomRecent = json['geodom_recent'] is String ? json['geodom_recent'] : '',
        geodomRecentHashPresent = json['geodom_recent_hash_present'] as bool? ?? json.containsKey('hash'),
        hash = json['hash'] ?? '',
        password = json['password'] ?? '',
        username = json['username'] ?? '',
        hostname = json['hostname'] ?? '',
        platform = json['platform'] ?? '',
        alias = json['alias'] ?? '',
        tags = json['tags'] ?? [],
        forceAlwaysRelay = json['forceAlwaysRelay'] == 'true',
        rdpPort = json['rdpPort'] ?? '',
        rdpUsername = json['rdpUsername'] ?? '',
        loginName = json['loginName'] ?? json['login_name'] ?? '',
        device_group_name = json['device_group_name'] ?? '',
        note = json['note'] is String ? json['note'] : '',
        sameServer = json['same_server'];

  Map<String, dynamic> toJson() {
    return <String, dynamic>{
      "id": id,
      "hash": hash,
      "password": password,
      "username": username,
      "hostname": hostname,
      "platform": platform,
      "alias": alias,
      "tags": tags,
      "forceAlwaysRelay": forceAlwaysRelay.toString(),
      "rdpPort": rdpPort,
      "rdpUsername": rdpUsername,
      'loginName': loginName,
      'device_group_name': device_group_name,
      'note': note,
      'same_server': sameServer,
    };
  }

  Map<String, dynamic> toCustomJson({required bool includingHash}) {
    var res = <String, dynamic>{
      "id": id,
      "username": username,
      "hostname": hostname,
      "platform": platform,
      "alias": alias,
      "tags": tags,
    };
    if (includingHash) {
      res['hash'] = hash;
      if (geodomRecent.isNotEmpty) res['geodom_recent'] = geodomRecent;
    }
    return res;
  }

  Map<String, dynamic> toGroupCacheJson() {
    return <String, dynamic>{
      "id": id,
      "username": username,
      "hostname": hostname,
      "platform": platform,
      "login_name": loginName,
      "device_group_name": device_group_name,
    };
  }

  Peer({
    required this.id,
    required this.hash,
    this.geodomRecent = '',
    this.geodomRecentHashPresent = false,
    required this.password,
    required this.username,
    required this.hostname,
    required this.platform,
    required this.alias,
    required this.tags,
    required this.forceAlwaysRelay,
    required this.rdpPort,
    required this.rdpUsername,
    required this.loginName,
    required this.device_group_name,
    required this.note,
    this.sameServer,
  });

  Peer.loading()
      : this(
          id: '...',
          hash: '',
          password: '',
          username: '...',
          hostname: '...',
          platform: '...',
          alias: '',
          tags: [],
          forceAlwaysRelay: false,
          rdpPort: '',
          rdpUsername: '',
          loginName: '',
          device_group_name: '',
          note: '',
        );
  bool equal(Peer other) {
    return id == other.id &&
        hash == other.hash &&
        geodomRecent == other.geodomRecent &&
        geodomRecentHashPresent == other.geodomRecentHashPresent &&
        password == other.password &&
        username == other.username &&
        hostname == other.hostname &&
        platform == other.platform &&
        alias == other.alias &&
        tags.equals(other.tags) &&
        forceAlwaysRelay == other.forceAlwaysRelay &&
        rdpPort == other.rdpPort &&
        rdpUsername == other.rdpUsername &&
        device_group_name == other.device_group_name &&
        loginName == other.loginName &&
        note == other.note;
  }

  factory Peer.copy(Peer other) {
    final peer = Peer(
        id: other.id,
        hash: other.hash,
        geodomRecent: other.geodomRecent,
        geodomRecentHashPresent: other.geodomRecentHashPresent,
        password: other.password,
        username: other.username,
        hostname: other.hostname,
        platform: other.platform,
        alias: other.alias,
        tags: other.tags.toList(),
        forceAlwaysRelay: other.forceAlwaysRelay,
        rdpPort: other.rdpPort,
        rdpUsername: other.rdpUsername,
        loginName: other.loginName,
        device_group_name: other.device_group_name,
        note: other.note,
        sameServer: other.sameServer);
    peer.online = other.online;
    return peer;
  }
}

// Only IDs present in this batch have a new state. A conflicting offline
// entry wins, as in the original two-pass list update.
Map<String, bool> peerOnlineUpdates(Map<String, dynamic> event) {
  final updates = <String, bool>{};
  void add(Object? value, bool online) {
    if (value is! String || value.isEmpty) return;
    for (final id in value.split(',')) {
      if (id.isNotEmpty) updates[id] = online;
    }
  }

  add(event['onlines'], true);
  add(event['offlines'], false);
  return updates;
}

bool applyPeerOnlineUpdates(Iterable<Peer> peers, Map<String, bool> updates) {
  if (updates.isEmpty) return false;
  var changed = false;
  for (final peer in peers) {
    final online = updates[peer.id];
    if (online != null && peer.online != online) {
      peer.online = online;
      changed = true;
    }
  }
  return changed;
}

// A native list can be in flight while the current ID is being resolved.
// Apply this only to the visible recent list, never the account snapshot.
bool hideLocalRecentPeer(
    String id, List<Peer> peers, List<String> restPeerIds) {
  if (id.isEmpty) return false;
  final count = peers.length + restPeerIds.length;
  peers.removeWhere((peer) => peer.id == id);
  restPeerIds.removeWhere((other) => other == id);
  return count != peers.length + restPeerIds.length;
}

// Messages already queued for the Flutter isolate can outlive the native read.
// Older bridges without a sequence number still deliver complete lists.
class RecentPageOrder {
  int _latest = 0;

  bool accepts(Map<String, dynamic> event, {required bool populated}) {
    final value = event['recentRequest'];
    if (value == null) return true;
    final request = int.tryParse(value.toString());
    if (request == null) return false;
    final preview = event['preview'] == '1';
    if (request < _latest || (preview && request == _latest)) return false;
    _latest = request;
    return !preview || !populated;
  }
}

enum UpdateEvent { online, load }

typedef GetInitPeers = RxList<Peer> Function();

class Peers extends ChangeNotifier {
  final String name;
  final String loadEvent;
  List<Peer> peers = List.empty(growable: true);
  // Part of the peers that are not in the rest peers list.
  // When there're too many peers, we may want to load the front 100 peers first,
  // so we can see peers in UI quickly. `restPeerIds` is the rest peers' ids.
  // And then load all peers later.
  List<String> restPeerIds = List.empty(growable: true);
  String _localDeviceId = '';
  String _snapshotDeviceId = '';
  // Outgoing-only windows can receive a list before opening the server page.
  String get localDeviceId =>
      _localDeviceId.isEmpty ? _snapshotDeviceId : _localDeviceId;

  final _recentPages = RecentPageOrder();
  String? _loadedAccount;
  final GetInitPeers? getInitPeers;
  UpdateEvent event = UpdateEvent.load;
  static const _cbQueryOnlines = 'callback_query_onlines';

  Peers(
      {required this.name,
      required this.getInitPeers,
      required this.loadEvent}) {
    peers = getInitPeers?.call() ?? [];
    platformFFI.registerEventHandler(_cbQueryOnlines, name, (evt) async {
      _updateOnlineState(evt);
    });
    platformFFI.registerEventHandler(loadEvent, name, (evt) async {
      _updatePeers(evt);
    });
  }

  @override
  void dispose() {
    platformFFI.unregisterEventHandler(_cbQueryOnlines, name);
    platformFFI.unregisterEventHandler(loadEvent, name);
    super.dispose();
  }

  Peer getByIndex(int index) {
    if (index < peers.length) {
      return peers[index];
    } else {
      return Peer.loading();
    }
  }

  int getPeersCount() {
    return peers.length;
  }

  void _updateOnlineState(Map<String, dynamic> evt) {
    if (peers.isNotEmpty &&
        applyPeerOnlineUpdates(peers, peerOnlineUpdates(evt))) {
      event = UpdateEvent.online;
      notifyListeners();
    }
  }

  // Only a change from a known ID needs another load to reveal the old ID.
  bool updateLocalDevice(String id) {
    if (id.isEmpty || id == _localDeviceId) return false;
    final previous = localDeviceId;
    _localDeviceId = id;
    if (previous == id) return false;
    hideLocalRecentPeer(id, peers, restPeerIds);
    // Refresh focused autocomplete even when the only match was in the LAN
    // or address book list and native code already hid the recent row.
    event = UpdateEvent.load;
    notifyListeners();
    return previous.isNotEmpty;
  }

  // Native list events and the window's account notification travel
  // independently. Keep a page that already belongs to the new account.
  bool prepareAccount(String account, {required bool startup}) {
    if (_loadedAccount == account) return false;
    if (startup && peers.isEmpty && restPeerIds.isEmpty) return false;
    clearAccountData();
    return true;
  }

  void clearAccountData() {
    _loadedAccount = null;
    if (peers.isEmpty && restPeerIds.isEmpty) return;
    peers = [];
    restPeerIds = [];
    event = UpdateEvent.load;
    notifyListeners();
  }

  bool _currentAccount(String expected) {
    if (bind.mainGetLocalOption(key: 'access_token').isEmpty) return expected.isEmpty;
    try {
      final info = jsonDecode(bind.mainGetLocalOption(key: 'user_info'));
      final id = UserPayload.parseAccountId(info['account_id']);
      return expected == UserPayload.accountKey(info['name'], id);
    } catch (_) {
      return false;
    }
  }

  void _updatePeers(Map<String, dynamic> evt) {
    final account = evt['recentAccount'];
    if (account is String && !_currentAccount(account)) return;
    // A preview may replace a different account, never its own full list.
    final switched = account is String && account != _loadedAccount;
    if (!_recentPages.accepts(evt, populated: !switched && peers.isNotEmpty)) {
      return;
    }
    _loadedAccount = account is String ? account : null;
    final onlineStates = switched ? const <String, bool>{} : _getOnlineStates();
    if (getInitPeers != null) {
      peers = getInitPeers?.call() ?? [];
    } else {
      peers = _decodePeers(evt['peers']);
    }

    restPeerIds = (evt['ids'] as String?)
            ?.split(',')
            .map((id) => id.trim())
            .where((id) => id.isNotEmpty)
            .toList() ??
        [];
    final local = evt['recentLocalId'];
    if (local is String) _snapshotDeviceId = local;
    hideLocalRecentPeer(localDeviceId, peers, restPeerIds);

    for (var peer in peers) {
      final state = onlineStates[peer.id];
      peer.online = state != null && state != false;
    }
    event = UpdateEvent.load;
    notifyListeners();
  }

  Map<String, bool> _getOnlineStates() {
    var onlineStates = <String, bool>{};
    for (var peer in peers) {
      onlineStates[peer.id] = peer.online;
    }
    return onlineStates;
  }

  List<Peer> _decodePeers(String peersStr) {
    try {
      if (peersStr == "") return [];
      List<dynamic> peers = json.decode(peersStr);
      return peers.map((peer) {
        return Peer.fromJson(peer as Map<String, dynamic>);
      }).toList();
    } catch (e) {
      debugPrint('peers(): $e');
    }
    return [];
  }
}
