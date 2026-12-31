import 'dart:async';
import 'dart:ui' show AppExitResponse;
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:geodomlink/main.dart';
import 'package:geodomlink/engine.dart';

class Fake {
  final requests = <Data>[];
  final longName = '华东现场 · 车间管理控制端超长名称用于窄屏检查';
  final id = 'c0decafe0123' * 5;
  final links = <Data>[];
  bool offline = false;
  Data? host;
  bool hasPeers = true;
  int? revision;
  String? failPort;
  Completer<Data>? slowMap;
  bool wrongCursor = false;
  Completer<Data>? slowList;
  Completer<Data>? pendingJoin;
  Completer<Data>? pendingRevoke;
  String? interfaceError;
  final extraPeers = <Data>[];
  Data row(String direction, String phase) => {
        'id': id,
        'name': longName,
        'os': 'windows',
        'phase': phase,
        'session': 'n1',
        'direction': direction,
        'permanent': true,
        'requested': true,
        'endpoint': '127.0.0.1:41866',
        'sent': 'none',
        'received': 'none',
        'message': '',
        'rtt_ms': 11
      };
  Future<Data> call(Data action) async {
    requests.add(action);
    if (action['op'] == failPort && action['port'] != 0) {
      return {'ok': false, 'code': 'port_unavailable', 'error': '本机端口正忙'};
    }
    switch (action['op']) {
      case 'snapshot':
      case 'poll':
        if (offline) return {'ok': false, 'error': '暂时不可用'};
        if (action['op'] == 'poll' &&
            revision != null &&
            revision == action['revision']) {
          return {
            'ok': true,
            'revision': wrongCursor ? -1 : revision,
            'unchanged': true
          };
        }
        return {
          'ok': true,
          if (revision != null) 'revision': revision,
          'id': '0' * 64,
          'name': '维护端',
          'os': 'linux',
          'host': host,
          'version': '0.3.0',
          'links': links.map((v) => <String, dynamic>{...v}).toList(),
          'peers': <Data>[
            ...extraPeers,
            if (hasPeers)
              {
                'id': id,
                'name': longName,
                'os': 'windows',
                'addr': '127.0.0.1:41866',
                'online': false
              }
          ]
        };
      case 'native_list':
        if (slowList != null) return slowList!.future;
        return {
          'ok': true,
          'installed': true,
          'tunnels': <Data>[
            {
              'device_id': '800080008',
              'remote_host': 'service.invalid',
              'remote_port': 80,
              'local_host': '127.0.0.1',
              'local_port': 55219,
              'state': 'active',
              'direct': true,
              'active_connections': 2
            }
          ]
        };
      case 'interfaces':
        if (interfaceError != null) throw StateError(interfaceError!);
        return {
          'ok': true,
          'ips': ['127.0.0.1']
        };
      case 'listen':
        host = {
          'addr': '127.0.0.1:41866',
          if (action['trusted_only'] != true) 'invite': 'GL1.synthetic',
          'seconds': 300
        };
      case 'cancel_invite':
        host!.remove('invite');
      case 'join':
        if (pendingJoin != null) return pendingJoin!.future;
      case 'revoke':
        if (pendingRevoke != null) return pendingRevoke!.future;
      case 'reconnect':
        if (links.isEmpty)
          links.add({...row('out', 'connecting'), 'id': action['id']});
      case 'decide':
        links.first['phase'] =
            action['choice'] == 'reject' ? 'rejected' : 'ready';
      case 'map':
        if (slowMap != null) return slowMap!.future;
        links.firstWhere((l) => l['session'] == action['session'])['board'] = {
          'host': '127.0.0.1',
          'port': 31000,
          'url': 'http://127.0.0.1:31000/test'
        };
    }
    return {'ok': true};
  }
}

Future<void> start(WidgetTester t, Fake fake, Size size,
    {double scale = 1, Future<void> Function()? stop}) async {
  t.view.devicePixelRatio = 1;
  t.view.physicalSize = size;
  t.platformDispatcher.textScaleFactorTestValue = scale;
  addTearDown(() {
    t.view.resetPhysicalSize();
    t.view.resetDevicePixelRatio();
    t.platformDispatcher.clearTextScaleFactorTestValue();
  });
  await t.pumpWidget(GeodomLink(dispatch: fake.call, stop: stop));
  await t.pumpAndSettle();
}

Future<void> click(WidgetTester t, Finder item) async {
  await t.ensureVisible(item.first);
  await t.pumpAndSettle();
  await t.tap(item.first);
  await t.pumpAndSettle();
}

Future<void> finish(WidgetTester t) async {
  await t.pumpWidget(const SizedBox());
  await t.pumpAndSettle();
}

