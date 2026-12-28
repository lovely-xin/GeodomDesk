import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_test/flutter_test.dart';

class _Binding extends Fake implements RustdeskImpl {
  @override
  String translate(
          {required String name, required String locale, dynamic hint}) =>
      name;

  @override
  String mainGetLocalOption({required String key, dynamic hint}) => '';

  @override
  String getLocalFlutterOption({required String k, dynamic hint}) => '';

  @override
  bool isDisableAb({dynamic hint}) => false;

  @override
  bool isDisableAccount({dynamic hint}) => false;

  @override
  bool isDisableGroupPanel({dynamic hint}) => false;

  @override
  Future<void> sessionOnWaitingForImageDialogShow(
      {required SessionID sessionId, dynamic hint}) async {}

  @override
  Future<void> sessionInputOsPassword(
      {required SessionID sessionId,
      required String value,
      dynamic hint}) async {}
}

void main() {
  setUpAll(() async {
    isTest = true;
    platformFFI.setBindingForTesting(_Binding());
    await initGlobalFFI();
  });

  testWidgets('moving the dialog actions preserves the reconnect countdown',
      (tester) async {
    final mobile = isMobile;
    isMobile = true;
    final manager = gFFI.dialogManager;
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(851, 393);
    addTearDown(() {
      manager.dismissAll();
      isMobile = mobile;
      tester.view.reset();
    });
    await tester.pumpWidget(MaterialApp(
      navigatorKey: globalKey,
      home: const Scaffold(),
    ));
    var requests = 0;
    msgBox(gFFI.sessionId, 'error', 'Connection Error', 'Disconnected', '',
        manager,
        reconnect: () => requests++, reconnectTimeout: 5);
    await tester.pump();
    await tester.pump(const Duration(seconds: 2));
    expect(find.text('Reconnect (3s)'), findsOneWidget);

    tester.view.viewInsets = const FakeViewPadding(bottom: 249);
    await tester.pumpAndSettle();
    expect(find.text('Reconnect (3s)'), findsOneWidget);
    tester.view.resetViewInsets();
    await tester.pumpAndSettle();
    await tester.pump(const Duration(seconds: 1));
    expect(find.text('Reconnect (2s)'), findsOneWidget);
    expect(requests, 0);

    manager.dismissAll();
    await tester.pump(const Duration(seconds: 5));
    expect(requests, 0);
  });

  testWidgets('manual reconnect stays available without starting a countdown',
      (tester) async {
    await tester.pumpWidget(MaterialApp(
      navigatorKey: globalKey,
      home: const Scaffold(),
    ));
    final manager = gFFI.dialogManager;
    var requests = 0;
    msgBox(gFFI.sessionId, 'error-manual-reconnect', 'Connection Error',
        'Disconnected', '', manager, reconnect: () => requests++);
    await tester.pump();
    await tester.pump(const Duration(seconds: 35));
    expect(requests, 0);
    expect(find.text('Reconnect'), findsOneWidget);
    await tester.tap(find.text('Reconnect'));
    expect(requests, 1);
    manager.dismissAll();
    await tester.pump(const Duration(seconds: 2));
  });

  // A reconnect to an already selected Windows session reports the wait twice.
  testWidgets('no waiting dialog is left after a repeated wait is dismissed',
      (tester) async {
    await tester.pumpWidget(MaterialApp(
      navigatorKey: globalKey,
      home: const Scaffold(),
    ));
    final model = gFFI.ffiModel;
    model.waitForFirstImage.value = true;
    for (var i = 0; i < 2; i++) {
      model.showConnectedWaitingForImage(gFFI.dialogManager, gFFI.sessionId,
          'success', 'Successful', kMsgboxTextWaitingForImage);
    }
    await tester.pump();
    expect(find.text(kMsgboxTextWaitingForImage), findsWidgets);

    // Both the first frame and leaving the remote page end in dismissAll().
    gFFI.dialogManager.dismissAll();
    await tester.pump(const Duration(seconds: 2));
    expect(find.text(kMsgboxTextWaitingForImage), findsNothing);
  });
}
