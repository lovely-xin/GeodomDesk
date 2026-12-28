import 'dart:async';
import 'dart:ui' show AppLifecycleState;

import 'package:flutter_hbb/common.dart' show AndroidPermissionPrompts;
import 'package:flutter_test/flutter_test.dart';

void main() {
  testWidgets('one prompt per permission and one result per prompt',
      (tester) async {
    final requests = <String>[];
    final prompts = AndroidPermissionPrompts((method, type) async {
      requests.add(type);
      return true;
    });
    final audio = prompts.request('audio');
    final repeat = prompts.request('audio');
    final alerts = prompts.request('alerts');
    await tester.pump();
    expect(requests, ['audio']);
    prompts.complete('audio', false);
    prompts.complete('audio', true);
    expect(await audio, isFalse);
    expect(await repeat, isFalse);
    expect(requests, ['audio', 'alerts']);
    prompts.complete('audio', false);
    prompts.complete('alerts', true);
    expect(await alerts, isTrue);
  });

  testWidgets('returning from a cancelled dialog checks the actual grant',
      (tester) async {
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    final prompts = AndroidPermissionPrompts(
        (method, type) async => method == 'request_permission');
    final answer = prompts.request('audio');
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pump();
    expect(await answer, isFalse);
  });

  testWidgets('late launch failure cannot reject a retry of the same type',
      (tester) async {
    final launch = Completer<bool>();
    var calls = 0;
    final prompts = AndroidPermissionPrompts(
        (method, type) => ++calls == 1 ? launch.future : Future.value(true));
    final first = prompts.request('audio');
    await tester.pump(const Duration(minutes: 2));
    expect(await first, isFalse);
    final retry = prompts.request('audio');
    launch.complete(false);
    await tester.pump();
    prompts.complete('audio', true);
    expect(await retry, isTrue);
  });
}
