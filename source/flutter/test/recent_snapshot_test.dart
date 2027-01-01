import 'dart:async';
import 'dart:convert';

import 'package:flutter_hbb/models/ab_model.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  const first = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
  const second = 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb';

  const op = '00000000-0000-4000-8000-000000000001';
  const move = RecentIdMove('Office_A', 'Office_B', op, 100);
  Map<String, dynamic> row(String id, int at,
          {String? next, String receipt = op, int base = 100, int? reset}) => {
        'id': id,
        'geodom_recent': jsonEncode({
          'timestamp': at,
          if (reset != null) 'reset_at': reset,
          if (next != null) ...{
            'removed': true, 'moved_to': next,
            'move_id': receipt, 'move_base': base,
          },
        }),
      };

  Future<RecentPeerSnapshot> snapshot(List<Map<String, dynamic>> rows) async =>
      (await RecentPeerSnapshot.read((_) async => {
        'total': rows.length, 'data': rows,
      }))!;

  test('a lost move response is resolved by one verified read, without replay', () async {
    final old = await snapshot([row(move.from, 100)]);
    final updated = await snapshot([
      row(move.from, 120, next: move.to), row(move.to, 120),
    ]);
    final events = <String>[];
    final error = await move.submit(before: old, current: () => true,
      write: (request) async {
        events.add('write');
        expect(request, {'move_from': move.from, 'move_to': move.to,
          'move_id': op, 'base_revision': 100});
        throw TimeoutException('reply lost');
      },
      read: () async { events.add('read'); return updated; },
      apply: (value) async { events.add('apply'); expect(value, same(updated)); },
    );
    expect(error, isNull);
    expect(events, ['write', 'read', 'apply']);
    expect(updated.moves, {move.from: move.to});
  });

  test('duplicates, stale versions, old servers and switched accounts cannot move locally', () async {
    final old = await snapshot([row(move.from, 100)]);
    var writes = 0;
    var applied = 0;
    Future<String?> attempt(RecentPeerSnapshot before, int status,
        {RecentPeerSnapshot? after, bool switchAccount = false}) {
      var current = true;
      return move.submit(before: before, current: () => current,
        write: (_) async { writes++; current = !switchAccount; return status; },
        read: () async => after,
        apply: (_) async { applied++; },
      );
    }
    expect(await attempt(await snapshot([row(move.from, 100), row(move.to, 99)]), 200),
        'Already exists');
    expect(await attempt(await snapshot([row(move.from, 101)]), 200), RecentIdMove.conflict);
    expect(writes, 0);
    expect(await attempt(old, 409), RecentIdMove.conflict);
    expect(await attempt(old, 400), RecentIdMove.unavailable);
    expect(await attempt(old, 200, switchAccount: true), RecentIdMove.uncertain);
    for (final rows in [
      [row(move.from, 120, next: move.to)],
      [row(move.from, 120, next: move.to, base: 99), row(move.to, 120)],
      [row(move.from, 120, next: move.to, receipt: 'invalid'), row(move.to, 120)],
      [row(move.from, 120, next: move.to), row(move.to, 119)],
    ]) {
      expect(await attempt(old, 200, after: await snapshot(rows)), RecentIdMove.uncertain);
    }
    expect(applied, 0);
  });

  test('a recreated target cannot inherit a stale move on another device', () async {
    final original = row(move.from, 120, next: move.to);
    for (final reset in [120, 130]) {
      final after = await snapshot([original, row(move.to, 140, reset: reset)]);
      expect(after.moves, isEmpty);
      expect(move.confirmed(after), isFalse);
    }
    final edited = await snapshot([original, row(move.to, 140, reset: 110)]);
    expect(edited.moves, {move.from: move.to});
    expect(move.confirmed(edited), isTrue);
  });

  test('a second device follows consecutive verified moves but not missing destinations', () async {
    final chain = [
      row(move.from, 120, next: move.to),
      row(move.to, 130, next: 'Office_C', base: 120),
    ];
    expect((await snapshot(chain)).moves, isEmpty);
    final after = await snapshot([...chain, row('Office_C', 130)]);
    expect(after.moves, {move.from: 'Office_C', move.to: 'Office_C'});
    expect(move.confirmed(after), isFalse);
  });

  test('a confirmed cloud edit with a local disk error stays pending', () async {
    final old = await snapshot([row(move.from, 100)]);
    final updated = await snapshot([
      row(move.from, 120, next: move.to), row(move.to, 120),
    ]);
    expect(await move.submit(before: old, current: () => true,
        write: (_) async => 200, read: () async => updated,
        apply: (_) async => throw StateError('offline disk')), RecentIdMove.pending);
  });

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
