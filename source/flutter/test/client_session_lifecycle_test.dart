import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/peer_model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_test/flutter_test.dart';

import 'fixtures/client_binding.dart';

class _ViewerBinding extends ClientBinding {
  final sizes = <int, (int, int)>{};

  @override
  Future<void> sessionSetSize(
      {required SessionID sessionId,
      required int display,
      required int width,
      required int height,
      dynamic hint}) async {
    sizes[display] = (width, height);
  }

  @override
  Future<String?> sessionGetViewStyle(
          {required SessionID sessionId, dynamic hint}) async =>
      null;
  @override
  bool isSupportMultiUiSession({required String version, dynamic hint}) => true;
  @override
  int peerGetSessionsCount(
          {required String id, required int connType, dynamic hint}) =>
      1;
  @override
  Future<String?> sessionGetOption(
          {required SessionID sessionId,
          required String arg,
          dynamic hint}) async =>
      '';
  @override
  Future<String?> sessionGetScrollStyle(
          {required SessionID sessionId, dynamic hint}) async =>
      null;
  @override
  Future<int?> sessionGetEdgeScrollEdgeThickness(
          {required SessionID sessionId, dynamic hint}) async =>
      null;
  @override
  String? sessionGetUseAllMyDisplaysForTheRemoteSession(
          {required SessionID sessionId, dynamic hint}) =>
      '';
  @override
  String mainGetInputSource({dynamic hint}) => 'Input source 1';
  @override
  Future<String?> sessionGetKeyboardMode(
          {required SessionID sessionId, dynamic hint}) async =>
      'map';
  @override
  bool sessionIsKeyboardModeSupported(
          {required SessionID sessionId, required String mode, dynamic hint}) =>
      true;
}

