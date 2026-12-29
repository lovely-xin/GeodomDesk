import 'package:flutter/widgets.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/common/hbbs/hbbs.dart';
import 'package:flutter_hbb/common/widgets/peers_view.dart';
import 'package:flutter_hbb/models/ab_model.dart' show RecentLocalWrites;
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/peer_model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:get/get.dart';
import 'dart:convert';
import '../utils/http_service.dart' as http;

class GroupModel {
  final RxBool groupLoading = false.obs;
  final RxString groupLoadError = "".obs;
  final RxList<DeviceGroupPayload> deviceGroups = RxList.empty(growable: true);
  final RxList<UserPayload> users = RxList.empty(growable: true);
  final RxList<Peer> peers = RxList.empty(growable: true);
  final RxBool isSelectedDeviceGroup = false.obs;
  final RxString selectedAccessibleItemName = ''.obs;
  final RxString searchAccessibleItemNameText = ''.obs;
  WeakReference<FFI> parent;
  var initialized = false;
  var _cacheLoadOnceFlag = false;
  var _statusCode = 200;
  String? _pullToken;
  String? _activeToken;
  final _cacheWrites = RecentLocalWrites();

  void discardStaleSession(String token) {
    if (_activeToken != null && _activeToken != token) _clearMemory();
  }

  String _useToken() {
    final token = bind.mainGetLocalOption(key: 'access_token');
    discardStaleSession(token);
    _activeToken = token;
    return token;
  }

  bool _current(String token) =>
      _pullToken == token &&
      bind.mainGetLocalOption(key: 'access_token') == token;

  final Map<String, VoidCallback> _peerIdUpdateListeners = {};

  bool get emtpy => deviceGroups.isEmpty && users.isEmpty && peers.isEmpty;

  late final Peers peersModel;

  GroupModel(this.parent) {
    peersModel = Peers(
        name: PeersModelName.group,
        getInitPeers: () => peers,
        loadEvent: LoadEvent.group);
  }

  Future<void> pull({force = true, quiet = false}) async {
    if (bind.isDisableGroupPanel()) return;
    if (!gFFI.userModel.isLogin) return;
    final token = _useToken();
    if (token.isEmpty || token == _pullToken) return;
    if (gFFI.userModel.networkError.isNotEmpty) return;
    if (!force && initialized && groupLoadError.value.isEmpty) return;
    _pullToken = token;
    _statusCode = 200;
    groupLoading.value = !quiet;
    if (!quiet) groupLoadError.value = '';
    try {
      final loaded = await _pull(token);
      if (!_current(token)) return;
      _tryHandlePullError();
      if (_statusCode == 401) {
        await gFFI.userModel.reset(resetOther: true);
        return;
      }
      if (loaded) {
        initialized = true;
        await _saveCache(token);
        if (!_current(token)) return;
      }
      platformFFI.tryHandle({'name': LoadEvent.group});
    } catch (e) {
      debugPrint("pull accessibles error: ${e.runtimeType}");
    } finally {
      if (_pullToken == token) {
        _pullToken = null;
        groupLoading.value = false;
      }
    }
  }

  Future<bool> _pull(String token) async {
    List<DeviceGroupPayload> tmpDeviceGroups = List.empty(growable: true);
    // Older servers may omit device groups. The user and peer lists still work.
    if (!await _getDeviceGroups(tmpDeviceGroups, token)) return false;
    if (!_current(token) || _statusCode == 401) return false;
    tmpDeviceGroups.sort((a, b) => a.name.compareTo(b.name));
    List<UserPayload> tmpUsers = List.empty(growable: true);
    if (!await _getUsers(tmpUsers, token) || !_current(token)) return false;
    List<Peer> tmpPeers = List.empty(growable: true);
    if (!await _getPeers(tmpPeers, token) || !_current(token)) return false;
    deviceGroups.value = tmpDeviceGroups;
    // me first
    var index = tmpUsers
        .indexWhere((user) => user.name == gFFI.userModel.userName.value);
    if (index != -1) {
      var user = tmpUsers.removeAt(index);
      tmpUsers.insert(0, user);
    }
    users.value = tmpUsers;
    if (!users.any((u) => u.name == selectedAccessibleItemName.value) &&
        !deviceGroups.any((d) => d.name == selectedAccessibleItemName.value)) {
      selectedAccessibleItemName.value = '';
    }
    // recover online
    final oldOnlineIDs = peers.where((e) => e.online).map((e) => e.id).toSet();
    peers.value = tmpPeers;
    for (final peer in peers) {
      if (oldOnlineIDs.contains(peer.id)) peer.online = true;
    }
    groupLoadError.value = '';
    _callbackPeerUpdate();
    return true;
  }

