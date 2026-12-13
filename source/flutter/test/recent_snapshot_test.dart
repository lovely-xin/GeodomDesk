import 'package:flutter_hbb/models/ab_model.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  const first = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
  const second = 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb';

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
