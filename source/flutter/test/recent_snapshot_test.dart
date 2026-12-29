import 'dart:async';

import 'package:flutter_hbb/models/ab_model.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  const first = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
  const second = 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb';

  test('only an active visit from this row revision changes display order', () {
    final read = RecentPeerSnapshot.lastVisit;
    final row = {
      'timestamp': 300,
      'visit': {'at': 100, 'revision': 300},
    };
    expect(read(row), 100);
    expect(read({...row, 'timestamp': 350}), 350);
    expect(read({...row, 'reset_at': 100}), 300);
    expect(read({...row, 'removed': true}), 0);
    expect(read({...row, 'visit': 'invalid'}), 300);
  });

  test('a failed write releases later device edits in order', () async {
    final writes = RecentLocalWrites();
    final active = Completer<void>();
    final applied = <int>[];
    final first = writes.run(() async {
      await active.future;
      throw StateError('write failed');
    });
    final following = List.generate(32, (i) => writes.run(() async {
      await Future<void>.value();
      applied.add(i);
    }));
    expect(applied, isEmpty);
    active.complete();
    await expectLater(first, throwsStateError);
    await Future.wait(following);
    expect(applied, List.generate(32, (i) => i));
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
