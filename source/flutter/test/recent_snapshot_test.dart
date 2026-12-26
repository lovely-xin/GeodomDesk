import 'dart:async';

import 'package:flutter_hbb/models/ab_model.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  const first = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
  const second = 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb';

  test('concurrent edits survive delayed writes, a failure and late ACKs', () async {
    final writes = RecentLocalWrites();
    var saved = <String, int>{};
    Future<void> stage(String id) => writes.run(() async {
          final pending = Map.of(saved);
          RecentLocalWrites.mark(pending, [id], 10);
          await Future<void>.delayed(Duration.zero);
          saved = pending;
        });
    await Future.wait(List.generate(32, (i) => stage('row-$i')));
    expect(saved.length, 32);
    final ack = Map.of(saved);
    await expectLater(writes.run<void>(() async => throw StateError('write failed')),
        throwsStateError);
    await stage('row-0');
    expect(RecentLocalWrites.confirm(saved, ack), isTrue);
    expect(saved, {'row-0': 11});
    expect(RecentLocalWrites.confirm(saved, ack), isFalse);
  });

  test('idle write queue releases the previous scheduling zone', () async {
    final writes = RecentLocalWrites();
    var retired = false;
    var lateTasks = 0;
    final order = <String>[];
    await runZoned(() async {
      await writes.run<void>(() async {
        order.add('first');
      });
    }, zoneSpecification: ZoneSpecification(
      scheduleMicrotask: (self, parent, zone, task) {
        if (retired) lateTasks++;
        parent.scheduleMicrotask(zone, task);
      },
    ));
    retired = true;
    await writes.run<void>(() async {
      order.add('second');
    });
    expect(order, ['first', 'second']);
    expect(lateTasks, 0);
  });

  test('recent sync only reuses a complete snapshot with a matching version', () async {
    final saved = await RecentPeerSnapshot.read((_) async => {
          'snapshot': first,
          'history_floor': 12,
          'total': 1,
          'data': [
            {'id': '123456789', 'alias': 'Desk'}
          ]
        });
    final current = await RecentPeerSnapshot.read((query) async {
      expect(query['since'], first);
      return {'unchanged': true, 'snapshot': first};
    }, previous: saved);
    expect(current?.peers['123456789']?.alias, 'Desk');
    expect(current?.historyFloor, 12);
    expect(await RecentPeerSnapshot.read((_) async =>
        {'unchanged': true, 'snapshot': second}, previous: saved), isNull);
    expect(await RecentPeerSnapshot.read((_) async =>
        {'unchanged': true, 'snapshot': first}), isNull);
  });

  test('equal totals cannot hide a change between pages, legacy servers still work', () async {
    Future<RecentPeerSnapshot?> read(bool versioned) =>
        RecentPeerSnapshot.read((query) async {
          final pageOne = query['current'] == '1';
          return {
            if (versioned) 'snapshot': pageOne ? first : second,
            'total': 101,
            'data': pageOne
                ? List.generate(100, (i) => {'id': '${800000000 + i}'})
                : [{'id': '123456789'}],
          };
        });
    expect(await read(true), isNull);
    expect((await read(false))?.peers.length, 101);
  });
}
