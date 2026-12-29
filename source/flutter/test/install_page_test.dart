import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/desktop/pages/install_page.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_test/flutter_test.dart';

import 'fixtures/client_binding.dart';

class _Installer extends ClientBinding {
  bool installed = true;
  Completer<String>? printer;
  final requests = <String>[];

  @override
  bool mainIsInstalled({dynamic hint}) => installed;
  @override
  String mainGetAppNameSync({dynamic hint}) => 'GeodomDesk';
  @override
  String installInstallPath({dynamic hint}) => 'GeodomDesk';
  @override
  String installInstallOptions({dynamic hint}) =>
      installed ? '{"PRINTER":"1"}' : '{}';
  @override
  bool installShowRunWithoutInstall({dynamic hint}) => false;
  @override
  Future<String> mainGetCommon({required String key, dynamic hint}) =>
      printer?.future ?? Future.value('true');
  @override
  Future<void> installInstallMe(
      {required String options, required String path, dynamic hint}) async {
    requests.add(options.trim());
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  late _Installer installer;
  setUpAll(() async {
    isTest = true;
    platformFFI.setBindingForTesting(_Installer());
    await initGlobalFFI();
  });
  setUp(() {
    installer = _Installer();
    platformFFI.setBindingForTesting(installer);
  });

  Future<void> open(WidgetTester tester) async {
    await tester.binding.setSurfaceSize(const Size(980, 700));
    addTearDown(() => tester.binding.setSurfaceSize(null));
    await tester.pumpWidget(MaterialApp(
      navigatorKey: globalKey,
      theme: MyTheme.lightTheme,
      home: const InstallPage(),
    ));
    await tester.pumpAndSettle();
  }

  testWidgets('a new installation can choose its directory', (tester) async {
    installer.installed = false;
    await open(tester);
    expect(find.text('Change Path'), findsOneWidget);
    expect(find.byTooltip('reinstall-directory-tip'), findsNothing);
  });

  testWidgets('printer lookup timeout preserves the existing queue',
      (tester) async {
    installer.printer = Completer<String>();
    await open(tester);
    expect(find.text('Change Path'), findsNothing);
    expect(find.byTooltip('reinstall-directory-tip'), findsOneWidget);
    await tester.pump(const Duration(seconds: 6));
    await tester.pump();
    await tester.tap(find.text('Accept and Install'));
    await tester.pump();
    expect(installer.requests, ['startmenu desktopicon keep-printer']);
    installer.printer!.complete('false');
    await tester.pump();
    expect(installer.requests, hasLength(1));
  });

  testWidgets('a late printer status cannot undo a manual change',
      (tester) async {
    installer.printer = Completer<String>();
    await open(tester);
    await tester.tap(find.byType(Checkbox).last);
    installer.printer!.complete('true');
    await tester.pump();
    await tester.tap(find.text('Accept and Install'));
    await tester.pump();
    expect(installer.requests, ['startmenu desktopicon']);
  });
}
