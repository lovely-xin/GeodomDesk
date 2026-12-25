import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common/hbbs/hbbs.dart';
import 'package:flutter_hbb/models/ab_model.dart';
import 'package:get/get.dart';

import '../common.dart';
import '../utils/http_service.dart' as http;
import 'model.dart';
import 'platform_model.dart';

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
  // Only the verified name scopes local data. Shorten it for display only.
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

  void refreshCurrentUser() async {
    if (bind.isDisableAccount()) return;
    final token = bind.mainGetLocalOption(key: 'access_token');
    if (token == _refreshingToken) return;
    networkError.value = '';
    networkErrorFromServer.value = false;
    if (token == '') {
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
        await reset(resetOther: status == 401);
        return;
      }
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
      _parseAndUpdateUser(user);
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

  static Map<String, dynamic>? getLocalUserInfo() {
    final userInfo = bind.mainGetLocalOption(key: 'user_info');
    if (userInfo == '') {
      return null;
    }
    try {
      return json.decode(userInfo);
    } catch (e) {
      debugPrint('Invalid local user info (${e.runtimeType})');
    }
    return null;
  }

  _updateLocalUserInfo() {
    final userInfo = getLocalUserInfo();
    if (userInfo != null) {
      userName.value = (userInfo['name'] ?? '').toString();
      displayName.value = (userInfo['display_name'] ?? '').toString();
      avatar.value = (userInfo['avatar'] ?? '').toString();
    }
  }

  Future<void> reset({bool resetOther = false}) async {
    _refreshingToken = null;
    isAdmin.value = false;
    await bind.mainSetLocalOption(key: 'access_token', value: '');
    await bind.mainSetLocalOption(key: 'user_info', value: '');
    if (resetOther) {
      await gFFI.abModel.reset();
      await gFFI.groupModel.reset();
    }
    userName.value = '';
    displayName.value = '';
    avatar.value = '';
  }

  _parseAndUpdateUser(UserPayload user) {
    userName.value = user.name;
    displayName.value = user.displayName;
    avatar.value = user.avatar;
    isAdmin.value = user.isAdmin;
    bind.mainSetLocalOption(key: 'user_info', value: jsonEncode(user));
    if (isWeb) {
      // ugly here, tmp solution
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
    try {
      final url = apiServer ?? await bind.mainGetApiServer();
      if (bind.mainGetLocalOption(key: 'access_token') != token) return;
      final authHeaders = getHttpHeaders();
      authHeaders['Content-Type'] = "application/json";
      await http
          .post(Uri.parse('$url/api/logout'),
              body: jsonEncode({
                'id': await bind.mainGetMyId(),
                'uuid': await bind.mainGetUuid(),
              }),
              headers: authHeaders)
          .timeout(Duration(seconds: 2));
    } catch (e) {
      debugPrint("request /api/logout failed: err=$e");
    } finally {
      try {
        if (bind.mainGetLocalOption(key: 'access_token') == token) {
          await reset(resetOther: true);
        }
      } finally {
        gFFI.dialogManager.dismissByTag(tag);
      }
    }
  }

  /// throw [RequestException]
  Future<LoginResponse?> login(LoginRequest loginRequest,
      {required bool Function() isCurrent}) async {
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

    return getLoginResponseFromAuthBody(body);
  }

  LoginResponse getLoginResponseFromAuthBody(Map<String, dynamic> body) {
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
      _parseAndUpdateUser(user);
    }

    return loginResponse;
  }

  /// Throws on network failures, non-success responses, and invalid response
  /// data. Returns an empty list when no API server is configured or a
  /// successful response contains no third-party login options.
  static Future<List<dynamic>> queryOidcLoginOptions() async {
    final url = await bind.mainGetApiServer();
    if (url.trim().isEmpty) return [];
    final resp = await http.get(Uri.parse('$url/api/login-options'));
    const successStatusCodeStart = 200;
    const successStatusCodeEnd = 300;
    if (resp.statusCode < successStatusCodeStart ||
        resp.statusCode >= successStatusCodeEnd) {
      throw RequestException(
          resp.statusCode, resp.reasonPhrase ?? 'Request failed');
    }
    final List<String> ops = [];
    for (final item in jsonDecode(resp.body)) {
      ops.add(item as String);
    }
    for (final item in ops) {
      if (item.startsWith('common-oidc/')) {
        return jsonDecode(item.substring('common-oidc/'.length));
      }
    }
    return ops
        .where((item) => item.startsWith('oidc/'))
        .map((item) => {'name': item.substring('oidc/'.length)})
        .toList();
  }
}
