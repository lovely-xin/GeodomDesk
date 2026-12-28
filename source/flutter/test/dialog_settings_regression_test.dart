import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/common/widgets/dialog.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_test/flutter_test.dart';

import 'fixtures/client_binding.dart';

class _Binding extends ClientBinding {
  final options = <String, String>{};
  final inputs = <String>[];
  final checks = <Completer<bool>>[];

  @override
  Future<String?> sessionGetOption(
      {required SessionID sessionId, required String arg, dynamic hint}) async {
    return options[arg] ?? '';
  }

  @override
  Future<void> sessionPeerOption(
      {required SessionID sessionId,
      required String name,
      required String value,
      dynamic hint}) async {
    options[name] = value;
  }

  @override
  Future<void> sessionInputOsPassword(
      {required SessionID sessionId, required String value, dynamic hint}) async {
    inputs.add(value);
  }

  @override
  bool mainHasValid2FaSync({dynamic hint}) => false;

  @override
  Future<String> mainGenerate2Fa({dynamic hint}) async => 'test-setup';

  @override
  Future<bool> mainVerify2Fa({required String code, dynamic hint}) {
    final result = Completer<bool>();
    checks.add(result);
    return result.future;
  }
}

void main() {
  final binding = _Binding();
  setUpAll(() async {
    isTest = true;
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
  });

  Future<void> mount(WidgetTester tester) async {
    binding.options.clear();
    binding.inputs.clear();
    binding.checks.clear();
    addTearDown(gFFI.dialogManager.dismissAll);
    await tester.pumpWidget(MaterialApp(
      navigatorKey: globalKey,
      theme: MyTheme.lightTheme,
      home: const Scaffold(),
    ));
  }

  testWidgets('OS login and edit preserve whitespace until explicitly cleared',
      (tester) async {
    await mount(tester);
    Future<void> submit(String text, {required bool login}) async {
      final done = showSetOSPassword(gFFI, login: login);
      await tester.pumpAndSettle();
      await tester.enterText(find.byType(TextField), text);
      await tester.tap(find.text('OK'));
      await tester.pumpAndSettle();
      await done;
      expect(binding.options['os-password'], text);
    }

    const text = '  sample  ';
    await submit(text, login: true);
    expect(binding.inputs, [text]);
    await submit('   ', login: false);
    expect(binding.inputs, [text]);
    await showSetOSPassword(gFFI, login: true);
    expect(binding.inputs, [text, '   ']);
    await submit('', login: false);
    expect(binding.inputs, [text, '   ']);
  });

  testWidgets('2FA setup repaints a delayed failure and accepts a correction',
      (tester) async {
    await mount(tester);
    var updates = 0;
    change2fa(callback: () => updates++);
    await tester.pumpAndSettle();
    final field = find.byType(TextField);
    await tester.enterText(field, '000000');
    await tester.pump();
    expect(binding.checks, hasLength(1));
    binding.checks.single.complete(false);
    await tester.pumpAndSettle();
    expect(find.text('wrong-2fa-code'), findsOneWidget);
    expect(updates, 0);
    await tester.enterText(field, '000001');
    await tester.pump();
    expect(find.text('wrong-2fa-code'), findsNothing);
    await tester.tap(find.text('OK'));
    await tester.pump();
    expect(binding.checks, hasLength(2));
    await tester.enterText(field, '000002');
    await tester.pump();
    expect(binding.checks, hasLength(2));
    binding.checks.last.complete(false);
    await tester.pump();
    expect(find.text('wrong-2fa-code'), findsNothing);
    expect(binding.checks, hasLength(3));
    binding.checks.last.complete(true);
    await tester.pumpAndSettle();
    expect(updates, 1);
    expect(find.byType(CustomAlertDialog), findsNothing);
  });

  testWidgets('cancelled 2FA checks cannot update the next setup dialog',
      (tester) async {
    await mount(tester);
    var updates = 0;
    for (final result in [true, false]) {
      change2fa(callback: () => updates++);
      await tester.pumpAndSettle();
      await tester.enterText(find.byType(TextField), '000000');
      await tester.pump();
      await tester.tap(find.text('Cancel'));
      await tester.pumpAndSettle();
      change2fa();
      await tester.pumpAndSettle();
      binding.checks.last.complete(result);
      await tester.pumpAndSettle();
      expect(updates, 0);
      expect(find.byType(CustomAlertDialog), findsOneWidget);
      expect(find.text('wrong-2fa-code'), findsNothing);
      expect(tester.takeException(), isNull);
      gFFI.dialogManager.dismissAll();
      await tester.pumpAndSettle();
    }
  });
}
