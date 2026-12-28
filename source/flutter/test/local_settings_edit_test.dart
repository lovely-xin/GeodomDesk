import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/common/widgets/dialog.dart';
import 'package:flutter_hbb/common/widgets/overlay.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_test/flutter_test.dart';

import 'fixtures/client_binding.dart';

class _Binding extends ClientBinding {
  final writes = <(String, String)>[];
  Completer<void>? pending;
  String position = '';

  @override
  Future<void> mainSetOption(
      {required String key, required String value, dynamic hint}) async {
    writes.add((key, value));
    await pending?.future;
  }

  @override
  String getLocalFlutterOption({required String k, dynamic hint}) =>
      k == DraggablePositions.kMobileActions
          ? position
          : super.getLocalFlutterOption(k: k);
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  late _Binding binding;
  setUpAll(() async {
    isTest = true;
    platformFFI.setBindingForTesting(_Binding());
    await initGlobalFFI();
  });
  setUp(() {
    binding = _Binding();
    platformFFI.setBindingForTesting(binding);
  });

  Future<void> open(WidgetTester tester) async {
    addTearDown(gFFI.dialogManager.dismissAll);
    await tester.pumpWidget(MaterialApp(
      navigatorKey: globalKey,
      theme: MyTheme.lightTheme,
      home: const Scaffold(),
    ));
  }

  testWidgets('cancelling either edit discards the draft without saving',
      (tester) async {
    await open(tester);
    for (final edit in [
      () => changeDirectAccessPort('127.0.0.1', '21128'),
      () => changeAutoDisconnectTimeout('10'),
    ]) {
      final result = edit();
      await tester.pumpAndSettle();
      final field = find.byType(TextField);
      final controller = tester.widget<TextField>(field).controller!;
      await tester.enterText(field, '45');
      await tester.tap(find.text('Cancel'));
      await tester.pumpAndSettle();
      expect(await result, isNull);
      expect(() => controller.addListener(() {}), throwsFlutterError);
    }
    expect(binding.writes, isEmpty);
  });

  testWidgets('port rejects overflow and retries a failed write only once',
      (tester) async {
    await open(tester);
    final result = changeDirectAccessPort('127.0.0.1', '21128');
    expect(await changeDirectAccessPort('127.0.0.1', '21128'), isNull);
    await tester.pumpAndSettle();
    final field = find.byType(TextField);
    await tester.enterText(field, '65536');
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    expect(binding.writes, isEmpty);
    await tester.enterText(field, '65535');
    final pending = binding.pending = Completer<void>();
    await tester.tap(find.text('OK'));
    await tester.tap(find.text('OK'));
    await tester.tap(find.text('Cancel'));
    await tester.pump();
    expect(binding.writes, [(kOptionDirectAccessPort, '65535')]);
    expect(tester.widget<TextField>(field).enabled, isFalse);
    pending.completeError(StateError('write failed'));
    await tester.pumpAndSettle();
    expect(find.text('Failed'), findsOneWidget);
    expect(find.text('65535'), findsOneWidget);
    binding.pending = null;
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    expect(await result, '65535');
    expect(binding.writes, hasLength(2));
  });

  testWidgets('timeout accepts both defaults and ignores a late write error',
      (tester) async {
    await open(tester);
    final pending = binding.pending = Completer<void>();
    final dismissed = changeAutoDisconnectTimeout('20');
    await tester.pumpAndSettle();
    await tester.enterText(find.byType(TextField), '35');
    await tester.tap(find.text('OK'));
    await tester.pump();
    gFFI.dialogManager.dismissAll();
    await tester.pumpAndSettle();
    expect(await dismissed, isNull);
    binding.pending = null;
    final reset = changeAutoDisconnectTimeout('20');
    await tester.pumpAndSettle();
    pending.completeError(StateError('late failure'));
    await tester.pumpAndSettle();
    expect(find.text('Failed'), findsNothing);
    await tester.tap(find.byIcon(Icons.clear));
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    expect(await reset, '');
    final zero = changeAutoDisconnectTimeout('20');
    await tester.pumpAndSettle();
    await tester.enterText(find.byType(TextField), '0');
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    expect(await zero, '0');
    expect(binding.writes, [
      (kOptionAutoDisconnectTimeout, '35'),
      (kOptionAutoDisconnectTimeout, ''),
      (kOptionAutoDisconnectTimeout, '0'),
    ]);
  });

  test('only finite saved coordinates restore the floating controls', () {
    DraggableKeyPosition load(String value) {
      binding.position = value;
      return DraggableKeyPosition(DraggablePositions.kMobileActions)..load();
    }

    for (final raw in ['', 'abc,1', '1,', 'NaN,3', '2,Infinity', '1,2,3']) {
      expect(load(raw).isInvalid(), isTrue, reason: raw);
    }
    expect(load('-12.5,18.25').pos, const Offset(-12.5, 18.25));
  });
}
