import 'dart:async';

import 'package:back_button_interceptor/back_button_interceptor.dart';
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
      {required SessionID sessionId,
      required String value,
      dynamic hint}) async {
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

  testWidgets('a replacement closes the old dialog with the same tag',
      (tester) async {
    await mount(tester);
    final dialogs = gFFI.dialogManager;
    late VoidCallback staleClose;
    final old = dialogs.show<bool>((setState, close, context) {
      staleClose = () => close(false);
      return const CustomAlertDialog(content: Text('First request'));
    }, tag: 'request');
    await tester.pumpAndSettle();
    final current = dialogs.show<bool>((setState, close, context) {
      return CustomAlertDialog(
        content: TextButton(
          onPressed: () => close(true),
          child: const Text('Current request'),
        ),
      );
    }, tag: 'request');
    await tester.pumpAndSettle();
    expect(find.text('First request'), findsNothing);
    expect(await old, isNull);
    staleClose();
    await tester.tap(find.text('Current request'));
    await tester.pumpAndSettle();
    expect(await current, isTrue);
    expect(dialogs.hasAny, isFalse);
  });

  testWidgets('one back action closes only the top dialog across sessions',
      (tester) async {
    await mount(tester);
    final other = OverlayDialogManager();
    addTearDown(other.dismissAll);
    void show(OverlayDialogManager dialogs, String title) {
      dialogs.show((_, __, ___) => CustomAlertDialog(content: Text(title)),
          tag: 'waiting', backDismiss: true);
    }

    show(gFFI.dialogManager, 'Session A');
    show(other, 'Session B');
    await tester.pumpAndSettle();
    await BackButtonInterceptor.popRoute();
    await tester.pumpAndSettle();
    expect(find.text('Session B'), findsNothing);
    expect(find.text('Session A'), findsOneWidget);
    await BackButtonInterceptor.popRoute();
    await tester.pumpAndSettle();
    expect(find.text('Session A'), findsNothing);
  });

  testWidgets('translating a hint preserves the detail after the first space',
      (tester) async {
    await mount(tester);
    binding.labels['connect_tip'] = '无法完成这次连接，请检查以下设置';
    binding.labels['retry later'] = '稍后重试';
    addTearDown(binding.labels.clear);
    gFFI.dialogManager.show((_, __, ___) => CustomAlertDialog(
          content: msgboxContent('info', 'Connection', 'connect_tip retry later'),
        ));
    await tester.pumpAndSettle();
    expect(find.text('无法完成这次连接，请检查以下设置 稍后重试', findRichText: true),
        findsOneWidget);
  });

  testWidgets(
      'requesting approval leaves the hidden form out of keyboard focus',
      (tester) async {
    final mobile = isMobile;
    isMobile = true;
    addTearDown(() => isMobile = mobile);
    await mount(tester);
    showRequestElevationDialog(gFFI.sessionId, gFFI.dialogManager);
    await tester.pumpAndSettle();
    expect(tester.testTextInput.isVisible, isFalse);

    final enter =
        find.text('Transmit the username and password of administrator');
    final ask = find.text('Ask the remote user for authentication');
    await tester.tap(enter);
    await tester.pumpAndSettle();
    final user = find.byType(TextField).first;
    await tester.enterText(user, 'draft');
    await tester.testTextInput.receiveAction(TextInputAction.next);
    await tester.pumpAndSettle();
    expect(
        tester
            .widget<TextField>(find.byType(TextField).last)
            .focusNode!
            .hasFocus,
        isTrue);

    await tester.tap(ask);
    await tester.pumpAndSettle();
    expect(tester.testTextInput.isVisible, isFalse);
    await tester.tap(enter);
    await tester.pumpAndSettle();
    expect(tester.widget<TextField>(user).controller!.text, 'draft');
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(find.byType(CustomAlertDialog), findsNothing);
  });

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
