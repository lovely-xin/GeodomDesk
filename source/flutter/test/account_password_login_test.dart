import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/common/widgets/login.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/utils/http_service.dart' as http;
import 'package:flutter_test/flutter_test.dart';

class _Binding extends Fake implements RustdeskImpl {
  String hidePasswordLogin = '';
  String? authenticatedProvider;
  Future<String?>? loginOptionsResponse;
  String token = '';
  final writes = <String>[];
  String? failNextCommonWrite;
  final options = <String, String>{};
  final requests = <Completer<String>>[];
  final requestPaths = <String>[];
  Completer<String>? cachedGroup;

  @override
  String translate(
          {required String name, required String locale, dynamic hint}) =>
      name.replaceAll('{', '').replaceAll('}', '');

  @override
  String mainGetBuildinOption({required String key, dynamic hint}) =>
      key == kOptionHideAccountPasswordLogin ? hidePasswordLogin : '';

  @override
  String mainGetLocalOption({required String key, dynamic hint}) =>
      key == kOptionEnableFlutterHttpOnRust
          ? 'Y'
          : key == 'access_token'
              ? token
              : options[key] ?? '';

  @override
  String getLocalFlutterOption({required String k, dynamic hint}) => '';

  @override
  bool isDisableAb({dynamic hint}) => false;

  @override
  bool isDisableAccount({dynamic hint}) => false;

  @override
  bool isDisableGroupPanel({dynamic hint}) => false;

  @override
  Future<String> mainGetApiServer({dynamic hint}) async =>
      'https://example.com';

  @override
  Future<String> mainGetMyId({dynamic hint}) async => '123456789';

  @override
  Future<String> mainGetUuid({dynamic hint}) async => 'test-device';

  @override
  String mainGetLoginDeviceInfo({dynamic hint}) => '{}';

  @override
  Future<void> mainSetLocalOption(
      {required String key, required String value, dynamic hint}) async {
    writes.add(key);
    if (key == 'access_token') token = value;
    options[key] = value;
  }

  @override
  Future<String> mainLoadRecentPeersForAb(
      {required String filter, dynamic hint}) async => '[]';

  @override
  Future<void> mainLoadRecentPeers({dynamic hint}) async {}

  @override
  Future<void> mainSetCommon(
      {required String key, required String value, dynamic hint}) async {
    writes.add(key);
    if (key == failNextCommonWrite) {
      failNextCommonWrite = null;
      throw StateError('Simulated cache write failure');
    }
    options[key] = value;
  }

  @override
  Future<String> mainLoadGroup({dynamic hint}) => cachedGroup!.future;

  @override
  Future<void> mainClearGroup({dynamic hint}) async {}

  @override
  Future<void> mainSaveGroup({required String json, dynamic hint}) async {
    writes.add('group');
  }

  @override
  Stream<String> mainHttpRequest(
      {required String url,
      required String method,
      String? body,
      required String header,
      dynamic hint}) async* {
    final path = Uri.parse(url).path;
    if (path == '/api/login-options') {
      yield await loginOptionsResponse ??
          jsonEncode({'body': '["oidc/azure"]', 'headers': {}, 'status_code': 200});
      return;
    }
    requestPaths.add(path);
    final reply = Completer<String>();
    requests.add(reply);
    yield await reply.future;
  }

  @override
  Future<void> mainAccountAuth(
      {required String op, required bool rememberMe, dynamic hint}) async {
    authenticatedProvider = op;
  }

  @override
  Future<void> mainAccountAuthCancel({dynamic hint}) async {}

  @override
  Future<String> mainAccountAuthResult({dynamic hint}) async => '';
}

