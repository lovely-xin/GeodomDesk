import 'dart:async';

import 'package:flutter_hbb/models/session_registration.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  late List<String> events;
  late SessionRegistration session;
  late Completer<void> closing;

  setUp(() {
    events = [];
    closing = Completer<void>();
    session = SessionRegistration(() {
      events.add('close');
      return closing.future;
    });
  });

  int start(String peer, {String error = ''}) {
    session.start(
      register: () {
        events.add('add $peer');
        return error;
      },
      onReady: (epoch) => events.add('start $peer'),
      onFailure: (epoch) => events.add('failed $peer'),
    );
    return session.epoch;
  }

  for (final next in ['B', 'A', 'camera', 'files']) {
    test('A to $next waits for native close and ignores late A events',
        () async {
      final first = start('A');
      expect(session.ready, isTrue);
      final done = session.close(first);
      final second = start(next);
      expect(session.ready, isFalse);
      expect(session.current(first), isFalse);
      expect(events, ['add A', 'start A', 'close']);
      closing.complete();
      expect(await done, isTrue);
      expect(session.current(second), isTrue);
      expect(session.ready, isTrue);
      session.detach(first);
      await session.close(first);
      expect(session.ready, isTrue);
      expect(events, ['add A', 'start A', 'close', 'add $next', 'start $next']);
    });
  }

  test('a replacement can mount before dispose and skip a pending page',
      () async {
    final first = start('A');
    final second = start('B');
    start('C');
    await session.close(first);
    await session.close(second);
    expect(events, ['add A', 'start A', 'close']);
    closing.complete();
    await Future<void>.delayed(Duration.zero);
    expect(events, ['add A', 'start A', 'close', 'add C', 'start C']);
  });

  test('a closed pending page never registers even if native close succeeds',
      () async {
    start('A');
    final second = start('B');
    final done = session.close(second);
    closing.complete();
    expect(await done, isTrue);
    expect(session.ready, isFalse);
    expect(events, ['add A', 'start A', 'close']);
  });

  test('a failed registration neither starts nor closes the existing view',
      () async {
    final epoch = start('A', error: 'busy');
    expect(session.ready, isFalse);
    await session.close(epoch);
    expect(events, ['add A', 'failed A']);
  });

  test('a failed native close stops the replacement before registration',
      () async {
    final first = start('A');
    final done = session.close(first);
    final second = start('B');
    closing.completeError(StateError('unavailable'));
    expect(await done, isFalse);
    expect(session.ready, isFalse);
    await session.close(second);
    expect(events, ['add A', 'start A', 'close', 'failed B']);
  });

  test('the old tab cannot close a stream handed to another window', () async {
    final first = start('A');
    session.detach(first);
    await session.close(first);
    expect(events, ['add A', 'start A']);
  });

  test('a rejected move leaves the source view intact', () async {
    final epoch = start('A');
    session.rejectHandoff(epoch);
    expect(session.current(epoch), isTrue);
    expect(session.ready, isFalse);
    await session.close(epoch);
    expect(events, ['add A', 'start A']);
  });

  test('a bridge exception cannot leave a registered view', () async {
    session.start(
      register: () => throw Exception('bridge'),
      onReady: (_) => events.add('started'),
      onFailure: (_) => events.add('failed'),
    );
    expect(session.ready, isFalse);
    await session.close(session.epoch);
    expect(events, ['failed']);
  });
}
