import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/desktop/pages/desktop_setting_page.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_test/flutter_test.dart';

import 'fixtures/client_binding.dart';

class _Binding extends ClientBinding {
  final options = <String, String>{
    kOptionDirectServer: 'Y',
    kOptionDirectAccessPort: '21128',
    kOptionAllowAutoDisconnect: 'Y',
    kOptionAutoDisconnectTimeout: '10',
  };
  String printerStatus = 'false';
  bool installed = true;
  bool rejectInstall = false;
  int installs = 0;
  Completer<void>? portSave;
  late Completer<String> proxyCheck;
  int proxyWrites = 0;

  @override
  Future<List<String>> mainGetSocks({dynamic hint}) async =>
      ['example.test:8080', '', ''];
  @override
  int mainMaxEncryptLen({dynamic hint}) => 128;
  @override
  Future<String> mainTestIfValidServer(
          {required String server,
          required bool testWithProxy,
          dynamic hint}) =>
      proxyCheck.future;
  @override
  Future<void> mainSetSocks({
    required String proxy,
    required String username,
    required String password,
    dynamic hint,
  }) async {
    proxyWrites++;
  }

  @override
  bool isDisableSettings({dynamic hint}) => false;
  @override
  bool isCustomClient({dynamic hint}) => false;
  @override
  bool mainIsInstalled({dynamic hint}) => installed;
  @override
  String mainGetUnlockPin({dynamic hint}) => '';
  @override
  bool mainIsShareRdp({dynamic hint}) => false;
  @override
  bool mainHasValid2FaSync({dynamic hint}) => false;
  @override
  bool mainHasValidBotSync({dynamic hint}) => false;
  @override
  String mainGetAppNameSync({dynamic hint}) => 'Test';
  @override
  String mainGetPrinterNames({dynamic hint}) => '';
  @override
  String mainGetOptionSync({required String key, dynamic hint}) =>
      options[key] ?? '';
  @override
  Future<void> mainSetOption(
      {required String key, required String value, dynamic hint}) async {
    if (key == kOptionDirectAccessPort) await portSave?.future;
    options[key] = value;
  }