  int _pageTotal(Map<String, dynamic> json, int page, int size, int previous) {
    final total = json['total'];
    final data = json['data'];
    if (total == 0 && data == null && page == 1) return 0;
    if (total is! int || total < 0 || (page > 1 && total != previous) ||
        data is! List || data.length != (total - (page - 1) * size).clamp(0, size)) {
      throw const FormatException('Incomplete device list');
    }
    return total;
  }

  Future<bool> _getDeviceGroups(
      List<DeviceGroupPayload> tmpDeviceGroups, String token) async {
    final api = "${await bind.mainGetApiServer()}/api/device-group/accessible";
    int current = 0;
    try {
      var uri0 = Uri.parse(api);
      final pageSize = 100;
      var total = 0;
      final byKey = <String, DeviceGroupPayload>{};
      do {
        current += 1;
        var uri = Uri(
            scheme: uri0.scheme,
            host: uri0.host,
            path: uri0.path,
            port: uri0.port,
            queryParameters: {
              'current': current.toString(),
              'pageSize': pageSize.toString(),
            });
        if (!_current(token)) return false;
        final resp = await http.get(uri, headers: getHttpHeaders());
        if (!_current(token)) return false;
        _statusCode = resp.statusCode;
        Map<String, dynamic> json =
            _jsonDecodeResp(decode_http_response(resp), resp.statusCode);
        if (json.containsKey('error')) {
          throw json['error'];
        }
        if (resp.statusCode != 200) {
          throw 'HTTP ${resp.statusCode}';
        }
        if (current == 1 && json.isEmpty) return true;
        total = _pageTotal(json, current, pageSize, total);
        if (total == 0) return true;
        for (final item in json['data'] as List) {
          final value = DeviceGroupPayload.fromJson(item);
          byKey[value.name] = value;
        }
      } while (current * pageSize < total);
      tmpDeviceGroups.addAll(byKey.values);
      return true;
    } catch (err) {
      if (!_current(token)) return false;
      debugPrint('get accessible device groups: $err');
      if (current == 1 && const [404, 405, 501].contains(_statusCode)) return true;
      groupLoadError.value =
          '${translate('pull_group_failed_tip')}: ${translate(err.toString())}';
    }
    return false;
  }

  Future<bool> _getUsers(List<UserPayload> tmpUsers, String token) async {
    final api = "${await bind.mainGetApiServer()}/api/users";
    try {
      var uri0 = Uri.parse(api);
      final pageSize = 100;
      var total = 0;
      final byKey = <String, UserPayload>{};
      int current = 0;
      do {
        current += 1;
        var uri = Uri(
            scheme: uri0.scheme,
            host: uri0.host,
            path: uri0.path,
            port: uri0.port,
            queryParameters: {
              'current': current.toString(),
              'pageSize': pageSize.toString(),
              'accessible': '',
              'status': '1',
            });
        if (!_current(token)) return false;
        final resp = await http.get(uri, headers: getHttpHeaders());
        if (!_current(token)) return false;
        _statusCode = resp.statusCode;
        Map<String, dynamic> json =
            _jsonDecodeResp(decode_http_response(resp), resp.statusCode);
        if (json.containsKey('error')) {
          if (json['error'] == 'Admin required!' ||
              json['error']
                  .toString()
                  .contains('ambiguous column name: status')) {
            throw translate('upgrade_rustdesk_server_pro_to_{1.1.10}_tip');
          } else {
            throw json['error'];
          }
        }
        if (resp.statusCode != 200) {
          throw 'HTTP ${resp.statusCode}';
        }
        total = _pageTotal(json, current, pageSize, total);
        if (total == 0) return true;
        for (final item in json['data'] as List) {
          final value = UserPayload.fromJson(item);
          byKey[value.name] = value;
        }
      } while (current * pageSize < total);
      tmpUsers.addAll(byKey.values);
      return true;
    } catch (err) {
      if (!_current(token)) return false;
      debugPrint('get accessible users: $err');
      groupLoadError.value =
          '${translate('pull_group_failed_tip')}: ${translate(err.toString())}';
    }
    return false;
  }

