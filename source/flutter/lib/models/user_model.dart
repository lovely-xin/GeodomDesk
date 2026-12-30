import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common/hbbs/hbbs.dart';
import 'package:flutter_hbb/common/widgets/peers_view.dart' show clearPeerSearch;
import 'package:flutter_hbb/models/ab_model.dart';
import 'package:get/get.dart';

import '../common.dart';
import '../utils/http_service.dart' as http;
import 'model.dart';
import 'platform_model.dart';

typedef OidcProvider = ({String op, String? icon});

class UserModel {
  String? _refreshingToken;
  final RxString userName = ''.obs;
  final RxString displayName = ''.obs;
  final RxString avatar = ''.obs;
  final RxBool isAdmin = false.obs;
  final RxString networkError = ''.obs;
  // True when networkError carries a server-reported error rather than a
  // connectivity failure; netWorkErrorWidget hides the network tip then.
  final RxBool networkErrorFromServer = false.obs;
  bool get isLogin => userName.isNotEmpty;
  String? _accountId;
  String get accountKey => UserPayload.accountKey(userName.value, _accountId);

  // Display labels may change independently of the stable subject.
  String get accountLabel {
    final login = userName.value.trim();
    if (login.isEmpty) return '';
    const prefix = '极点科技：';
    final tech = login.startsWith(prefix);
    final preferred = displayName.value.trim();
    final bare = tech ? login.substring(prefix.length) : login;
    final name = preferred.isEmpty || preferred == login ? bare : preferred;
    return '$name（${tech ? '科技' : '智库'}）';
  }

  WeakReference<FFI> parent;

  UserModel(this.parent) {
    userName.listen((p0) {
      // When user name becomes empty, show login button
      // When user name becomes non-empty:
      //  For _updateLocalUserInfo, network error will be set later
      //  For login success, should clear network error
      networkError.value = '';
    });
  }

  String _syncSession() {
    final token = bind.mainGetLocalOption(key: 'access_token');
    final ffi = parent.target;
    ffi?.abModel.discardStaleSession(token);
    ffi?.groupModel.discardStaleSession(token);
    return token;
  }

  void refreshCurrentUser() async {
    if (bind.isDisableAccount()) return;
    final token = _syncSession();
    if (token == _refreshingToken) return;
    networkError.value = '';
    networkErrorFromServer.value = false;
    if (token == '') {
      if (!isWeb && isLogin) _clearCurrentUser();
      await updateOtherModels();
      return;
    }
    _refreshingToken = token;
    bool current() =>
        _refreshingToken == token &&
        bind.mainGetLocalOption(key: 'access_token') == token;
    try {
      _updateLocalUserInfo();
      final url = await bind.mainGetApiServer();
      final body = {
        'id': await bind.mainGetMyId(),
        'uuid': await bind.mainGetUuid()
      };
      if (!current()) return;
      final response = await http.post(Uri.parse('$url/api/currentUser'),
          headers: {
            'Content-Type': 'application/json',
            'Authorization': 'Bearer $token'
          },
          body: json.encode(body));
      if (!current()) return;
      final status = response.statusCode;
      if (status == 401 || status == 400) {
        await reset(resetOther: true);
        return;
      }
      if (status != 200) throw RequestException(status, 'HTTP $status');
      final data = json.decode(decode_http_response(response));
      final error = data['error'];
      if (error != null) {
        // The only failure known to come from the server itself, so the
        // check-your-network tip does not apply. Flag before the message is
        // set in the catch below so rebuilds read a consistent pair.
        networkErrorFromServer.value = true;
        throw error;
      }

      final user = UserPayload.fromJson(data);
      if (user.name.trim().isEmpty) {
        throw const FormatException('Invalid account identity');
      }
      // A temporarily older server must not downgrade the same session to
      // a name-based directory. A fresh login never inherits this value.
      if (user.name == userName.value) user.accountId ??= _accountId;
      await _storeSession(token, token, user, refresh: true);
      if (current()) _parseAndUpdateUser(user, refresh: true);
    } catch (e) {
      if (!current()) return;
      debugPrint('Failed to refresh current account (${e.runtimeType})');
      // Surface failures in the address book / group tabs, which offer a
      // retry. Anything not flagged above -- transport errors, non-JSON or
      // unexpected-schema bodies (e.g. a filter's block page) -- keeps the
      // check-your-network tip.
      if (networkError.value.isEmpty) {
        networkError.value = e.toString();
      }
    } finally {
      final shouldRefresh = current();
      if (_refreshingToken == token) _refreshingToken = null;
      if (shouldRefresh) await updateOtherModels();
    }
  }

