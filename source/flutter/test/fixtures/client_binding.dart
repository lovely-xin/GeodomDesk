import 'dart:async';

import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_test/flutter_test.dart';

class ClientBinding extends Fake implements RustdeskImpl {
  final lastId = Completer<String>();
  final onlineRequests = <List<String>>[];
  String visibleTabs = '[true,true,false,false,false]';
  String approveMode = 'click';
  final labels = <String, String>{};
  String temporaryPassword = '';
  String deviceId = '';
  Completer<String?>? pendingSnapshot;
  int snapshotRequests = 0;
  int clickChecks = 0;
  double lastRemoteClick = 0;
  final disconnected = <int>[];
  final responses = <(int, bool)>[];

  @override
  bool isIncomingOnly({dynamic hint}) => false;
  @override
  bool isDisableAccount({dynamic hint}) => false;
  @override
  String mainGetBuildinOption({required String key, dynamic hint}) => '';
  @override
  Future<bool> mainIsUsingPublicServer({dynamic hint}) async => false;
  @override
  Future<void> mainLoadFavPeers({dynamic hint}) async {}
  @override
  Future<void> queryOnlines({required List<String> ids, dynamic hint}) async {
    onlineRequests.add(ids);
  }

  @override
  Future<bool> optionSynced({dynamic hint}) async => true;
  @override
  Future<String> mainGetMyId({dynamic hint}) async => deviceId;
  @override
  Future<String> mainGetTemporaryPassword({dynamic hint}) async =>
      temporaryPassword;
  @override
  Future<String> mainGetOption({required String key, dynamic hint}) async =>
      key == kOptionApproveMode ? approveMode : '';
  @override
  Future<String?> cmCheckClientsLength(
      {required int length, dynamic hint}) async {
    snapshotRequests++;
    final pending = pendingSnapshot;
    if (pending == null) return null;
    return pending.future;
  }

  @override
  bool cmCanElevate({dynamic hint}) => false;
  @override
  String mainSupportedPrivacyModeImpls({dynamic hint}) => '[]';
  @override
  Future<void> cmCheckClickTime({required int connId, dynamic hint}) async {
    clickChecks++;
  }

  @override
  Future<double> cmGetClickTime({dynamic hint}) async => lastRemoteClick;
  @override
  Future<void> cmCloseConnection({required int connId, dynamic hint}) async {
    disconnected.add(connId);
  }

  @override
  Future<void> cmLoginRes(
      {required int connId, required bool res, dynamic hint}) async {
    responses.add((connId, res));
  }

  @override
  bool isOutgoingOnly({dynamic hint}) => true;
  @override
  bool isDisableAb({dynamic hint}) => true;
  @override
  bool isDisableGroupPanel({dynamic hint}) => true;
  @override
  bool mainIsOptionFixed({required String key, dynamic hint}) => false;
  @override
  String mainGetLocalOption({required String key, dynamic hint}) => '';
  @override
  String getLocalFlutterOption({required String k, dynamic hint}) =>
      k == kOptionPeerTabVisible ? visibleTabs : '';
  @override
  Future<void> setLocalFlutterOption(
      {required String k, required String v, dynamic hint}) async {}
  @override
  String translate(
          {required String name, required String locale, dynamic hint}) =>
      labels[name] ?? name;
  @override
  Future<String> mainGetLastRemoteId({dynamic hint}) => lastId.future;
  @override
  Future<void> mainLoadRecentPeers({dynamic hint}) async {}
  @override
  Future<void> mainLoadLanPeers({dynamic hint}) async {}
}