  Future<bool> _getPeers(List<Peer> tmpPeers, String token) async {
    try {
      final api = "${await bind.mainGetApiServer()}/api/peers";
      var uri0 = Uri.parse(api);
      final pageSize = 100;
      var total = 0;
      final byKey = <String, Peer>{};
      int current = 0;
      do {
        current += 1;
        var queryParameters = {
          'current': current.toString(),
          'pageSize': pageSize.toString(),
          'accessible': '',
          'status': '1',
        };
        var uri = Uri(
            scheme: uri0.scheme,
            host: uri0.host,
            path: uri0.path,
            port: uri0.port,
            queryParameters: queryParameters);
        if (!_current(token)) return false;
        final resp = await http.get(uri, headers: getHttpHeaders());
        if (!_current(token)) return false;
        _statusCode = resp.statusCode;

        Map<String, dynamic> json =
            _jsonDecodeResp(decode_http_response(resp), resp.statusCode);
        if (json.containsKey('error')) {
          throw json['error'];
        }
        if (resp.statusCode != 200) {
          throw 'HTTP ${resp.statusCode}';
        }
        total = _pageTotal(json, current, pageSize, total);
        if (total == 0) return true;
        for (final item in json['data'] as List) {
          final value = PeerPayload.toPeer(PeerPayload.fromJson(item));
          if (value.id.isEmpty) throw const FormatException('Missing device ID');
          byKey[value.id] = value;
        }
      } while (current * pageSize < total);
      if (byKey.length != total) {
        throw const FormatException('Inconsistent device list');
      }
      tmpPeers.addAll(byKey.values);
      return true;
    } catch (err) {
      if (!_current(token)) return false;
      debugPrint('get accessible peers: $err');
      groupLoadError.value =
          '${translate('pull_group_failed_tip')}: ${translate(err.toString())}';
    }
    return false;
  }

  Map<String, dynamic> _jsonDecodeResp(String body, int statusCode) {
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

  Future<void> _saveCache(String token) => _cacheWrites.run(() async {
    if (!_current(token)) return;
    try {
      final map = (<String, dynamic>{
        "access_token": token,
        "device_groups": deviceGroups.map((e) => e.toGroupCacheJson()).toList(),
        "users": users.map((e) => e.toGroupCacheJson()).toList(),
        'peers': peers.map((e) => e.toGroupCacheJson()).toList()
      });
      await bind.mainSaveGroup(json: jsonEncode(map));
    } catch (e) {
      debugPrint('Could not save group cache (${e.runtimeType})');
    }
  });

  Future<void> loadCache() async {
    try {
      final access_token = _useToken();
      if (access_token.isEmpty || _cacheLoadOnceFlag || groupLoading.value || initialized) return;
      _cacheLoadOnceFlag = true;
      final cache = await bind.mainLoadGroup();
      if (_pullToken != null || initialized || _activeToken != access_token ||
          bind.mainGetLocalOption(key: 'access_token') != access_token) return;
      final data = jsonDecode(cache);
      if (data is! Map || data['access_token'] != access_token) return;
      final groups = (data['device_groups'] as List? ?? [])
          .map((item) => DeviceGroupPayload.fromJson(item)).toList();
      final accounts = (data['users'] as List? ?? [])
          .map((item) => UserPayload.fromJson(item)).toList();
      final devices = (data['peers'] as List? ?? [])
          .map((item) => Peer.fromJson(item)).toList();
      deviceGroups.value = groups;
      users.value = accounts;
      peers.value = devices;
      _callbackPeerUpdate();
    } catch (e) {
      debugPrint('Could not load group cache (${e.runtimeType})');
    }
  }

  Future<void> reset() async {
    final token = bind.mainGetLocalOption(key: 'access_token');
    _clearMemory();
    await _cacheWrites.run(() async {
      if (token == bind.mainGetLocalOption(key: 'access_token')) {
        await bind.mainClearGroup();
      }
    });
  }

  void _clearMemory() {
    _activeToken = null;
    _pullToken = null;
    _cacheLoadOnceFlag = false;
    groupLoading.value = false;
    initialized = false;
    groupLoadError.value = '';
    deviceGroups.clear();
    users.clear();
    peers.clear();
    selectedAccessibleItemName.value = '';
    searchAccessibleItemNameText.value = '';
    _callbackPeerUpdate();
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

  void _tryHandlePullError() {
    String errorMessage = groupLoadError.value;
    // The error message is "Retrieving accessible devices is disabled."
    if (errorMessage.toLowerCase().contains('disabled')) {
      users.clear();
      peers.clear();
      deviceGroups.clear();
    }
  }
}