  static UserPayload? getLocalUserInfo() {
    final userInfo = bind.mainGetLocalOption(key: 'user_info');
    if (userInfo == '') {
      return null;
    }
    try {
      final user = UserPayload.fromJson(json.decode(userInfo));
      return user.name.trim().isEmpty ? null : user;
    } catch (e) {
      debugPrint('Invalid local user info (${e.runtimeType})');
    }
    return null;
  }

  void _setIdentity(String name, String? id,
      {bool refresh = false, bool fromCache = false}) {
    final previous = accountKey;
    // A refresh may add the stable ID to a legacy name-only session.
    final upgraded = refresh && _accountId == null && name == userName.value;
    _accountId = id;
    userName.value = name;
    if (previous == accountKey) return;
    isAdmin.value = false;
    if (isWeb) return;
    if (!upgraded) clearPeerSearch();

    // At startup the first mounted tab requests its own list.
    final startup = fromCache && previous.isEmpty;
    if (gFFI.recentPeersModel.prepareAccount(accountKey, startup: startup)) {
      unawaited(bind.mainLoadRecentPeers());
    }
    if (gFFI.favoritePeersModel.prepareAccount(accountKey, startup: startup)) {
      unawaited(bind.mainLoadFavPeers());
    }
  }

  void _updateLocalUserInfo() {
    final userInfo = getLocalUserInfo();
    if (userInfo == null) {
      if (!isWeb && isLogin) _clearCurrentUser();
      return;
    }
    _setIdentity(userInfo.name, userInfo.accountId,
        refresh: true, fromCache: true);
    displayName.value = userInfo.displayName;
    avatar.value = userInfo.avatar;
  }

  Future<void> _storeSession(String expected, String token, UserPayload? user,
      {bool refresh = false}) async {
    final info = user == null ? '' : jsonEncode(user);
    if (isWeb) {
      await bind.mainSetLocalOption(key: 'access_token', value: token);
      await bind.mainSetLocalOption(key: 'user_info', value: info);
      return;
    }
    await bind.mainSetCommon(
        key: 'geodom-account-session',
        value: jsonEncode({
          'expected': expected,
          'token': token,
          'user_info': info,
          'refresh': refresh,
        }));
  }

  Future<void> reset({bool resetOther = false}) async {
    _refreshingToken = null;
    final token = bind.mainGetLocalOption(key: 'access_token');
    try {
      await _storeSession(token, '', null);
    } catch (_) {
      if (bind.mainGetLocalOption(key: 'access_token') == token) {
        networkError.value = '${translate('Local')} ${translate('Logout')} ${translate('Failed')}';
        showToast(networkError.value);
      }
      return;
    }
    if (bind.mainGetLocalOption(key: 'access_token').isNotEmpty) return;
    _clearCurrentUser();
    if (resetOther) {
      await Future.wait([gFFI.abModel.reset(), gFFI.groupModel.reset()]);
    }
  }

  void _clearCurrentUser() {
    _syncSession();
    isAdmin.value = false;
    _accountId = null;
    if (!isWeb) clearPeerSearch();
    gFFI.recentPeersModel.clearAccountData();
    gFFI.favoritePeersModel.clearAccountData();
    userName.value = '';
    displayName.value = '';
    avatar.value = '';
  }

  void _parseAndUpdateUser(UserPayload user, {bool refresh = false}) {
    _syncSession();
    _setIdentity(user.name, user.accountId, refresh: refresh);
    displayName.value = user.displayName;
    avatar.value = user.avatar;
    isAdmin.value = user.isAdmin;
    if (isWeb) {
      bind.mainSetLocalOption(key: 'verifier', value: user.verifier ?? '');
    }
  }

  // update ab and group status
  static Future<void> updateOtherModels() async {
    await Future.wait([
      gFFI.abModel.pullAb(force: ForcePullAb.listAndCurrent, quiet: false),
      gFFI.groupModel.pull()
    ]);
  }

