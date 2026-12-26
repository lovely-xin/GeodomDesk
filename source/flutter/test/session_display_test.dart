import 'dart:async';

import 'package:flutter_hbb/common/session_display.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  Future<void> flush() => Future<void>.delayed(Duration.zero);

  test('only minimization suspends a live desktop with missing timing', () {
    for (final hz in [0.0, -1.0, 1.0, 1001.0, double.nan, double.infinity]) {
      expect(sessionRefreshRate(hz, minimized: false), 30);
      expect(sessionRefreshRate(hz, minimized: true), 0);
    }
    for (final hz in [10.0, 24.0, 59.94, 75.0, 144.0, 240.0, 1000.0]) {
      expect(sessionRefreshRate(hz, minimized: false), hz.round());
      expect(sessionRefreshRate(hz, minimized: true), 0);
    }
  });

  test('multiple tabs and a late close release only their own holds', () async {
    final calls = <bool>[];
    final lock = SessionWakeLock((v) async => calls.add(v), (_) => fail('lock'));
    lock.request('old', true);
    lock.request('old', true);
    lock.request('next', true);
    await flush();
    lock.request('old', false);
    lock.request('old', false);
    await flush();
    expect(calls, [true]);
    lock.request('next', false);
    await flush();
    expect(calls, [true, false]);
  });

  test('minimize, restore and close serialize delayed platform calls', () async {
    final calls = <bool>[];
    final steps = <Completer<void>>[];
    final lock = SessionWakeLock((enabled) {
      calls.add(enabled);
      final step = Completer<void>();
      steps.add(step);
      return step.future;
    }, (_) => fail('lock'));
    lock.request(1, true);
    lock.request(1, false);
    lock.request(1, true);
    await flush();
    expect(calls, [true]);
    steps.first.complete();
    await flush();
    lock.request(1, false);
    lock.request(1, true);
    expect(calls, [true, false]);
    steps[1].complete();
    await flush();
    expect(calls, [true, false, true]);
    lock.request(1, false);
    steps[2].complete();
    await flush();
    expect(calls, [true, false, true, false]);
    steps.last.complete();
    await flush();
  });

  test('a missing provider does not spin or record a successful hold', () async {
    var unavailable = true;
    final calls = <bool>[];
    final errors = <Object>[];
    final lock = SessionWakeLock((v) async {
      calls.add(v);
      if (unavailable) throw StateError('no provider');
    }, errors.add);
    lock.request(1, true);
    await flush();
    expect(errors, hasLength(1));
    expect(calls, [true]);
    unavailable = false;
    lock.request(1, true);
    await flush();
    lock.request(1, false);
    await flush();
    expect(calls, [true, true, false]);
  });

  test('a failed last release retries once, even without another event', () async {
    final calls = <bool>[];
    final errors = <Object>[];
    final lock = SessionWakeLock((v) {
      calls.add(v);
      if (!v) throw StateError('no service');
      return Future<void>.value();
    }, errors.add);
    lock.request(1, true);
    await flush();
    lock.request(1, false);
    await flush();
    expect(calls, [true, false, false]);
    expect(errors, hasLength(2));
  });
}