void main() {
  final binding = _ViewerBinding();

  setUpAll(() async {
    isTest = true;
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
  });

  testWidgets('viewer updates a resized monitor inside the same desktop bounds',
      (tester) async {
    final view = FFI(null);
    final model = view.ffiModel;
    model.pi
      ..currentDisplay = kAllDisplayValue
      ..isSupportMultiUiSession = true;
    void sync(int height) => model.handleSyncPeerInfo({
          'displays': '[{"width":1920,"height":1080},'
              '{"x":1920,"width":1280,"height":$height}]'
        }, view.sessionId, 'screen');
    sync(1024);
    await tester.pump();
    final bounds = model.rect;
    expect(binding.sizes[1], (1280, 1024));
    model.handleSwitchDisplay({
      'display': '1',
      'x': '1920',
      'y': '0',
      'width': '1280',
      'height': '720',
      'cursor_embedded': '0',
    }, view.sessionId, 'screen');
    await tester.pump();
    expect(model.rect, bounds);
    expect(binding.sizes[1], (1280, 720));
    sync(960);
    await tester.pump();
    expect(model.rect, bounds);
    expect(binding.sizes[1], (1280, 960));
    expect(binding.sizes[0], (1920, 1080));
  });

  testWidgets('moved tabs retain the live monitor and new views choose their own',
      (tester) async {
    final source = FFI(null)..connType = ConnType.viewCamera;
    final model = source.ffiModel;
    model.cachedPeerData.peerInfo = {
      'version': '1.4.0',
      'username': '',
      'hostname': '',
      'platform': 'Linux',
      'current_display': '0',
      'displays': '[{"width":640,"height":480},{"width":1920,"height":1080}]',
      'features': '{}',
      'resolutions': '[]',
    };
    model.pi.currentDisplay = 1;
    for (final requested in <int?>[0, null]) {
      final snapshot = CachedPeerData.fromString(
          model.getWindowData(close: requested == null))!;
      expect(snapshot.selectedDisplay, 1);
      final target = FFI(null)..connType = ConnType.viewCamera;
      await target.ffiModel.handlePeerInfo(snapshot.peerInfo, 'camera', true,
          selectedDisplay: requested ?? snapshot.selectedDisplay);
      expect(target.ffiModel.pi.currentDisplay, requested ?? 1);
      expect(target.ffiModel.pi.primaryDisplay, 0);
    }
  });

  testWidgets('viewer keeps a camera frame arriving during option lookup',
      (tester) async {
    final view = FFI(null)..connType = ConnType.viewCamera;
    final model = view.ffiModel;
    final ready = model.handlePeerInfo({
      'version': '1.4.0',
      'username': '',
      'hostname': '',
      'platform': 'Linux',
      'current_display': '0',
      'displays': '[{"width":640,"height":480}]',
      'features': '{}',
      'resolutions': '[]',
    }, 'camera', false);
    final firstRect = model.pi.getDisplayRect(0);
    await view.onEvent2UIRgba();
    await ready;
    expect(firstRect?.width, 640);
    expect(model.waitForFirstImage.value, isFalse);
  });

  test('concurrent tabs share account and device state, never input or frames',
      () {
    final first = FFI(null);
    final other = FFI(null);
    for (final tab in [first, other]) {
      expect(tab.serverModel, same(gFFI.serverModel));
      expect(tab.userModel, same(gFFI.userModel));
      expect(tab.abModel, same(gFFI.abModel));
      expect(tab.recentPeersModel, same(gFFI.recentPeersModel));
      expect(tab.peerTabModel, same(gFFI.peerTabModel));
    }
    expect(first.inputModel, isNot(same(other.inputModel)));
    expect(first.imageModel, isNot(same(other.imageModel)));
    expect(first.fileModel, isNot(same(other.fileModel)));
    expect(first.chatModel, isNot(same(other.chatModel)));
  });

  testWidgets('filtered or newly switched lists invalidate pending actions',
      (tester) async {
    final model = gFFI.peerTabModel;
    final peers = List.generate(1000, (i) => Peer.fromJson({'id': '${i + 1}'}));
    model.setCurrentTabCachedPeers(peers);
    model.setMultiSelectionMode(true);
    model.select(peers.last);
    model.setShiftDown(true);
    model.select(peers.first);
    expect(model.selectedCount, peers.length);
    final pending = model.selectedPeers;
    expect(model.stillSelected(pending), isTrue);
    model.setCurrentTabCachedPeers(peers.sublist(4));
    expect(model.stillSelected(pending), isFalse);
    expect(model.selectedCount, 996);
    model.setShiftDown(false);
    model.setCurrentTab(1);
    expect(model.selectedCount, 0);
    expect(model.multiSelectionMode, isFalse);
    expect(model.currentTabCachedPeers, isEmpty);
    await tester.pump();
  });

  test('a password refresh does not leave an old value available for copy',
      () async {
    final model = gFFI.serverModel;
    binding.approveMode = 'password';
    binding.temporaryPassword = 'fixture';
    binding.deviceId = '100000001';
    await model.fetchID();
    await model.updatePasswordModel();
    expect(model.canCopyId, isTrue);
    expect(model.canCopyPassword, isTrue);
    binding.temporaryPassword = '';
    binding.deviceId = '';
    await model.fetchID();
    await model.updatePasswordModel();
    expect(model.canCopyId, isFalse);
    expect(model.canCopyPassword, isFalse);
    expect(model.serverPasswd.text, isNot('fixture'));
  });

  test('listeners can be removed or replaced while dispatch awaits', () async {
    const event = 'fixture-event';
    final seen = <String>[];
    platformFFI.registerEventHandler(event, 'first', (_) async {
      seen.add('first');
      await Future<void>.value();
      platformFFI.unregisterEventHandler(event, 'first');
      platformFFI.unregisterEventHandler(event, 'removed');
      platformFFI.registerEventHandler(event, 'next', (_) async {
        seen.add('new');
      }, replace: true);
    });
    platformFFI.registerEventHandler(event, 'removed', (_) async {
      seen.add('removed');
    });
    platformFFI.registerEventHandler(event, 'next', (_) async {
      seen.add('old');
    });
    await platformFFI.tryHandle({'name': event});
    expect(seen, ['first']);
    await platformFFI.tryHandle({'name': event});
    expect(seen, ['first', 'new']);
    platformFFI.unregisterEventHandler(event, 'next');
  });
}