  Future<void> logOut({String? apiServer}) async {
    final token = bind.mainGetLocalOption(key: 'access_token');
    final tag = gFFI.dialogManager.showLoading(translate('Waiting'));
    var revoked = false;
    try {
      final url = apiServer ?? await bind.mainGetApiServer();
      if (bind.mainGetLocalOption(key: 'access_token') != token) return;
      final authHeaders = getHttpHeaders();
      authHeaders['Content-Type'] = "application/json";
      final response = await http
          .post(Uri.parse('$url/api/logout'),
              body: jsonEncode({
                'id': await bind.mainGetMyId(),
                'uuid': await bind.mainGetUuid(),
              }),
              headers: authHeaders)
          .timeout(const Duration(seconds: 2));
      revoked = (response.statusCode >= 200 && response.statusCode < 300) ||
          response.statusCode == 401;
    } catch (e) {
      debugPrint('Could not confirm server logout (${e.runtimeType})');
    } finally {
      try {
        if (bind.mainGetLocalOption(key: 'access_token') == token) {
          await reset(resetOther: true);
          if (!revoked && bind.mainGetLocalOption(key: 'access_token').isEmpty) {
            showToast('${translate('Server')} ${translate('Logout')} ${translate('Failed')}');
          }
        }
      } finally {
        gFFI.dialogManager.dismissByTag(tag);
      }
    }
  }

  /// throw [RequestException]
  Future<LoginResponse?> login(LoginRequest loginRequest,
      {required bool Function() isCurrent}) async {
    final expected = bind.mainGetLocalOption(key: 'access_token');
    final url = await bind.mainGetApiServer();
    if (!isCurrent()) return null;
    final resp = await http.post(Uri.parse('$url/api/login'),
        body: jsonEncode(loginRequest.toJson()));
    // Closing the password or verification dialog invalidates its response
    // before parsing can update the user model or persist account data.
    if (!isCurrent()) return null;

    final body = jsonDecode(decode_http_response(resp));
    if (body is! Map<String, dynamic>) {
      throw const FormatException('Invalid login response');
    }
    final error = body['error'];
    if (resp.statusCode != 200 || error != null) {
      throw RequestException(resp.statusCode, error is String ? error : '');
    }

    final result = getLoginResponseFromAuthBody(body, update: false);
    final token = result.access_token;
    if (result.type == HttpType.kAuthResTypeToken && token != null &&
        token.isNotEmpty) {
      await _storeSession(expected, token, result.user);
      if (bind.mainGetLocalOption(key: 'access_token') != token) return null;
      _parseAndUpdateUser(result.user!);
    }
    return result;
  }

  LoginResponse getLoginResponseFromAuthBody(Map<String, dynamic> body,
      {bool update = true}) {
    final LoginResponse loginResponse;
    try {
      loginResponse = LoginResponse.fromJson(body);
    } catch (e) {
      debugPrint('Invalid account response (${e.runtimeType})');
      rethrow;
    }

    final isLogInDone = loginResponse.type == HttpType.kAuthResTypeToken &&
        (loginResponse.access_token?.isNotEmpty ?? false);
    if (isLogInDone) {
      final user = loginResponse.user;
      if (user == null || user.name.trim().isEmpty) {
        throw const FormatException('Invalid login response');
      }
      if (update) _parseAndUpdateUser(user);
    }

    return loginResponse;
  }

  /// Throws on network failures, non-success responses, and invalid response
  /// data. Returns an empty list when no API server is configured or a
  /// successful response contains no third-party login options.
  static Future<List<OidcProvider>> queryOidcLoginOptions() async {
    final url = await bind.mainGetApiServer();
    if (url.trim().isEmpty) return [];
    final resp = await http.get(Uri.parse('$url/api/login-options'));
    if (resp.statusCode < 200 || resp.statusCode >= 300) {
      throw RequestException(resp.statusCode, resp.reasonPhrase ?? '');
    }

    if (resp.statusCode == 204) return [];

    const invalid = FormatException('Invalid login options');
    OidcProvider provider(Object? name, [Object? icon]) {
      if (name is! String || name.trim().isEmpty) throw invalid;
      if (icon == null || icon == '') return (op: name, icon: null);
      if (icon is! String) throw invalid;
      return (op: name, icon: icon);
    }

    const common = 'common-oidc/';
    const legacy = 'oidc/';
    final options = jsonDecode(decode_http_response(resp));
    if (options is! List) throw invalid;

    // A common provider list supersedes the legacy per-provider entries.
    final legacyNames = <String>[];
    for (final item in options) {
      if (item is! String) throw invalid;
      if (item.startsWith(common)) {
        final entries = jsonDecode(item.substring(common.length));
        if (entries is! List) throw invalid;
        return entries.map<OidcProvider>((entry) {
          if (entry is! Map) throw invalid;
          return provider(entry['name'], entry['icon']);
        }).toList();
      }
      if (item.startsWith(legacy)) {
        legacyNames.add(item.substring(legacy.length));
      }
    }
    return legacyNames.map(provider).toList();
  }
}