  @override
  String mainGetCommonSync({required String key, dynamic hint}) =>
      key == 'is-printer-installed' ? printerStatus : 'true';
  @override
  Future<String> mainGetCommon({required String key, dynamic hint}) async =>
      mainGetCommonSync(key: key);
  @override
  Future<void> mainSetCommon(
      {required String key, required String value, dynamic hint}) async {
    if (key != 'install-printer') return;
    installs++;
    if (rejectInstall) throw StateError('Request failed');
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  late _Binding binding;
  setUpAll(() async {
    isTest = true;
    platformFFI.setBindingForTesting(_Binding());
    await initGlobalFFI();
    final tabs = DesktopSettingPage.tabKeys.toList();
    addTearDown(() => DesktopSettingPage.tabKeys
      ..clear()
      ..addAll(tabs));
    DesktopSettingPage.tabKeys
      ..clear()
      ..addAll([SettingsTabKey.safety, SettingsTabKey.printer]);
  });
  setUp(() {
    binding = _Binding();
    platformFFI.setBindingForTesting(binding);
  });

  Future<void> open(WidgetTester tester, SettingsTabKey tab) async {
    binding.installed = tab == SettingsTabKey.printer;
    await tester.pumpWidget(MaterialApp(
      navigatorKey: globalKey,
      theme: MyTheme.lightTheme,
      home: DesktopSettingPage(initialTabkey: tab),
    ));
    await tester.pumpAndSettle();
  }

  testWidgets('security edits survive unrelated changes and tab switches',
      (tester) async {
    await open(tester, SettingsTabKey.safety);
    final port = find.byType(TextField).first;
    await tester.ensureVisible(port);
    await tester.enterText(port, '21212');
    await tester.pumpAndSettle();
    await tester.tap(find.text('auto_disconnect_option_tip'));
    await tester.pumpAndSettle();
    expect(tester.widget<TextField>(port).controller!.text, '21212');
    await tester.showKeyboard(port);
    final focus =
        tester.widget<EditableText>(find.byType(EditableText).first).focusNode;
    await tester.tap(find.text('Printer'));
    await tester.pumpAndSettle();
    expect(focus.hasFocus, isFalse);
    await tester.tap(find.byIcon(Icons.enhanced_encryption_outlined));
    await tester.pumpAndSettle();
    binding.portSave = Completer<void>();
    await tester.tap(find.text('Apply').first);
    await tester.pump();
    await tester.enterText(port, '22222');
    await tester.pumpAndSettle();
    expect(
        tester
            .widget<ElevatedButton>(
                find.widgetWithText(ElevatedButton, 'Apply').first)
            .onPressed,
        isNull);
    binding.portSave!.complete();
    await tester.pumpAndSettle();
    expect(binding.options[kOptionDirectAccessPort], '21212');
    expect(tester.widget<TextField>(port).controller!.text, '22222');
    await tester.tap(find.text('Apply').first);
    await tester.pumpAndSettle();
    expect(binding.options[kOptionDirectAccessPort], '22222');
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('a recreated settings tab restores only its own offset',
      (tester) async {
    await tester.binding.setSurfaceSize(const Size(900, 230));
    addTearDown(() => tester.binding.setSurfaceSize(null));
    await open(tester, SettingsTabKey.printer);
    final list = find.descendant(
      of: find.byType(PageView),
      matching: find.byType(ListView),
    );
    final scrollable =
        find.descendant(of: list, matching: find.byType(Scrollable)).first;
    double offset() =>
        tester.state<ScrollableState>(scrollable).position.pixels;
    await tester.drag(list, const Offset(0, -110));
    await tester.pumpAndSettle();
    final saved = offset();
    expect(saved, greaterThan(0));
    await tester.tap(find.byIcon(Icons.enhanced_encryption_outlined));
    await tester.pumpAndSettle();
    expect(
        Scrollable.of(tester.element(find.text('Permissions'))).position.pixels,
        0);
    await tester.tap(find.text('Printer'));
    await tester.pumpAndSettle();
    expect(offset(), saved);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('printer errors allow retry and delayed success shows its notice',
      (tester) async {
    await open(tester, SettingsTabKey.printer);
    final install = find.text('Install printer');
    await tester.tap(install);
    await tester.pumpAndSettle();
    await tester.tap(find.byIcon(Icons.enhanced_encryption_outlined));
    await tester.pumpAndSettle();
    expect(
        await platformFFI.tryHandle({
          'name': 'install-printer-res',
          'success': false,
          'msg': 'Driver unavailable',
        }),
        isTrue);
    await tester.tap(find.text('Printer'));
    await tester.pumpAndSettle();
    expect(find.text('Driver unavailable'), findsOneWidget);
    await tester.tap(install);
    await tester.pumpAndSettle();
    expect(binding.installs, 2);
    binding.printerStatus = 'true';
    const updateNotice =
        'Printer installed. Check the printer settings after your next update.';
    binding.labels[updateNotice] = 'Translated notice';
    await platformFFI.tryHandle({
      'name': 'install-printer-res',
      'success': true,
      'msg': updateNotice,
    });
    await tester.pumpAndSettle();
    expect(find.text('Translated notice'), findsOneWidget);
    expect(install, findsNothing);
    await tester.pump(const Duration(seconds: 3));
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('printer status and dispatch errors keep retry available',
      (tester) async {
    binding.printerStatus = 'Cannot check printer';
    binding.rejectInstall = true;
    await open(tester, SettingsTabKey.printer);
    expect(find.text('Cannot check printer'), findsOneWidget);
    await tester.tap(find.text('Install printer'));
    await tester.pumpAndSettle();
    expect(find.textContaining('Request failed'), findsOneWidget);
    binding.rejectInstall = false;
    await tester.tap(find.text('Install printer'));
    await tester.pumpAndSettle();
    expect(binding.installs, 2);
    await tester.pumpWidget(const SizedBox.shrink());
    expect(
        await platformFFI.tryHandle({
          'name': 'install-printer-res',
          'success': true,
          'msg': '',
        }),
        isFalse);
  });

  testWidgets('cancelling proxy validation prevents a late write',
      (tester) async {
    binding.proxyCheck = Completer<String>();
    await tester.pumpWidget(MaterialApp(
      navigatorKey: globalKey,
      theme: MyTheme.lightTheme,
      home: const Scaffold(),
    ));
    changeSocks5Proxy();
    await tester.pumpAndSettle();
    final editors = tester
        .widgetList<TextField>(find.byType(TextField))
        .map((field) => field.controller!)
        .toList();
    expect(editors, hasLength(3));
    await tester.tap(find.text('OK'));
    await tester.pump();
    expect(find.byType(LinearProgressIndicator), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    binding.proxyCheck.complete('');
    await tester.pumpAndSettle();
    expect(binding.proxyWrites, 0);
    for (final editor in editors) {
      expect(() => editor.addListener(() {}), throwsFlutterError);
    }
    changeSocks5Proxy();
    await tester.pumpAndSettle();
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    expect(binding.proxyWrites, 1);
  });
}