void main() {
  for (final size in [
    const Size(320, 510),
    const Size(370, 470),
    const Size(620, 530),
    const Size(805, 600),
    const Size(1050, 690),
    const Size(1920, 1080)
  ]) {
    testWidgets('layout at $size, pending, paired, mapping and error states',
        (t) async {
      final f = Fake()
        ..host = {
          'addr': '192.168.100.120:41866',
          'seconds': 182,
          'invite': 'GL1.fake'
        };
      f.links.add(f.row('in', 'pending'));
      f.links.add({...f.row('out', 'ready'), 'session': 'n2', 'id': 'f' * 64});
      await start(t, f, size,
          scale: size.width == 320 || size.width == 620 || size.width == 1920
              ? 1.35
              : 1);
      expect(find.text('新的协作申请'), findsOneWidget);
      expect(t.takeException(), isNull);
      await click(t, find.text('互信设备').first);
      // A pending request can fill the initial viewport on compact screens.
      await t.ensureVisible(find.byKey(const ValueKey('device_search')));
      await t.pumpAndSettle();
      await t.ensureVisible(find.text('撤销互信'));
      await t.pumpAndSettle();
      expect(find.text('撤销互信').hitTestable(), findsOneWidget);
      expect(t.takeException(), isNull);
      await click(t, find.text('端口映射').last);
      expect(find.text('GeodomDesk TCP 映射'), findsOneWidget);
      expect(find.text('创建映射'), findsOneWidget);
      await click(t, find.text('指定端口'));
      expect(find.text('映射协作状态'), findsOneWidget);
      expect(t.takeException(), isNull);
      await click(t, find.text('取消').last);
      f.offline = true;
      await t.pump(const Duration(seconds: 1));
      await t.pump();
      expect(find.text('无法打开本机工作区'), findsOneWidget);
      await finish(t);
    });
  }
  testWidgets('one approval, no renewed prompt on local status port',
      (t) async {
    final f = Fake();
    f.links.add(f.row('in', 'pending'));
    await start(t, f, const Size(1060, 760));
    await click(t, find.text('同意并互信'));
    expect(find.text('新的协作申请'), findsNothing);
    await click(t, find.text('端口映射').first);
    await click(t, find.text('指定端口'));
    await click(t, find.byKey(const ValueKey('confirm_port')));
    expect(find.text('复制本机链接'), findsOneWidget);
    expect(f.requests.where((a) => a['op'] == 'decide').length, 1);
    expect(f.requests.where((a) => a['op'] == 'map').single['session'], 'n1');
    await finish(t);
  });
  testWidgets('theme changes keep the request readable and actionable',
      (t) async {
    final f = Fake();
    f.links.add(f.row('in', 'pending'));
    await start(t, f, const Size(620, 600), scale: 1.35);
    addTearDown(t.platformDispatcher.clearPlatformBrightnessTestValue);
    for (final brightness in [Brightness.dark, Brightness.light]) {
      t.platformDispatcher.platformBrightnessTestValue = brightness;
      await t.pumpAndSettle();
      expect(t.getTopLeft(find.text('本机接入')).dx,
          closeTo(t.getTopLeft(find.text('加入协作').first).dx, 2));
      final context = t.element(find.text('新的协作申请'));
      final colors = Theme.of(context).colorScheme;
      expect(colors.brightness, brightness);
      final background = colors.primaryContainer.computeLuminance() + 0.05;
      for (final color in [
        colors.onSurface,
        colors.onSurfaceVariant,
        colors.error
      ]) {
        final ratio = (color.computeLuminance() + 0.05) / background;
        expect(ratio > 1 ? ratio : 1 / ratio, greaterThanOrEqualTo(4.5));
      }
      expect(find.text('仅本次'), findsOneWidget);
      expect(f.requests.where((a) => a['op'] == 'decide'), isEmpty);
    }
    await click(t, find.text('拒绝'));
    expect(f.requests.where((a) => a['op'] == 'decide').single['choice'],
        'reject');
    await finish(t);
  });

  testWidgets('single-use request hides permanent trust and rejects only once',
      (t) async {
    final f = Fake();
    f.links.add({...f.row('in', 'pending'), 'requested': false});
    await start(t, f, const Size(1060, 760));
    expect(find.text('同意并互信'), findsNothing);
    await click(t, find.text('拒绝'));
    expect(f.requests.where((a) => a['op'] == 'decide').single['choice'],
        'reject');
    expect(find.text('已拒绝'), findsWidgets);
    await finish(t);
  });
  testWidgets('empty invite, invalid port, and feedback', (t) async {
    final f = Fake();
    await start(t, f, const Size(1000, 720));
    await click(t, find.byKey(const ValueKey('join')));
    expect(find.text('请粘贴完整的 GeodomLink 邀请'), findsOneWidget);
    expect(f.requests.where((a) => a['op'] == 'join'), isEmpty);
    await click(t, find.byKey(const ValueKey('offer')));
    await t.enterText(find.byType(TextFormField).last, '65536');
    await click(t, find.byKey(const ValueKey('confirm_port')));
    expect(find.textContaining('请输入 1024'), findsOneWidget);
    expect(f.requests.where((a) => a['op'] == 'listen'), isEmpty);
    await finish(t);
  });
  testWidgets('remembering the interface requires a visible choice', (t) async {
    final f = Fake();
    await start(t, f, const Size(540, 650));
    await click(t, find.byKey(const ValueKey('offer')));
    final box = find.byKey(const ValueKey('reopen'));
    expect(t.widget<CheckboxListTile>(box).value, false);
    await click(t, box);
    await click(t, find.byKey(const ValueKey('confirm_port')));
    final settings = f.requests.where((m) => m['op'] == 'listen').single;
    expect(settings['ip'], '127.0.0.1');
    expect(settings['port'], 41866);
    expect(settings['reopen'], true);
    await finish(t);
  });
  testWidgets('existing mapping is separate and cancel is harmless', (t) async {
    final f = Fake();
    final list = await f.call({'op': 'native_list'});
    final rows = list['tunnels'] as List<Data>;
    const uuid = '6ef68bab-3305-439e-bb8e-a0eca3165d60';
    rows.add({
      ...rows.single,
      'device_id': '800080008@…',
      'read_only': true,
      'tunnel_id': uuid,
      'local_port': 55220
    });
    f.slowList = Completer<Data>()..complete(list);
    await start(t, f, const Size(1040, 960));
    await click(t, find.text('端口映射'));
    expect(find.text('入口设备 800080008'), findsOneWidget);
    expect(find.text('入口设备 800080008@…'), findsOneWidget);
    expect(find.text('指定服务器 · 仅查看'), findsOneWidget);
    expect(find.text('映射编号 $uuid'), findsOneWidget);
    expect(find.textContaining('service.invalid:80'), findsNWidgets(2));
    expect(find.text('关闭映射'), findsOneWidget);
    expect(find.text('复制地址'), findsOneWidget);
    expect(find.text('创建映射'), findsNothing);
    await click(t, find.text('关闭映射'));
    expect(find.text('关闭 GeodomDesk 映射？'), findsOneWidget);
    expect(
        find.textContaining('入口 800080008 的 127.0.0.1:55219'), findsOneWidget);
    await click(t, find.text('取消'));
    expect(f.requests.where((a) => a['op'] == 'native_close'), isEmpty);
    await finish(t);
  });
  testWidgets('narrow window help and identity at 135 percent', (t) async {
    final f = Fake();
    await start(t, f, const Size(365, 495), scale: 1.35);
    await click(t, find.byTooltip('关于'));
    expect(find.text('首次协作'), findsOneWidget);
    expect(t.takeException(), isNull);
    await click(t, find.text('知道了'));
    await click(t, find.byTooltip('本机身份'));
    expect(find.text('复制标识'), findsOneWidget);
    expect(t.takeException(), isNull);
    await click(t, find.text('取消'));
    expect(f.requests.where((a) => a['op'] == 'rename'), isEmpty);
    await finish(t);
  });
  testWidgets('recovering keeps original mapping and avoids duplicate joins',
      (t) async {
    final f = Fake();
    f.links.add({
      ...f.row('out', 'recovering'),
      'board': {
        'host': '127.0.0.1',
        'port': 35421,
        'url': 'http://127.0.0.1:35421/test'
      }
    });
    await start(t, f, const Size(1040, 760));
    expect(find.text('恢复中'), findsOneWidget);
    await click(t, find.text('端口映射'));
    expect(find.text('创建映射'), findsNothing);
    expect(find.textContaining('127.0.0.1:35421'), findsOneWidget);
    f.links.first['phase'] = 'ready';
    await t.pump(const Duration(seconds: 1));
    await t.pumpAndSettle();
    expect(find.text('已映射'), findsOneWidget);
    expect(
        f.requests.where((a) => ['join', 'map', 'reconnect'].contains(a['op'])),
        isEmpty);
    await finish(t);
  });

  testWidgets('trusted-only listening never generates an invitation',
      (t) async {
    final f = Fake();
    await start(t, f, const Size(1060, 760));
    await click(t, find.byKey(const ValueKey('allow_trusted')));
    expect(find.text('创建并复制'), findsNothing);
    await click(t, find.text('确认接入'));
    expect(f.requests.where((r) => r['op'] == 'listen').single['trusted_only'],
        true);
    expect(find.text('复制邀请'), findsNothing);
    expect(find.text('新邀请'), findsOneWidget);
    await finish(t);
  });
  testWidgets('cancel an invitation without interrupting an open session',
      (t) async {
    final f = Fake()
      ..host = {
        'addr': '127.0.0.1:41866',
        'invite': 'GL1.synthetic',
        'seconds': 30
      };
    f.links.add(f.row('out', 'ready'));
    await start(t, f, const Size(1060, 750));
    await click(t, find.text('取消邀请'));
    expect(find.text('取消邀请'), findsNothing);
    expect(find.text('已连接'), findsOneWidget);
    expect(f.requests.where((r) => ['disconnect', 'pause'].contains(r['op'])),
        isEmpty);
    await finish(t);
  });
  testWidgets('port input never turns malformed values into a valid port',
      (t) async {
    final f = Fake()..hasPeers = false;
    await start(t, f, const Size(480, 600));
    expect(find.byKey(const ValueKey('allow_trusted')), findsNothing);
    await click(t, find.byKey(const ValueKey('offer')));
    for (final value in ['418660', '-4186', '41a86', '0x408', '65536']) {
      await t.enterText(find.byType(TextFormField).last, value);
      await click(t, find.byKey(const ValueKey('confirm_port')));
      expect(find.textContaining('请输入 1024'), findsOneWidget);
    }
    expect(f.requests.where((r) => r['op'] == 'listen'), isEmpty);
    await t.enterText(find.byType(TextFormField).last, '0');
    await t.pumpAndSettle();
    expect(find.textContaining('请输入 1024'), findsNothing);
    await click(t, find.byKey(const ValueKey('confirm_port')));
    expect(f.requests.where((r) => r['op'] == 'listen').single['port'], 0);
    await finish(t);
  });
  testWidgets(
      'search shortcut, normalized identity and keep filter across tabs',
      (t) async {
    final f = Fake()
      ..extraPeers.add({
        'name': '同名',
        'id': 'a' * 64,
        'addr': '127.0.0.1:54888',
        'os': 'linux',
        'online': true
      });
    await start(t, f, const Size(1040, 750));
    await t.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
    await t.sendKeyEvent(LogicalKeyboardKey.keyF);
    await t.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
    await t.pumpAndSettle();
    final field = find.byKey(const ValueKey('device_search'));
    expect(t.widget<TextField>(field).focusNode!.hasFocus, true);
    await t.enterText(field, 'C0DE CAFE');
    await t.pumpAndSettle();
    expect(find.text('同名'), findsNothing);
    await click(t, find.text('端口映射').first);
    await click(t, find.text('互信设备').first);
    expect(t.widget<TextField>(field).controller!.text, 'C0DE CAFE');
    await t.sendKeyEvent(LogicalKeyboardKey.escape);
    await t.pumpAndSettle();
    expect(find.text('同名'), findsOneWidget);
    final refreshes = f.requests.where((r) => r['op'] == 'refresh').length;
    await t.sendKeyEvent(LogicalKeyboardKey.f5);
    await t.pumpAndSettle();
    expect(f.requests.where((r) => r['op'] == 'refresh').length, refreshes + 1);
    await finish(t);
  });
  testWidgets('quick connect locates actual device and preserves active state',
      (t) async {
    final f = Fake();
    await start(t, f, const Size(420, 520), scale: 1.35);
    await click(t, find.byKey(ValueKey('quick-${f.id}')));
    expect(f.requests.where((r) => r['op'] == 'reconnect').single['id'], f.id);
    expect(find.text('连接中').hitTestable(), findsOneWidget);
    f.links.first['phase'] = 'recovering';
    f.links.first['remaining_seconds'] = 27;
    await t.pump(const Duration(seconds: 1));
    await t.pumpAndSettle();
    expect(find.textContaining('剩余 27 秒'), findsOneWidget);
    await click(t, find.text('互信设备').last);
    expect(find.text('恢复中'), findsOneWidget);
    expect(find.text('暂不可达'), findsNothing);
    expect(find.text('连接'), findsNothing);
    expect(t.takeException(), isNull);
    await finish(t);
  });
  testWidgets(
      'selected peer is visible even among several identically named sessions',
      (t) async {
    final f = Fake();
    for (var i = 0; i < 8; i++) {
      f.links.add({
        ...f.row('out', 'ready'),
        'session': 's$i',
        'id': '$i' * 64,
        'endpoint': '127.0.0.1:${42100 + i}'
      });
    }
    f.links.add(f.row('out', 'ready'));
    await start(t, f, const Size(1080, 560));
    await click(t, find.text('互信设备').first);
    await click(t, find.text('查看协作'));
    expect(
        find.textContaining('127.0.0.1:41866').hitTestable(), findsOneWidget);
    await click(t, find.widgetWithText(OutlinedButton, '端口映射').last);
    expect(find.textContaining('C0DE CAFE').hitTestable(), findsOneWidget);
    await click(t, find.text('指定端口').last);
    await click(t, find.byKey(const ValueKey('confirm_port')));
    expect(f.requests.where((r) => r['op'] == 'map').single['session'], 'n1');
    await finish(t);
  });
  testWidgets('stale cleanup includes the exact mapping identifier', (t) async {
    final f = Fake();
    f.links.add({
      ...f.row('out', 'ready'),
      'board': {
        'port': 45214,
        'host': '127.0.0.1',
        'mapping_id': 'm2',
        'url': 'http://127.0.0.1:45214/test'
      }
    });
    await start(t, f, const Size(1080, 760));
    await click(t, find.text('端口映射').first);
    await click(t, find.text('关闭映射').first);
    final call = f.requests.where((r) => r['op'] == 'unmap').single;
    expect(call['mapping_id'], 'm2');
    expect(call['session'], 'n1');
    await finish(t);
  });
  testWidgets('a delayed join never clears a newly pasted invitation',
      (t) async {
    final f = Fake()..pendingJoin = Completer<Data>();
    await start(t, f, const Size(1080, 760));
    final field = find.byKey(const ValueKey('invite'));
    await t.enterText(field, 'GL1.first');
    await t.tap(find.byKey(const ValueKey('join')));
    await t.pump();
    await t.enterText(field, 'GL1.second');
    f.pendingJoin!.complete({'ok': true, 'id': f.id});
    await t.pumpAndSettle();
    expect(t.widget<TextField>(field).controller!.text, 'GL1.second');
    expect(f.requests.where((r) => r['op'] == 'join').length, 1);
    await finish(t);
  });
  testWidgets(
      'waiting for external mappings leaves approvals and refresh responsive',
      (t) async {
    final f = Fake()..slowList = Completer<Data>();
    await start(t, f, const Size(1090, 750));
    await t.tap(find.text('端口映射').first);
    await t.pump();
    expect(find.byType(LinearProgressIndicator), findsOneWidget);
    f.links.add(f.row('in', 'pending'));
    await t.pump(const Duration(seconds: 1));
    await t.pump();
    expect(find.text('新的协作申请'), findsOneWidget);
    await t.tap(find.text('仅本次'));
    await t.pump();
    await t.pump(const Duration(milliseconds: 100));
    expect(
        f.requests.where((r) => r['op'] == 'decide').single['choice'], 'once');
    expect(find.text('创建映射'), findsOneWidget);
    await t.sendKeyEvent(LogicalKeyboardKey.f5);
    await t.pump();
    expect(f.requests.where((r) => r['op'] == 'native_list').length, 1);
    f.slowList!.complete({'ok': false, 'error': '映射列表暂不可用'});
    await t.pumpAndSettle();
    expect(find.text('映射列表暂不可用'), findsOneWidget);
    expect(find.text('创建映射'), findsOneWidget);
    expect(find.text('新的协作申请'), findsNothing);
    await finish(t);
  });
  testWidgets(
      'startup backs off on repeated failure and manual retry bypasses backoff',
      (t) async {
    final f = Fake()..offline = true;
    await start(t, f, const Size(1030, 730));
    for (var n = 0; n < 12; n++) {
      await t.pump(const Duration(milliseconds: 900));
    }
    expect(f.requests.where((v) => v['op'] == 'snapshot').length, 3);
    f.offline = false;
    await click(t, find.text('重试'));
    expect(find.byKey(const ValueKey('offer')), findsOneWidget);
    final calls = f.requests.length;
    await t.pump(const Duration(milliseconds: 900));
    expect(f.requests.length, greaterThan(calls));
    await finish(t);
  });
  testWidgets(
      'a hidden record cannot hide another identity sharing a session value',
      (t) async {
    final f = Fake();
    f.links.add({...f.row('out', 'closed'), 'name': '设备甲'});
    f.links.add({...f.row('out', 'closed'), 'id': 'd' * 64, 'name': '设备乙'});
    await start(t, f, const Size(1040, 730));
    await click(t, find.text('关闭记录').first);
    expect(find.text('设备甲'), findsNothing);
    expect(find.text('设备乙'), findsOneWidget);
    expect(t.takeException(), isNull);
    await finish(t);
  });
  testWidgets(
      'pending indicator follows approval across tabs without creating another request',
      (t) async {
    final f = Fake();
    await start(t, f, const Size(1050, 730));
    await click(t, find.text('互信设备').first);
    f.links.add(f.row('in', 'pending'));
    await t.pump(const Duration(seconds: 1));
    await t.pumpAndSettle();
    final badge = find.byKey(const ValueKey('pending_badge'));
    expect(badge, findsOneWidget);
    expect(find.byKey(const ValueKey('device_search')), findsOneWidget);
    await click(t, badge);
    expect(find.byKey(ValueKey('quick-${f.id}')), findsNothing);
    await click(t, find.text('仅本次'));
    expect(badge, findsNothing);
    expect(f.requests.where((v) => v['op'] == 'decide').length, 1);
    await finish(t);
  });
  testWidgets('invalid name stays editable and inline correction works',
      (t) async {
    final f = Fake();
    await start(t, f, const Size(480, 640));
    await click(t, find.byTooltip('本机身份'));
    final field = find.byType(TextFormField).last;
    await t.enterText(field, '   ');
    await click(t, find.text('保存'));
    expect(find.text('请输入设备名称'), findsOneWidget);
    await t.enterText(field, '新\u200B名称');
    await click(t, find.text('保存'));
    expect(find.textContaining('可见字符'), findsOneWidget);
    expect(f.requests.where((v) => v['op'] == 'rename'), isEmpty);
    await t.enterText(field, '  工位乙 ');
    await t.testTextInput.receiveAction(TextInputAction.done);
    await t.pumpAndSettle();
    expect(f.requests.where((v) => v['op'] == 'rename').single['name'], '工位乙');
    await finish(t);
  });
  testWidgets('failed save only offers a retry for the revoked identity',
      (t) async {
    final f = Fake()..hasPeers = false;
    f.extraPeers.add({
      'name': '已阻止',
      'id': f.id,
      'addr': '127.0.0.1:41866',
      'os': 'linux',
      'online': null,
      'revocation_pending': true
    });
    f.links.add({...f.row('out', 'revoked'), 'next': 'retry_revocation'});
    await start(t, f, const Size(1050, 760));
    expect(find.text('撤销待保存'), findsOneWidget);
    expect(find.text('已撤销'), findsNothing);
    expect(find.byKey(ValueKey('quick-${f.id}')), findsNothing);
    expect(find.byKey(const ValueKey('allow_trusted')), findsNothing);
    await click(t, find.text('互信设备').first);
    expect(find.text('撤销待保存'), findsOneWidget);
    expect(find.text('连接'), findsNothing);
    expect(find.text('撤销互信'), findsNothing);
    await click(t, find.text('重试撤销'));
    expect(f.requests.where((r) => r['op'] == 'revoke').single['id'], f.id);
    expect(
        f.requests.where((r) => r['op'] == 'reconnect' || r['op'] == 'refresh'),
        isEmpty);
    await finish(t);
  });
  testWidgets(
      'unsaved revocation warns on exit, cancellation keeps the workspace live',
      (t) async {
    final f = Fake()..hasPeers = false;
    f.extraPeers.add(
        {'name': '已阻止', 'id': f.id, 'os': 'linux', 'revocation_pending': true});
    await start(t, f, const Size(1040, 710));
    final request = t.binding.handleRequestAppExit();
    await t.pumpAndSettle();
    expect(find.text('撤销尚未保存'), findsOneWidget);
    await click(t, find.text('取消'));
    expect(await request, AppExitResponse.cancel);
    f.extraPeers.clear();
    await t.pump(const Duration(seconds: 1));
    await t.pumpAndSettle();
    expect(await t.binding.handleRequestAppExit(), AppExitResponse.exit);
    expect(find.byType(AlertDialog), findsNothing);
    await finish(t);
  });
  testWidgets('cancel keeps engine running and explicit exit awaits one stop',
      (t) async {
    final f = Fake()..hasPeers = false;
    f.extraPeers.add(
        {'name': '已阻止', 'id': f.id, 'os': 'linux', 'revocation_pending': true});
    final stopped = Completer<void>();
    var calls = 0;
    await start(t, f, const Size(1040, 710), stop: () {
      calls++;
      return stopped.future;
    });

    final cancelled = handleWindowRequest('close');
    await t.pumpAndSettle();
    await click(t, find.text('取消'));
    expect(await cancelled, 'cancel');
    expect(calls, 0);

    var replied = false;
    final closing = handleWindowRequest('close').then((value) {
      replied = true;
      return value;
    });
    final duplicate = t.binding.handleRequestAppExit();
    await t.pumpAndSettle();
    expect(find.text('撤销尚未保存'), findsOneWidget);
    expect(calls, 0);
    await click(t, find.widgetWithText(FilledButton, '仍然退出'));
    expect(calls, 1);
    expect(replied, isFalse);
    stopped.complete();
    await t.pumpAndSettle();
    expect(await closing, 'exit');
    expect(await duplicate, AppExitResponse.exit);
    expect(calls, 1);
    await finish(t);
  });
  testWidgets('main window close waits for revocation and asks only once',
      (t) async {
    final f = Fake()..pendingRevoke = Completer<Data>();
    await start(t, f, const Size(1040, 710));
    expect(await handleWindowRequest('unknown'), 'cancel');
    await click(t, find.text('互信设备').first);
    await click(t, find.text('撤销互信'));
    await t.tap(find.widgetWithText(FilledButton, '撤销互信'));
    await t.pump(const Duration(milliseconds: 350));
    expect(f.requests.where((r) => r['op'] == 'revoke'), hasLength(1));
    final one = handleWindowRequest('close');
    final two = t.binding.handleRequestAppExit();
    await t.pump();
    expect(find.text('撤销尚未保存'), findsNothing);
    f.hasPeers = false;
    f.extraPeers.add(
        {'name': '已阻止', 'id': f.id, 'os': 'linux', 'revocation_pending': true});
    f.pendingRevoke!.complete({'ok': false, 'error': '无法写入'});
    await t.pumpAndSettle();
    expect(find.text('撤销尚未保存'), findsOneWidget);
    await click(t, find.text('取消'));
    expect(await one, 'cancel');
    expect(await two, AppExitResponse.cancel);
    expect(find.text('重试撤销'), findsOneWidget);
    await finish(t);
  });
  testWidgets('failed polling retains the exit warning until a successful read',
      (t) async {
    final f = Fake()..hasPeers = false;
    f.extraPeers.add(
        {'name': '已阻止', 'id': f.id, 'os': 'linux', 'revocation_pending': true});
    await start(t, f, const Size(1040, 710));
    f.offline = true;
    await t.pump(const Duration(seconds: 1));
    await t.pumpAndSettle();
    expect(find.text('无法打开本机工作区'), findsOneWidget);
    final exit = handleWindowRequest('close');
    await t.pumpAndSettle();
    expect(find.text('撤销尚未保存'), findsOneWidget);
    await click(t, find.text('取消'));
    expect(await exit, 'cancel');
    f.extraPeers.clear();
    f.offline = false;
    await click(t, find.text('重试'));
    expect(await handleWindowRequest('close'), 'exit');
    await finish(t);
  });
  testWidgets(
      'failed interface query can be tried again without stacked dialogs',
      (t) async {
    final f = Fake()..interfaceError = 'unavailable';
    await start(t, f, const Size(1040, 700));
    await click(t, find.byKey(const ValueKey('offer')));
    expect(find.textContaining('未能读取本机地址'), findsOneWidget);
    f.interfaceError = null;
    await click(t, find.byKey(const ValueKey('offer')));
    expect(find.byType(AlertDialog), findsOneWidget);
    await finish(t);
  });

  testWidgets(
      'conditional reads reuse the view and recover from a stale cursor',
      (t) async {
    final f = Fake()
      ..revision = 1
      ..hasPeers = false;
    await start(t, f, const Size(1030, 770));
    final original = t.widget(find.byKey(const ValueKey('offer')));
    await t.pump(const Duration(seconds: 1));
    expect(f.requests.last, {'op': 'poll', 'revision': 1});
    expect(identical(t.widget(find.byKey(const ValueKey('offer'))), original),
        isTrue);
    f.links.add(f.row('in', 'pending'));
    f.revision = 2;
    await t.pump(const Duration(seconds: 1));
    await t.pumpAndSettle();
    expect(find.text('新的协作申请'), findsOneWidget);
    f.wrongCursor = true;
    await t.pump(const Duration(seconds: 1));
    await t.pumpAndSettle();
    expect(find.text('无法打开本机工作区'), findsOneWidget);
    f.wrongCursor = false;
    final retryIndex = f.requests.length;
    await click(t, find.text('重试'));
    expect(f.requests[retryIndex]['op'], 'snapshot');
    expect(find.text('新的协作申请'), findsOneWidget);
    await finish(t);
  });

  testWidgets('only visible devices build and unique search joins once',
      (t) async {
    final f = Fake()..hasPeers = false;
    for (var i = 0; i < 128; i++) {
      f.extraPeers.add({
        'name': '机房 ${i.toString().padLeft(3, '0')}',
        'id': i.toRadixString(16).padLeft(64, '0'),
        'os': 'linux',
        'addr': '127.0.0.1:${41200 + i}',
        'online': true
      });
    }
    await start(t, f, const Size(1040, 760));
    await click(t, find.text('互信设备').first);
    expect(find.text('机房 000'), findsOneWidget);
    expect(find.text('机房 127'), findsNothing);
    expect(find.text('撤销互信').evaluate().length, lessThan(12));
    final field = find.byKey(const ValueKey('device_search'));
    await t.enterText(field, '无匹配项');
    await t.pumpAndSettle();
    expect(find.text('没有匹配的设备'), findsOneWidget);
    await click(t, find.text('清除搜索'));
    expect(find.text('机房 000'), findsOneWidget);
    f.extraPeers.last['revocation_pending'] = true;
    await t.sendKeyEvent(LogicalKeyboardKey.f5);
    await t.pumpAndSettle();
    expect(find.text('机房 127'), findsOneWidget);
    f.extraPeers.last.remove('revocation_pending');
    await t.sendKeyEvent(LogicalKeyboardKey.f5);
    await t.pumpAndSettle();
    expect(find.text('机房 127'), findsNothing);
    await t.enterText(field, '机房 12');
    await t.testTextInput.receiveAction(TextInputAction.search);
    await t.pumpAndSettle();
    expect(f.requests.where((r) => r['op'] == 'reconnect'), isEmpty);
    await t.enterText(field, '机房 127');
    await t.pumpAndSettle();
    expect(find.byKey(ValueKey('peer-${f.extraPeers.last['id']}')),
        findsOneWidget);
    expect(find.text('回车连接'), findsOneWidget);
    await t.testTextInput.receiveAction(TextInputAction.search);
    await t.pumpAndSettle();
    expect(f.requests.where((r) => r['op'] == 'reconnect').single['id'],
        f.extraPeers.last['id']);
    expect(find.text('连接中').hitTestable(), findsOneWidget);
    await click(t, find.text('互信设备').first);
    await t.enterText(field, '机房127');
    await t.pumpAndSettle();
    expect(find.text('回车查看协作'), findsOneWidget);
    await t.testTextInput.receiveAction(TextInputAction.search);
    await t.pumpAndSettle();
    expect(f.requests.where((r) => r['op'] == 'reconnect'), hasLength(1));
    await finish(t);
  });

  testWidgets('rapid navigation reuses lists, F5 refreshes immediately',
      (t) async {
    final f = Fake();
    await start(t, f, const Size(1070, 720));
    for (var i = 0; i < 3; i++) {
      await click(t, find.text('互信设备').first);
      await click(t, find.text('端口映射').first);
    }
    int count(String op) => f.requests.where((r) => r['op'] == op).length;
    expect(count('native_list'), 1);
    expect(count('refresh'), 1);
    await t.sendKeyEvent(LogicalKeyboardKey.f5);
    await t.pumpAndSettle();
    expect(count('native_list'), 2);
    await click(t, find.text('互信设备').first);
    await click(t, find.byTooltip('刷新 (F5)'));
    expect(count('refresh'), 2);
    await finish(t);
  });

  testWidgets('ended rows leave quick connect available and clear locally',
      (t) async {
    final f = Fake();
    f.links.add(f.row('out', 'closed'));
    f.links.add({...f.row('in', 'failed'), 'id': 'e' * 64});
    await start(t, f, const Size(1030, 740));
    expect(find.byKey(ValueKey('quick-${f.id}')), findsOneWidget);
    expect(find.text('已结束'), findsOneWidget);
    expect(find.text('重新连接'), findsNothing);
    await click(t, find.text('清除记录'));
    expect(find.text('已结束'), findsNothing);
    expect(f.requests.where((r) => ['disconnect', 'revoke'].contains(r['op'])),
        isEmpty);
    expect(find.byKey(ValueKey('quick-${f.id}')), findsOneWidget);
    await finish(t);
  });

  for (final op in ['map', 'listen']) {
    testWidgets('occupied $op port keeps settings, retry uses port 0 once',
        (t) async {
      final f = Fake()..failPort = op;
      if (op == 'map') f.links.add(f.row('out', 'ready'));
      await start(t, f, const Size(500, 625), scale: 1.2);
      if (op == 'map') {
        await click(t, find.text('端口映射').last);
        await click(t, find.text('指定端口'));
      } else {
        await click(t, find.byKey(const ValueKey('offer')));
        await click(t, find.byKey(const ValueKey('reopen')));
      }
      await t.enterText(find.byType(TextFormField).last, '31415');
      await click(t, find.byKey(const ValueKey('confirm_port')));
      expect(find.text('本机端口正忙'), findsOneWidget);
      expect(find.text('31415'), findsOneWidget);
      await click(t, find.byKey(const ValueKey('retry_auto')));
      expect(find.byType(AlertDialog), findsNothing);
      final sent = f.requests.where((r) => r['op'] == op).toList();
      expect(sent.map((a) => a['port']), [31415, 0]);
      if (op == 'map') {
        expect(sent.last['session'], 'n1');
        expect(find.text('复制本机链接'), findsOneWidget);
      } else {
        expect(sent.last['ip'], '127.0.0.1');
        expect(sent.last['reopen'], true);
      }
      expect(t.takeException(), isNull);
      await finish(t);
    });
  }

  testWidgets('one tap creates a loopback mapping without a dialog', (t) async {
    final f = Fake();
    f.links.add(f.row('out', 'ready'));
    await start(t, f, const Size(1024, 740));
    await click(t, find.text('端口映射').first);
    await click(t, find.text('创建映射'));
    expect(find.byType(AlertDialog), findsNothing);
    expect(f.requests.where((r) => r['op'] == 'map').single['port'], 0);
    expect(find.text('复制本机链接'), findsOneWidget);
    expect(f.requests.where((r) => r['op'] == 'refresh'), isEmpty);
    await finish(t);
  });

  for (final code in ['stale_session', 'session_ended']) {
    testWidgets('busy mapping rejects double submission and stops on $code',
        (t) async {
      final f = Fake()..slowMap = Completer<Data>();
      f.links.add(f.row('out', 'ready'));
      await start(t, f, const Size(1010, 700));
      await click(t, find.text('端口映射').first);
      await click(t, find.text('指定端口'));
      final done = find.byKey(const ValueKey('confirm_port'));
      await t.tap(done);
      await t.tap(done);
      await t.pump();
      await t.sendKeyEvent(LogicalKeyboardKey.escape);
      await t.pump();
      expect(find.byType(AlertDialog), findsOneWidget);
      expect(f.requests.where((r) => r['op'] == 'map'), hasLength(1));
      f.slowMap!.complete({'ok': false, 'code': code, 'error': '会话已更换'});
      await t.pumpAndSettle();
      expect(find.text('会话已更换'), findsOneWidget);
      expect(done, findsNothing);
      await click(t, find.text('关闭'));
      expect(f.requests.where((r) => r['op'] == 'map'), hasLength(1));
      await finish(t);
    });
  }

  testWidgets('recent history is bounded, expandable and keeps active work',
      (t) async {
    final f = Fake()..hasPeers = false;
    for (var i = 0; i < 12; i++) {
      f.links.add({
        ...f.row('out', 'closed'),
        'id': 'old$i',
        'name': '结束$i',
        'last_seen': 12 - i
      });
    }
    f.links.add(f.row('in', 'ready'));
    await start(t, f, const Size(1050, 720));
    expect(find.text('结束11'), findsOneWidget);
    expect(find.text('结束0'), findsNothing);
    expect(find.text('关闭记录'), findsNWidgets(3));
    await click(t, find.text('查看全部 12 条记录'));
    expect(find.text('关闭记录'), findsNWidgets(12));
    await click(t, find.text('清除记录'));
    expect(find.text('关闭记录'), findsNothing);
    expect(find.text('已连接').hitTestable(), findsOneWidget);
    expect(f.requests.where((r) => r['op'] == 'disconnect'), isEmpty);
    await finish(t);
  });
  testWidgets(
      'keyboard tab switching and live updates do not require a refresh',
      (t) async {
    final f = Fake()..revision = 1;
    f.links.add(f.row('out', 'ready'));
    await start(t, f, const Size(1050, 720));
    Future<void> select(LogicalKeyboardKey key) async {
      await t.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
      await t.sendKeyEvent(key);
      await t.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
      await t.pumpAndSettle();
    }

    await select(LogicalKeyboardKey.digit2);
    final search =
        t.widget<TextField>(find.byKey(const ValueKey('device_search')));
    expect(search.focusNode!.hasFocus, isTrue);
    await select(LogicalKeyboardKey.digit3);
    expect(find.text('本机状态映射'), findsOneWidget);
    await select(LogicalKeyboardKey.digit1);
    f.links.first['received'] = 'finished';
    f.revision = 2;
    await t.pump(const Duration(milliseconds: 260));
    await t.pump();
    expect(find.text('对方 · 已完成'), findsOneWidget);
    await finish(t);
  });
}