void main() {
  final binding = _Binding();

  setUpAll(() async {
    isTest = true;
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
  });

  setUp(() {
    binding.hidePasswordLogin = '';
    binding.token = '';
    binding.requests.clear();
    binding.requestPaths.clear();
    binding.writes.clear();
    binding.options.clear();
    binding.failNextCommonWrite = null;
    binding.cachedGroup = null;
  });

  String response(Object data, {int status = 200}) => jsonEncode({
        'body': jsonEncode(data),
        'headers': <String, String>{},
        'status_code': status
      });

  Future<void> openLogin(WidgetTester tester) async {
    await tester.pumpWidget(MaterialApp(
      navigatorKey: globalKey,
      home: const Scaffold(),
    ));
    loginDialog();
    addTearDown(gFFI.dialogManager.dismissAll);
    await tester.pumpAndSettle();
  }

  testWidgets('Android login keeps cancel and submit accessible on narrow screens',
      (tester) async {
    final mobile = isMobile;
    isMobile = true;
    addTearDown(() {
      isMobile = mobile;
      return tester.binding.setSurfaceSize(null);
    });
    await tester.binding.setSurfaceSize(const Size(320, 600));
    await openLogin(tester);
    final login = find.widgetWithText(TextButton, 'Login');
    final cancel = find.widgetWithText(TextButton, 'Cancel');
    expect(find.byIcon(Icons.close), findsNothing);
    expect(login, findsOneWidget);
    expect(cancel, findsOneWidget);
    expect(find.text('Continue with Microsoft'), findsOneWidget);
    await tester.enterText(find.byType(TextField).first, 'account');
    await tester.enterText(find.byType(TextField).last, 'fixture');
    await tester.tap(login);
    await tester.pump();
    expect(tester.widget<TextButton>(login).onPressed, isNull);
    expect(binding.requests, hasLength(1));
    await tester.tap(cancel);
    binding.requests.single.complete(response({'error': 'expired'}));
    await tester.pumpAndSettle();
    expect(find.byType(CustomAlertDialog), findsNothing);
    expect(binding.writes, isEmpty);

    binding.hidePasswordLogin = 'Y';
    await openLogin(tester);
    expect(login, findsNothing);
    expect(find.byType(TextField), findsNothing);
    expect(find.text('Continue with Microsoft'), findsOneWidget);
    await tester.tap(cancel);
    await tester.pumpAndSettle();
    expect(tester.takeException(), isNull);
  }, variant: TargetPlatformVariant.only(TargetPlatform.android));

  test('only a verified account can own a new session', () {
    final model = gFFI.userModel;
    addTearDown(() => model.reset());
    final result = {'type': 'access_token', 'access_token': 'session-fixture'};
    expect(() => model.getLoginResponseFromAuthBody(result), throwsFormatException);
    expect(model.isLogin, isFalse);
    model.getLoginResponseFromAuthBody({
      ...result,
      'user': {'name': '极点科技：同名', 'display_name': '同名'}
    });
    expect(model.userName.value, '极点科技：同名');
    expect(model.accountLabel, '同名（科技）');
    model.displayName.value = '';
    expect(model.accountLabel, '同名（科技）');
    expect(model.userName.value, '极点科技：同名');
    model.getLoginResponseFromAuthBody({
      ...result,
      'user': {'name': '同名', 'display_name': '同名'}
    });
    expect(model.accountLabel, '同名（智库）');
    expect(model.userName.value, '同名');
    model.displayName.value = '张三';
    expect(model.accountLabel, '张三（智库）');
    model.userName.value = '';
    expect(model.accountLabel, '');
  });

  testWidgets('cancel and immediate retry isolate two logins to the same URL',
      (tester) async {
    Future<void> submit() async {
      await openLogin(tester);
      await tester.enterText(find.byType(TextField).first, 'account');
      await tester.enterText(find.byType(TextField).last, 'fixture');
      await tester.tap(find.widgetWithText(ElevatedButton, 'Login'));
      await tester.pump();
    }

    await submit();
    expect(binding.requests, hasLength(1));
    await tester.tap(find.byIcon(Icons.close).first);
    await tester.pumpAndSettle();
    await submit();
    expect(binding.requestPaths, ['/api/login', '/api/login']);
    const unavailable = 'Account verification is temporarily unavailable';
    binding.requests.last.complete(response({'error': unavailable}, status: 503));
    await tester.pumpAndSettle();
    expect(find.text(unavailable), findsOneWidget);
    binding.requests.first.complete(response({
      'type': 'access_token',
      'access_token': 'expired-fixture',
      'user': {'name': 'previous account'}
    }));
    await tester.pumpAndSettle();
    expect(binding.writes, isEmpty);
    expect(gFFI.userModel.isLogin, isFalse);
    expect(find.text(unavailable), findsOneWidget);
    await tester.tap(find.widgetWithText(ElevatedButton, 'Login'));
    await tester.pump();
    expect(find.text(unavailable), findsNothing);
    expect(binding.requests, hasLength(3));
    binding.requests.last.complete(response({'type': 'access_token', 'access_token': ''}));
    await tester.pumpAndSettle();
    expect(find.text('Invalid login response'), findsOneWidget);
    expect(binding.writes, isEmpty);
    gFFI.dialogManager.dismissAll();
    await tester.pumpAndSettle();
  });

  testWidgets('verification submits once and cancellation discards a late token',
      (tester) async {
    await tester.pumpWidget(MaterialApp(
      navigatorKey: globalKey,
      home: const Scaffold(),
    ));
    verificationCodeDialog(null, 'challenge', false);
    await tester.pumpAndSettle();
    await tester.enterText(find.byType(TextField).last, '123456');
    await tester.pump();
    expect(binding.requests, hasLength(1));
    final dialog =
        tester.widget<CustomAlertDialog>(find.byType(CustomAlertDialog));
    expect(dialog.onSubmit, isNull);
    gFFI.dialogManager.dismissAll();
    await tester.pumpAndSettle();
    binding.requests.single.complete(response({
      'type': 'access_token',
      'access_token': 'late-fixture',
      'user': {'name': 'old'}
    }));
    await tester.pumpAndSettle();
    expect(binding.writes, isEmpty);
    expect(gFFI.userModel.isLogin, isFalse);
  });

  testWidgets('a delayed 401 cannot sign out the next account', (tester) async {
    binding.token = 'previous';
    gFFI.userModel.refreshCurrentUser();
    gFFI.userModel.refreshCurrentUser();
    await tester.pump();
    expect(binding.requestPaths, ['/api/currentUser']);
    binding.token = 'next';
    binding.requests.single.complete(response({}, status: 401));
    await tester.pump();
    expect(binding.token, 'next');
    expect(binding.writes, isEmpty);
    expect(gFFI.userModel.networkError.value, isEmpty);
  });

  testWidgets('device list retries after a failure without caching an empty list',
      (tester) async {
    binding.token = 'current';
    gFFI.userModel.userName.value = 'account';
    final group = gFFI.groupModel;
    addTearDown(() async {
      gFFI.userModel.userName.value = '';
      await group.reset();
    });

    final emptyPage = response({'total': 0, 'data': []});
    Future<void> reply(String payload) async {
      await tester.pump();
      binding.requests.last.complete(payload);
      await tester.pump();
    }

    final first = group.pull(force: false);
    await reply(emptyPage);
    await reply(response({'error': 'temporary failure'}, status: 503));
    await first;
    expect(group.initialized, isFalse);
    expect(group.groupLoading.value, isFalse);
    expect(binding.writes, isEmpty);

    final second = group.pull(force: false);
    await reply(emptyPage);
    await reply(emptyPage);
    await reply(emptyPage);
    await second;
    expect(group.initialized, isTrue);
    expect(group.groupLoadError.value, isEmpty);
    expect(binding.writes, ['group']);
  });

  testWidgets('a partial directory preserves the cache and allows a normal retry',
      (tester) async {
    binding.token = 'current';
    gFFI.userModel.userName.value = 'account';
    final group = gFFI.groupModel;
    addTearDown(() async {
      gFFI.userModel.userName.value = '';
      await group.reset();
    });
    Future<void> load(String devices, {bool force = true}) async {
      final future = group.pull(force: force);
      await tester.pump();
      for (final payload in [
        response({'error': 'not supported'}, status: 404),
        response({'total': 0, 'data': []}),
        devices,
      ]) {
        binding.requests.last.complete(payload);
        await tester.pump();
      }
      await future;
    }

    final valid = response({'total': 1, 'data': [{'id': '123456789'}]});
    await load(valid);
    expect(group.peers.single.id, '123456789');
    await load(response({'total': 2, 'data': [{'id': '987654321'}]}));
    expect(group.peers.single.id, '123456789');
    expect(group.groupLoadError.value, isNotEmpty);
    expect(binding.writes, ['group']);
    await load(valid, force: false);
    expect(binding.writes, ['group', 'group']);
    expect(group.groupLoadError.value, isEmpty);
  });

  testWidgets('switching companies leaves offline edits for the native owner change',
      (tester) async {
    const owner = 'geodom-recent-sync-account';
    const first = '同名';
    const next = '极点科技：同名';
    binding.token = 'current';
    binding.options.addAll({
      owner: first,
      'geodom-recent-sync-local-owner': first,
      'geodom-recent-sync-removals': jsonEncode({'123456789': 10}),
      'geodom-recent-sync-forgotten': jsonEncode({'987654321': 20}),
    });
    final recent = gFFI.abModel.recentDevices;
    gFFI.userModel.userName.value = next;
    addTearDown(() {
      gFFI.userModel.userName.value = '';
      recent.resetSupport();
    });
    await recent.setSupport(true, 'expired');
    expect(binding.writes, isEmpty);
    await recent.setSupport(true, binding.token);
    expect(binding.writes, ['geodom-recent-cache', owner]);
    expect(binding.options[owner], next);
    binding.writes.clear();
    await recent.setSupport(true, binding.token);
    expect(binding.writes, isEmpty);
  });

  testWidgets('recent sync keeps deletions on short or repeated pages and coalesces refresh',
      (tester) async {
    binding.token = 'current';
    gFFI.userModel.userName.value = 'account';
    final recent = gFFI.abModel.recentDevices;
    final previousType = desktopType;
    desktopType = DesktopType.main;
    addTearDown(() {
      desktopType = previousType;
      gFFI.userModel.userName.value = '';
      recent.resetSupport();
    });
    final bindingReady = recent.setSupport(true, binding.token);
    await tester.pump();
    expect(binding.options['geodom-recent-sync-account'], 'account');
    await bindingReady;
    binding.writes.clear();
    const removals = 'geodom-recent-sync-removals';
    const cache = 'geodom-recent-cache';
    binding.options[removals] = jsonEncode({'123456789': 1});
    final row = {'id': '987654321', 'alias': '测试设备'};
    for (final rows in [[row], [row, row]]) {
      recent.schedule(force: true);
      await tester.pump();
      expect(binding.requestPaths.last, '/api/recent/peers');
      binding.requests.last.complete(response({'total': 2, 'data': rows}));
      await tester.pump();
      expect(recent.syncing.value, isFalse);
      expect(binding.writes, isEmpty);
    }
    // If the snapshot cannot be saved, its stale row must stay hidden.
    final complete = response({'total': 1, 'data': [row]});
    final stale = jsonEncode({'peers': [{'id': '123456789'}]});
    binding.options[cache] = stale;
    binding.failNextCommonWrite = cache;
    recent.schedule(force: true);
    await tester.pump();
    binding.requests.last.complete(complete);
    await tester.pump();
    expect(recent.syncing.value, isFalse);
    expect(binding.writes, [cache]);
    expect(binding.options[cache], stale);
    expect(jsonDecode(binding.options[removals]!), {'123456789': 1});
    binding.writes.clear();

    recent.schedule(force: true);
    await tester.pump();
    recent.schedule(force: true);
    recent.schedule(force: true);
    expect(binding.requests.length, 4);
    binding.requests.last.complete(complete);
    await tester.pump();
    expect(binding.requests.length, 5);
    binding.requests.last.complete(complete);
    await tester.pump();
    expect(binding.options[removals], '{}');
    expect(binding.writes, [cache, removals]);
    expect(jsonDecode(binding.options[cache]!)['peers'][0]['alias'], '测试设备');
    expect(recent.syncing.value, isFalse);
  });

  testWidgets('a delayed device cache cannot replace a new account', (tester) async {
    binding.token = 'previous';
    binding.cachedGroup = Completer<String>();
    final load = gFFI.groupModel.loadCache();
    binding.token = 'next';
    binding.cachedGroup!.complete(jsonEncode({
      'access_token': 'previous',
      'users': [{'name': 'stale'}]
    }));
    await load;
    expect(gFFI.groupModel.users, isEmpty);
    await gFFI.groupModel.reset();
  });

  testWidgets('parallel native requests keep Unicode results in request order',
      (tester) async {
    final uri = Uri.parse('https://example.com/api/users');
    final first = http.get(uri);
    final second = http.get(uri);
    await tester.pump();
    expect(binding.requests, hasLength(2));
    binding.requests.last.complete(response({'name': '第二台'}));
    binding.requests.first.complete(response({'name': '第一台'}));
    expect(jsonDecode(decode_http_response(await first))['name'], '第一台');
    expect(jsonDecode(decode_http_response(await second))['name'], '第二台');
  });

  for (final option in ['', 'N', 'Y']) {
    testWidgets('account password visibility with option "$option"',
        (tester) async {
      binding.hidePasswordLogin = option;
      binding.authenticatedProvider = null;
      await openLogin(tester);
      final hidden = option == 'Y';
      expect(find.byType(TextField), hidden ? findsNothing : findsNWidgets(2));
      expect(find.widgetWithText(ElevatedButton, 'Login'),
          hidden ? findsNothing : findsOneWidget);
      expect(find.text('or'), hidden ? findsNothing : findsOneWidget);
      expect(find.text('Continue with Microsoft'), findsOneWidget);
      final dialog =
          tester.widget<CustomAlertDialog>(find.byType(CustomAlertDialog));
      expect(dialog.onSubmit, hidden ? isNull : isNotNull);
      await tester.tap(find.text('Continue with Microsoft'));
      await tester.pump();
      expect(binding.authenticatedProvider, 'azure');
      gFFI.dialogManager.dismissAll();
      await tester.pumpAndSettle();
    });
  }

  testWidgets('OIDC-only login shows loading before an empty provider response',
      (tester) async {
    binding.hidePasswordLogin = 'Y';
    final response = Completer<String?>();
    binding.loginOptionsResponse = response.future;
    addTearDown(() async {
      binding.loginOptionsResponse = null;
      gFFI.dialogManager.dismissAll();
      await tester.pumpAndSettle();
    });
    await tester.pumpWidget(MaterialApp(
      navigatorKey: globalKey,
      home: const Scaffold(),
    ));
    loginDialog();
    final unavailable = find.text('username-login-disabled-oidc-unavailable');

    // Render the first frame before the zero-delay fetch timer runs.
    await tester.pump();
    expect(find.byType(LinearProgressIndicator), findsOneWidget);
    expect(unavailable, findsNothing);

    await tester.pump(const Duration(milliseconds: 100));
    expect(find.byType(LinearProgressIndicator), findsOneWidget);
    expect(unavailable, findsNothing);

    response.complete(
        jsonEncode({'body': '[]', 'headers': {}, 'status_code': 200}));
    await tester.pumpAndSettle();
    expect(find.byType(LinearProgressIndicator), findsNothing);
    expect(unavailable, findsOneWidget);
    expect(find.text('Retry'), findsNothing);
  });
}
