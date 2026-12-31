import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/common/hbbs/hbbs.dart';
import 'package:flutter_hbb/common/widgets/autocomplete.dart' show AllPeersLoader;
import 'package:flutter_hbb/common/widgets/login.dart';
import 'package:flutter_hbb/common/widgets/peers_view.dart'
    show clearPeerSearch, peerSearchText, peerSearchTextController;
import 'package:flutter_hbb/models/ab_model.dart';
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
  String? tokenAfterSessionWrite;
  String hostId = '123456789';
  bool disablePanels = false;
  int recentLoads = 0;
  int favoriteLoads = 0;
  final writes = <String>[];
  final deviceActions = <String>[];
  final favoriteIds = <String>[];
  final localIds = <String>[];

  @override
  Future<List<String>> mainGetFav({dynamic hint}) async => [...favoriteIds];

  @override
  Future<bool> mainPeerExists({required String id, dynamic hint}) async =>
      localIds.contains(id);

  String? failNextCommonWrite;
  final options = <String, String>{};
  final requests = <Completer<String>>[];
  final requestPaths = <String>[];
  final requestUris = <Uri>[];
  final requestBodies = <String?>[];
  String recentRows = '[]';
  final recentQueries = <Map<String, dynamic>>[];
  String cachedAb = '';
  Completer<String>? delayedAb;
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
  bool isDisableAb({dynamic hint}) => disablePanels;

  @override
  bool isDisableAccount({dynamic hint}) => false;

  @override
  bool isDisableGroupPanel({dynamic hint}) => disablePanels;

  @override
  Future<String> mainGetApiServer({dynamic hint}) async =>
      'https://example.com';

  @override
  Future<String> mainGetMyId({dynamic hint}) async => hostId;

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
      {required String filter, dynamic hint}) async {
    if (filter.startsWith('{')) recentQueries.add(jsonDecode(filter));
    return recentRows;
  }

  @override
  Future<void> mainRemovePeer({required String id, dynamic hint}) async {}

  @override
  Future<String> mainLoadAb({dynamic hint}) async =>
      delayedAb == null ? cachedAb : await delayedAb!.future;

  @override
  Future<void> mainClearAb({dynamic hint}) async {
    writes.add('clear-ab');
    cachedAb = '';
  }

  @override
  Future<void> mainSaveAb({required String json, dynamic hint}) async {
    writes.add('save-ab');
    cachedAb = json;
  }

  @override
  Future<void> mainLoadRecentPeers({dynamic hint}) async {
    recentLoads++;
  }

  @override
  Future<void> mainLoadLanPeers({dynamic hint}) async {}

  @override
  Future<void> mainLoadFavPeers({dynamic hint}) async {
    favoriteLoads++;
  }

  @override
  Future<void> mainSetCommon(
      {required String key, required String value, dynamic hint}) async {
    if (key == failNextCommonWrite) {
      writes.add(key);
      failNextCommonWrite = null;
      throw StateError('Simulated cache write failure');
    }
    if (key == 'geodom-recent-confirm') {
      final result = jsonDecode(value);
      if (result['expected'] != token ||
          result['account'] != options['geodom-recent-sync-account']) {
        throw StateError('Session changed');
      }
      for (final kind in ['removed', 'forgotten']) {
        final confirmed = result[kind] as Map;
        if (confirmed.isEmpty) continue;
        final key = kind == 'removed'
            ? 'geodom-recent-sync-removals'
            : 'geodom-recent-sync-forgotten';
        final pending = jsonDecode(options[key]!) as Map;
        pending.removeWhere((id, revision) => confirmed[id] == revision);
        await mainSetLocalOption(key: key, value: jsonEncode(pending));
      }
      return;
    }
    if (key == 'geodom-account-devices') {
      final data = jsonDecode(value);
      if (data['expected'] != token) throw StateError('Session changed');
      deviceActions.add(data['action']);
      if (data['action'].toString().startsWith('follow-')) {
        for (final ids in [favoriteIds, localIds]) {
          final pos = ids.indexOf(data['ids'][0]);
          if (pos >= 0) ids[pos] = data['ids'][1];
        }
      }
      return;
    }
    if (key == 'geodom-account-session' || key == 'geodom-recent-option') {
      final data = jsonDecode(value);
      if (data['expected'] != token) throw StateError('Session changed');
      if (key == 'geodom-account-session') {
        token = data['token'];
        options['user_info'] = data['user_info'];
        writes.add(key);
        if (tokenAfterSessionWrite != null) token = tokenAfterSessionWrite!;
      } else {
        await mainSetLocalOption(key: data['key'], value: data['value']);
      }
      return;
    }
    writes.add(key);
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
          jsonEncode(
              {'body': '["oidc/azure"]', 'headers': {}, 'status_code': 200});
      return;
    }
    requestPaths.add(path);
    requestUris.add(Uri.parse(url));
    requestBodies.add(body);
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
  Future<String> mainAccountAuthResult({dynamic hint}) async => authResult;
  String authResult = '';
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
    binding.authResult = '';
    binding.token = '';
    binding.tokenAfterSessionWrite = null;
    binding.hostId = '123456789';
    binding.disablePanels = false;
    binding.recentLoads = 0;
    binding.favoriteLoads = 0;
    binding.requests.clear();
    binding.requestPaths.clear();
    binding.requestBodies.clear();
    binding.requestUris.clear();
    binding.recentRows = '[]';
    binding.recentQueries.clear();
    binding.cachedAb = '';
    binding.delayedAb = null;
    binding.writes.clear();
    binding.options.clear();
    binding.deviceActions.clear();
    binding.favoriteIds.clear();
    binding.localIds.clear();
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

  testWidgets(
      'Android login keeps the active field above the landscape keyboard',
      (tester) async {
    final mobile = isMobile;
    isMobile = true;
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(393, 851);
    tester.view.viewInsets = const FakeViewPadding(bottom: 315);
    addTearDown(() {
      isMobile = mobile;
      tester.view.reset();
    });

    await openLogin(tester);
    final account = find.byType(TextField).first;
    final password = find.byType(TextField).last;
    await tester.enterText(account, 'demo');
    await tester.pumpAndSettle();
    tester.view.physicalSize = const Size(851, 393);
    tester.view.viewInsets = const FakeViewPadding(bottom: 249);
    await tester.pumpAndSettle();
    expect(account.hitTestable(), findsOneWidget);
    expect(tester.testTextInput.isVisible, isTrue);
    expect(find.text('demo'), findsOneWidget);

    expect(tester.widget<TextField>(account).textInputAction,
        TextInputAction.next);
    Future<void> switchField(Future<void> Function() move) async {
      final ime = tester.testTextInput;
      ime.log.clear();
      await move();
      await tester.pumpAndSettle();
      final commands = ime.log.map((call) => call.method);
      expect(commands, isNot(contains('TextInput.clearClient')));
      expect(commands, isNot(contains('TextInput.hide')));
      expect(commands.where((m) => m == 'TextInput.setClient'), hasLength(1));
      expect(commands, contains('TextInput.show'));
      expect(ime.isVisible, isTrue);
    }

    await switchField(
        () => tester.testTextInput.receiveAction(TextInputAction.next));
    expect(password.hitTestable(), findsOneWidget);
    expect(tester.widget<TextField>(password).focusNode!.hasFocus, isTrue);
    expect(binding.requests, isEmpty);
    await switchField(() async =>
        tester.widget<TextField>(account).focusNode!.requestFocus());
    expect(tester.widget<TextField>(account).focusNode!.hasFocus, isTrue);
    await switchField(
        () => tester.testTextInput.receiveAction(TextInputAction.next));
    tester.testTextInput.enterText('fixture');
    await tester.pumpAndSettle();
    expect(password.hitTestable(), findsOneWidget);
    tester.view.physicalSize = const Size(393, 851);
    tester.view.viewInsets = const FakeViewPadding(bottom: 315);
    await tester.pumpAndSettle();
    expect(password.hitTestable(), findsOneWidget);
    tester.view.physicalSize = const Size(851, 393);
    tester.view.viewInsets = const FakeViewPadding(bottom: 249);
    await tester.pumpAndSettle();
    expect(password.hitTestable(), findsOneWidget);
    expect(tester.widget<TextField>(password).controller!.text, 'fixture');

    final cancel = find.widgetWithText(TextButton, 'Cancel');
    await tester.ensureVisible(cancel);
    await tester.pumpAndSettle();
    expect(cancel.hitTestable(), findsOneWidget);
    expect(
        find.widgetWithText(TextButton, 'Login').hitTestable(), findsOneWidget);
    await tester.tap(cancel);
    await tester.pumpAndSettle();
    expect(find.byType(CustomAlertDialog), findsNothing);
    expect(tester.testTextInput.isVisible, isFalse);
    expect(binding.requests, isEmpty);
  });

  testWidgets(
      'landscape verification preserves input and can dismiss the keyboard',
      (tester) async {
    final mobile = isMobile;
    isMobile = true;
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(851, 393);
    addTearDown(() {
      isMobile = mobile;
      tester.view.reset();
      gFFI.dialogManager.dismissAll();
    });
    await openLogin(tester);
    await tester.enterText(find.byType(TextField).first, 'account');
    await tester.enterText(find.byType(TextField).last, 'fixture');
    tester.view.viewInsets = const FakeViewPadding(bottom: 249);
    await tester.pumpAndSettle();
    final submit = find.widgetWithText(TextButton, 'Login');
    await tester.ensureVisible(submit);
    await tester.pumpAndSettle();
    await tester.tap(submit);
    await tester.pump();
    binding.requests.single.complete(response({
      'type': HttpType.kAuthResTypeEmailCheck,
      'user': {'name': 'account', 'email': 'a@example.org'},
      'secret': 'challenge',
    }));
    await tester.pumpAndSettle();
    final code = find.byType(TextField).last;
    expect(tester.widget<TextField>(code).focusNode!.hasPrimaryFocus, isTrue);
    expect(tester.testTextInput.isVisible, isTrue);
    tester.testTextInput.enterText('123');
    await tester.pumpAndSettle();
    expect(code.hitTestable(), findsOneWidget);
    tester.testTextInput.hide();
    tester.testTextInput.log.clear();
    tester.view.resetViewInsets();
    await tester.pumpAndSettle();
    expect(tester.testTextInput.isVisible, isFalse);
    expect(tester.testTextInput.log.map((call) => call.method),
        isNot(contains('TextInput.show')));
    expect(tester.widget<TextField>(code).controller!.text, '123');
    await tester.tap(find.text('Cancel').last);
    await tester.pumpAndSettle();
    expect(find.byType(CustomAlertDialog), findsOneWidget);
    expect(binding.requestPaths, ['/api/login']);
    expect(binding.writes, isEmpty);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(find.byType(CustomAlertDialog), findsNothing);
  });

  testWidgets('login options report one error and retry without clearing input',
      (tester) async {
    binding.loginOptionsResponse = Future.value('');
    addTearDown(() => binding.loginOptionsResponse = null);
    await openLogin(tester);
    expect(find.text('network_error_tip'), findsOneWidget);
    expect(find.textContaining('ClientException'), findsNothing);
    await tester.enterText(find.byType(TextField).first, 'account');

    Future<void> retry(List<Object> providers) async {
      binding.loginOptionsResponse = Future.value(response([
        'oidc/', // Superseded when common-oidc is present.
        'common-oidc/${jsonEncode(providers)}',
      ]));
      await tester.tap(find.text('Retry'));
      await tester.pumpAndSettle();
      expect(find.text('account'), findsOneWidget);
      expect(tester.takeException(), isNull);
    }

    await retry([
      {'name': 'azure'},
      {'icon': 12}
    ]);
    expect(find.text('Invalid login response'), findsOneWidget);
    expect(find.text('Continue with Microsoft'), findsNothing);
    await retry([
      {'name': 'azure', 'icon': 1}
    ]);
    expect(find.text('Invalid login response'), findsOneWidget);
    await retry([
      {'name': 'azure', 'icon': ''},
      {'name': '测试'}
    ]);
    expect(find.text('Retry'), findsNothing);
    expect(find.text('Continue with Microsoft'), findsOneWidget);
    expect(find.text('Continue with 测试'), findsOneWidget);
    expect(binding.requests, isEmpty);
    gFFI.dialogManager.dismissAll();
    await tester.pumpAndSettle();
  });

  testWidgets(
      'Android login keeps cancel and submit accessible on narrow screens',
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
    expect(() => model.getLoginResponseFromAuthBody(result),
        throwsFormatException);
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
    binding.requests.last
        .complete(response({'error': unavailable}, status: 503));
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
    binding.requests.last
        .complete(response({'type': 'access_token', 'access_token': ''}));
    await tester.pumpAndSettle();
    expect(find.text('Invalid login response'), findsOneWidget);
    expect(binding.writes, isEmpty);
    gFFI.dialogManager.dismissAll();
    await tester.pumpAndSettle();
  });

  testWidgets(
      'verification submits once and cancellation discards a late token',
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

  testWidgets(
      'email verification allows a corrected code and keeps the session',
      (tester) async {
    addTearDown(() => gFFI.userModel.reset());
    await tester.pumpWidget(MaterialApp(
      navigatorKey: globalKey,
      home: const Scaffold(),
    ));
    final user = UserPayload.fromJson(
        {'name': 'account', 'email': 'account@example.org'});
    final result = verificationCodeDialog(user, 'challenge', true);
    await tester.pumpAndSettle();
    final field = find.byType(TextField).last;
    await tester.enterText(field, 'first1');
    await tester.pump();
    binding.requests.single
        .complete(response({'error': 'Invalid code'}, status: 400));
    await tester.pumpAndSettle();
    expect(find.text('Invalid code'), findsOneWidget);
    expect(binding.writes, isEmpty);
    await tester.enterText(field, 'next02');
    await tester.pump();
    expect(binding.requests, hasLength(2));
    binding.requests.last.complete(response({
      'type': 'access_token',
      'access_token': 'email-session',
      'user': {'name': 'account'}
    }));
    await tester.pumpAndSettle();
    expect(find.byType(CustomAlertDialog), findsNothing);
    expect(await result, isTrue);
    expect(binding.token, 'email-session');
  });

  for (final afterWrite in [false, true]) {
    testWidgets(
        'verification closes when another session wins '
        '${afterWrite ? "after" : "before"} saving the login', (tester) async {
      await tester.pumpWidget(MaterialApp(
        navigatorKey: globalKey,
        home: const Scaffold(),
      ));
      final result = verificationCodeDialog(null, 'challenge', false);
      await tester.pumpAndSettle();
      await tester.enterText(find.byType(TextField).last, '123456');
      await tester.pump();
      if (afterWrite) {
        binding.tokenAfterSessionWrite = 'other-session';
      } else {
        binding.token = 'other-session';
      }
      binding.requests.single.complete(response({
        'type': 'access_token',
        'access_token': 'superseded',
        'user': {'name': 'previous account'}
      }));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 500));
      expect(find.byType(CustomAlertDialog), findsNothing);
      expect(await result, isNot(true));
      expect(binding.token, 'other-session');
      expect(gFFI.userModel.isLogin, isFalse);
      if (!afterWrite) expect(binding.writes, isEmpty);
    });
  }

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

  testWidgets('peer search follows the account, not its display name',
      (tester) async {
    const id = '12345678-1234-1234-1234-123456789abc';
    const other = '12345678-1234-1234-1234-123456789abd';
    final model = gFFI.userModel;
    addTearDown(clearPeerSearch);
    addTearDown(() => model.reset());
    void search() {
      peerSearchTextController.text = 'device';
      peerSearchText.value = 'device';
    }

    void expectSearch(String text) {
      expect(peerSearchTextController.text, text);
      expect(peerSearchText.value, text);
    }

    binding.token = 'established';
    binding.disablePanels = true;
    binding.options['user_info'] = jsonEncode({'name': 'account'});
    model.refreshCurrentUser();
    await tester.pump();
    search();
    binding.requests.single
        .complete(response({'name': 'account', 'account_id': id}));
    await tester.pump();
    expectSearch('device');

    model.refreshCurrentUser();
    await tester.pump();
    binding.requests.last
        .complete(response({'name': 'renamed', 'account_id': id}));
    await tester.pump();
    expectSearch('device');

    binding.options['user_info'] =
        jsonEncode({'name': 'renamed', 'account_id': other});
    model.refreshCurrentUser();
    await tester.pump();
    expectSearch('');
    search();
    binding.requests.last
        .complete(response({'name': 'renamed', 'account_id': id}));
    await tester.pump();
    expectSearch('');
    search();
    await model.reset();
    expectSearch('');
  });

  testWidgets('a legacy refresh cannot downgrade a verified UUID to a name',
      (tester) async {
    const id = '12345678-1234-1234-1234-123456789abc';
    binding.token = 'established';
    binding.disablePanels = true;
    binding.options['user_info'] =
        jsonEncode({'name': 'account', 'account_id': id});
    final model = gFFI.userModel;
    addTearDown(() => model.reset());
    model.refreshCurrentUser();
    await tester.pump();
    binding.requests.single.complete(response({'name': 'account', 'id': 42}));
    await tester.pump();
    expect(binding.token, 'established');
    expect(binding.writes, ['geodom-account-session']);
    expect(jsonDecode(binding.options['user_info']!)['account_id'], id);
    expect(model.accountKey, '\taccount-id:$id');
    expect(model.networkError.value, isEmpty);
  });

  testWidgets('a non-success currentUser body cannot migrate a local profile',
      (tester) async {
    binding.token = 'current';
    binding.options['user_info'] = jsonEncode({'name': 'account'});
    addTearDown(() {
      gFFI.userModel.userName.value = '';
      gFFI.userModel.networkError.value = '';
    });
    gFFI.userModel.refreshCurrentUser();
    await tester.pump();
    expect(binding.requestPaths, ['/api/currentUser']);
    binding.requests.single.complete(response({
      'name': 'account',
      'account_id': '12345678-1234-1234-1234-123456789abc'
    }, status: 503));
    await tester.pump();
    expect(gFFI.userModel.networkError.value, isNotEmpty);
    expect(gFFI.userModel.accountKey, 'account');
    expect(binding.writes, isEmpty);
  });

  testWidgets('recent and favorite events exclude the host and stale accounts',
      (tester) async {
    const first = '12345678-1234-1234-1234-123456789abc';
    const next = '12345678-1234-1234-1234-123456789abd';
    final user = gFFI.userModel;
    final recent = gFFI.recentPeersModel;
    final favorites = gFFI.favoritePeersModel;
    binding.disablePanels = true;
    await user.reset();
    addTearDown(() => user.reset());

    Future<void> deliver(String owner, int order, String id,
        {bool preview = false, bool favorite = false}) async {
      await platformFFI.tryHandle({
        'name': (favorite ? favorites : recent).loadEvent,
        'recentRequest': order.toString(),
        'recentAccount': owner,
        'recentLocalId': '123456789',
        if (preview) 'preview': '1',
        if (preview) 'ids': '555555555',
        'peers': jsonEncode([
          {'id': '123456789', 'platform': 'Linux'},
          {'id': id, 'platform': 'Linux'},
        ]),
      });
    }

    binding.token = 'first';
    final a = {'name': 'same', 'account_id': first, 'is_admin': true};
    binding.options['user_info'] = jsonEncode(a);
    user.refreshCurrentUser();
    await tester.pump();
    binding.requests.single.complete(response(a));
    await tester.pump();
    expect(user.isAdmin.value, isTrue);
    expect([binding.recentLoads, binding.favoriteLoads], [0, 0]);

    for (final model in [recent, favorites]) {
      final favorite = model == favorites;
      await deliver(user.accountKey, 20, '987654321', favorite: favorite);
      expect(model.peers.single.id, '987654321');
      await deliver('same', 22, '111111111', favorite: favorite);
      await deliver(user.accountKey, 19, '222222222', favorite: favorite);
      expect(model.peers.single.id, '987654321');
      await deliver(user.accountKey, 21, '333333333', favorite: favorite);
      expect(model.peers.single.id, '333333333');
    }

    // The new favorites arrive first. The recent page is still in flight.
    final previous = user.accountKey;
    final owner = UserPayload.accountKey('same', next);
    final b = {'name': 'same', 'account_id': next};
    binding.token = 'next';
    binding.options['user_info'] = jsonEncode(b);
    recent.restPeerIds.add('666666666');
    await deliver(owner, 22, '444444444', favorite: true);
    user.refreshCurrentUser();
    expect(user.accountKey, owner);
    expect(user.isAdmin.value, isFalse);
    expect(recent.peers, isEmpty);
    expect(recent.restPeerIds, isEmpty);
    expect(favorites.peers.single.id, '444444444');
    await tester.pump();
    expect([binding.recentLoads, binding.favoriteLoads], [1, 0]);

    await deliver(previous, 99, '111111111');
    await deliver(previous, 99, '111111111', favorite: true);
    await deliver(owner, 22, '888888888', preview: true);
    expect(recent.peers.single.id, '888888888');
    expect(recent.restPeerIds, ['555555555']);
    await deliver(owner, 22, '999999999');
    binding.requests.last.complete(response(b));
    await tester.pump();
    expect(recent.peers.single.id, '999999999');
    expect(recent.restPeerIds, isEmpty);
    expect(favorites.peers.single.id, '444444444');
    expect([binding.recentLoads, binding.favoriteLoads], [1, 0]);

    // Switch back with the first page already queued ahead of the window.
    binding.token = 'return';
    binding.options['user_info'] = jsonEncode(a);
    await deliver(previous, 23, '888888888', preview: true);
    user.refreshCurrentUser();
    expect(recent.peers.single.id, '888888888');
    expect(recent.restPeerIds, ['555555555']);
    expect(favorites.peers, isEmpty);
    await tester.pump();
    expect([binding.recentLoads, binding.favoriteLoads], [1, 1]);
    await deliver(previous, 23, '333333333');
    binding.requests.last.complete(response(a));
    await tester.pump();
    expect(recent.peers.single.id, '333333333');
    expect(recent.restPeerIds, isEmpty);

    binding.token = '';
    user.refreshCurrentUser();
    await tester.pump();
    expect(recent.peers, isEmpty);
    expect(favorites.peers, isEmpty);
  });

  testWidgets('a damaged cached identity can recover from currentUser',
      (tester) async {
    final user = gFFI.userModel;
    await user.reset();
    addTearDown(() => user.reset());
    binding.disablePanels = true;
    user.userName.value = 'previous';
    user.isAdmin.value = true;
    binding.token = 'current';
    binding.options['user_info'] =
        jsonEncode({'name': 'current', 'account_id': 'bad'});
    user.refreshCurrentUser();
    await tester.pump();
    expect(user.isLogin, isFalse);
    expect(user.isAdmin.value, isFalse);
    expect(binding.token, 'current');
    expect(binding.requestPaths, ['/api/currentUser']);
    binding.requests.single.complete(response({'name': 'current'}));
    await tester.pump();
    expect(user.accountKey, 'current');
    expect(user.networkError.value, isEmpty);
  });

  testWidgets('a pending account switch removes focused group suggestions',
      (tester) async {
    final group = gFFI.groupModel;
    final user = gFFI.userModel;
    await group.reset();
    await user.reset();
    addTearDown(group.reset);
    addTearDown(() => user.reset());
    binding.disablePanels = true;
    binding.token = 'previous';
    binding.options['user_info'] = jsonEncode({'name': 'previous'});
    binding.cachedGroup = Completer<String>()
      ..complete(jsonEncode({
        'access_token': binding.token,
        'peers': [
          {'id': '777777777', 'platform': 'Linux'},
        ],
      }));
    await group.loadCache();
    user.refreshCurrentUser();
    await tester.pump();

    final loader = AllPeersLoader(queryOnlines: (_) async {})..init();
    addTearDown(loader.dispose);
    const filter = TextEditingValue(text: '777777777');
    loader.setFocused(true, filter.text);
    expect(loader.optionsFor(filter).single.id, filter.text);

    binding.token = 'next';
    binding.options['user_info'] = jsonEncode({'name': 'next'});
    user.refreshCurrentUser();
    expect(group.peers, isEmpty);
    expect(loader.optionsFor(filter).any((p) => p.id.isNotEmpty), isFalse);
    await tester.pump();
    binding.requests.first.complete(response({}, status: 401));
    binding.requests.last.complete(response({}, status: 503));
    await tester.pump();
    expect(binding.token, 'next');
    expect(user.userName.value, 'next');
    expect(user.networkError.value, isNotEmpty);
    expect(group.peers, isEmpty);
    expect(loader.optionsFor(filter).any((p) => p.id.isNotEmpty), isFalse);
  });

  testWidgets('a changed host ID reloads both lists without editing favorites',
      (tester) async {
    await gFFI.serverModel.fetchID();
    binding.hostId = '987654321';
    await gFFI.serverModel.fetchID();
    for (final model in [gFFI.recentPeersModel, gFFI.favoritePeersModel]) {
      expect(model.localDeviceId, binding.hostId);
    }
    expect(binding.recentLoads, 1);
    expect(binding.favoriteLoads, 1);
    expect(binding.deviceActions, isEmpty);
    binding.hostId = '123456789';
    await gFFI.serverModel.fetchID();
  });

  testWidgets(
      'device list retries after a failure without caching an empty list',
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

  testWidgets(
      'a partial directory preserves the cache and allows a normal retry',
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

    final valid = response({
      'total': 1,
      'data': [
        {'id': '123456789'}
      ]
    });
    await load(valid);
    expect(group.peers.single.id, '123456789');
    await load(response({
      'total': 2,
      'data': [
        {'id': '987654321'}
      ]
    }));
    expect(group.peers.single.id, '123456789');
    expect(group.groupLoadError.value, isNotEmpty);
    expect(binding.writes, ['group']);
    await load(valid, force: false);
    expect(binding.writes, ['group', 'group']);
    expect(group.groupLoadError.value, isEmpty);
  });

  testWidgets('login commits the verified UUID and token together or neither',
      (tester) async {
    final model = gFFI.userModel;
    addTearDown(() => model.reset());
    final data = {
      'type': 'access_token',
      'access_token': 'new-login',
      'user': {
        'name': '同名',
        'account_id': '12345678123412341234123456789ABC',
      }
    };
    const id = '12345678-1234-1234-1234-123456789abc';
    final request = LoginRequest(username: '同名');
    binding.failNextCommonWrite = 'geodom-account-session';
    final failed = model.login(request, isCurrent: () => true);
    await tester.pump();
    final check = expectLater(failed, throwsStateError);
    binding.requests.last.complete(response(data));
    await tester.pump();
    await check;
    expect(binding.token, isEmpty);
    expect(model.isLogin, isFalse);
    final success = model.login(request, isCurrent: () => true);
    await tester.pump();
    binding.requests.last.complete(response(data));
    await tester.pump();
    await success;
    expect(binding.token, 'new-login');
    expect(jsonDecode(binding.options['user_info']!)['account_id'], id);
    expect(model.accountKey, '\taccount-id:$id');
    expect(model.accountLabel, '同名（智库）');
    expect(
        () => model.getLoginResponseFromAuthBody({
              ...data,
              'user': {'name': '同名', 'account_id': 'bad'},
            }),
        throwsFormatException);
    expect(model.accountKey, '\taccount-id:$id');
    model.getLoginResponseFromAuthBody({
      ...data,
      'user': {'name': 'account-id:$id', 'id': 42},
    });
    expect(model.accountKey, 'account-id:$id');
  });

  testWidgets('group cache retains login and device group names',
      (tester) async {
    final group = gFFI.groupModel;
    await group.reset();
    addTearDown(group.reset);
    binding.token = 'cache-owner';
    binding.cachedGroup = Completer<String>()
      ..complete(jsonEncode({
        'access_token': binding.token,
        'peers': [
          {'id': '123456789', 'login_name': '同名', 'device_group_name': '设计'},
          {'id': '987654321', 'loginName': '旧格式'},
        ],
      }));
    await group.loadCache();
    expect(group.peers.first.loginName, '同名');
    expect(group.peers.first.device_group_name, '设计');
    expect(group.peers.last.loginName, '旧格式');
  });

  Future<void> startBooks() async {
    final books = gFFI.abModel;
    await books.reset();
    binding.writes.clear();
    binding.token = 'owner';
    binding.options['geodom-recent-sync-disabled'] = '["account"]';
    gFFI.userModel.userName.value = 'account';
    gFFI.userModel.networkError.value = '';
    addTearDown(() async {
      gFFI.userModel.userName.value = '';
      await books.reset();
    });
  }

  Future<void> bookResponse(WidgetTester tester, String path, Object body,
      {int status = 200}) async {
    await tester.pump();
    expect(binding.requestPaths.last, '/api/ab/$path');
    binding.requests.last.complete(response(body, status: status));
    await tester.pump();
  }

  testWidgets('legacy servers without a personal-book endpoint still load',
      (tester) async {
    await startBooks();
    final books = gFFI.abModel;
    final pull = books.pullAb(force: ForcePullAb.listAndCurrent, quiet: false);
    await bookResponse(tester, 'personal', {}, status: 404);
    expect(binding.requestPaths.last, '/api/ab');
    final pending = books.addPeersTo([
      {'id': '987654321'}
    ], books.currentName.value);
    await tester.pump();
    expect(binding.requests, hasLength(2));
    expect(await pending, isNotNull);
    expect(books.currentAbPeers, isEmpty);
    expect(books.current.canWrite(), isFalse);
    binding.requests.last.complete(response({
      'data': jsonEncode({
        'peers': [
          {'id': '123456789'}
        ],
        'tags': <String>[],
      }),
    }));
    await tester.pump();
    await pull;
    expect(books.legacyMode.value, isTrue);
    expect(books.currentAbPeers.single.id, '123456789');
    expect(books.current.canWrite(), isTrue);
    expect(binding.writes, ['save-ab']);
  });

  testWidgets(
      'legacy edits retain over-quota peers and require a valid refresh',
      (tester) async {
    await startBooks();
    final books = gFFI.abModel;
    final pull = books.pullAb(force: ForcePullAb.listAndCurrent, quiet: false);
    await bookResponse(tester, 'personal', {}, status: 404);
    const ids = ['123456789', '987654321'];
    final valid = response({
      'licensed_devices': 1,
      'data': jsonEncode({
        'peers': [
          for (final id in ids) {'id': id}
        ],
        'tags': ['home'],
      }),
    });
    binding.requests.last.complete(valid);
    await tester.pump();
    await pull;
    final book = books.current;
    expect(book.isFull(), isTrue);
    expect(book.peers.map((p) => p.id), ids);
    final edit = book.changeAlias(id: ids.first, alias: 'desk');
    await tester.pump();
    final body = jsonDecode(jsonDecode(binding.requestBodies.last!)['data']);
    expect([for (final peer in body['peers']) peer['id']], ids);
    binding.requests.last.complete(response({}));
    await tester.pump();
    expect(await edit, isTrue);

    final refresh = books.pullAb(force: ForcePullAb.current, quiet: false);
    await tester.pump();
    binding.requests.last.complete(response({
      'data': jsonEncode({
        'peers': [
          {'id': 'partial'},
          {}
        ],
      }),
    }));
    await tester.pump();
    await refresh;
    expect(book.peers.map((p) => p.id), ids);
    expect(book.tags, ['home']);
    expect(book.canWrite(), isFalse);
    expect(await book.deletePeers([ids.first]), isFalse);
    expect(binding.requests, hasLength(4));

    final retry = books.pullAb(force: null, quiet: true);
    await tester.pump();
    binding.requests.last.complete(valid);
    await tester.pump();
    await retry;
    expect(book.canWrite(), isTrue);
  });

  const forgetId = '123456789';
  String legacyCredential(String hash) => response({
        'data': jsonEncode({
          'peers': [
            {'id': forgetId, 'hash': hash}
          ]
        })
      });
  String postedHash() =>
      jsonDecode(jsonDecode(binding.requestBodies.last!)['data'])['peers']
          .single['hash'];

  Future<void> failLegacyForget(WidgetTester tester,
      {bool fromBook = false}) async {
    await startBooks();
    final books = gFFI.abModel;
    final pull = books.pullAb(force: ForcePullAb.listAndCurrent, quiet: false);
    await bookResponse(tester, 'personal', {}, status: 404);
    binding.requests.last.complete(legacyCredential('previous'));
    await tester.pump();
    await pull;

    expect(books.hasRecentBookPassword(forgetId), isTrue);
    final forget = books.forgetPeerPassword(forgetId, fromBook: fromBook);
    await tester.pump();
    expect(postedHash(), '');
    expect(books.forgetPeerPassword(forgetId, fromBook: fromBook), same(forget));
    binding.requests.last.complete(response({'error': 'busy'}, status: 503));
    await tester.pump();
    expect(binding.requests, hasLength(4));
    expect(binding.requestBodies.last, isNull);
    binding.requests.last.complete(response({}, status: 503));
    await tester.pump();
    expect(await forget, (local: true, book: false));
    expect(binding.deviceActions, ['forget']);
    expect(books.hasRecentBookPassword(forgetId), isTrue);
    expect(books.currentAbPeers.single.hash, 'previous');
    expect(books.current.canWrite(), isFalse);
    expect(books.canForgetBookPassword(books.current), isTrue);
    expect(binding.writes, ['save-ab']);
  }

  testWidgets('a rejected legacy forget refreshes on the next menu action',
      (tester) async {
    await failLegacyForget(tester);
    final books = gFFI.abModel;
    final retry = books.forgetPeerPassword(forgetId, fromBook: false);
    await tester.pump();
    expect(binding.requests, hasLength(5));
    expect(binding.requestBodies.last, isNull);
    expect(books.forgetPeerPassword(forgetId, fromBook: false), same(retry));
    binding.requests.last.complete(legacyCredential('previous'));
    await tester.pump();
    expect(binding.requests, hasLength(6));
    expect(postedHash(), '');
    binding.requests.last.complete(response({}));
    await tester.pump();
    expect(await retry, (local: true, book: true));
    expect(books.hasRecentBookPassword(forgetId), isFalse);
    expect(books.currentAbPeers.single.hash, isEmpty);
    final cache = jsonDecode(binding.cachedAb)['ab_entries'].single;
    expect(cache['peers'].single['hash'], isEmpty);
    expect(binding.requests, hasLength(6));
    expect(binding.deviceActions, ['forget', 'forget']);
  });

  testWidgets('legacy retry leaves a credential already cleared by the server alone',
      (tester) async {
    await failLegacyForget(tester, fromBook: true);
    final books = gFFI.abModel;
    final retry = books.forgetPeerPassword(forgetId, fromBook: true);
    await tester.pump();
    expect(binding.requestBodies.last, isNull);
    binding.requests.last.complete(legacyCredential(''));
    await tester.pump();
    expect(await retry, (local: true, book: true));
    expect(books.currentAbPeers.single.hash, isEmpty);
    expect(binding.requests, hasLength(5), reason: 'no second whole-book POST');
  });

  for (final change in ['account', 'book']) {
    testWidgets('legacy forget retry stops when the $change changes',
        (tester) async {
      await failLegacyForget(tester);
      final books = gFFI.abModel;
      final previous = books.current;
      final retry = books.forgetPeerPassword(forgetId, fromBook: false);
      await tester.pump();
      expect(binding.requests, hasLength(5));
      expect(binding.requestBodies.last, isNull);
      if (change == 'account') {
        binding.token = 'next';
        books.discardStaleSession(binding.token);
      } else {
        books.addressbooks[previous.name()] = LegacyAb();
      }
      binding.requests.last.complete(legacyCredential('previous'));
      await tester.pump();
      expect(await retry, (local: false, book: false));
      expect(books.canForgetBookPassword(previous), isFalse);
      expect(binding.requests, hasLength(5));
      expect(binding.deviceActions, ['forget']);
      expect(binding.writes, ['save-ab']);
    });
  }

  testWidgets('an offline or failed legacy refresh never authorizes a write',
      (tester) async {
    await failLegacyForget(tester, fromBook: true);
    final books = gFFI.abModel;
    gFFI.userModel.networkError.value = 'offline';
    expect(books.canForgetBookPassword(books.current), isFalse);
    expect(await books.forgetPeerPassword(forgetId, fromBook: true),
        (local: false, book: false));
    expect(binding.requests, hasLength(4));
    gFFI.userModel.networkError.value = '';
    final retry = books.forgetPeerPassword(forgetId, fromBook: true);
    await tester.pump();
    expect(binding.requestBodies.last, isNull);
    binding.requests.last.complete(response({}, status: 503));
    await tester.pump();
    expect(await retry, (local: false, book: false));
    expect(books.current.canWrite(), isFalse);
    expect(books.currentAbPeers.single.hash, 'previous');
    expect(binding.requests, hasLength(5));
    expect(binding.deviceActions, ['forget']);
    expect(binding.writes, ['save-ab']);
  });

  testWidgets('local passwords and separate recents never edit the book',
      (tester) async {
    await startBooks();
    final books = gFFI.abModel;
    const id = '123456789';
    expect(await books.forgetPeerPassword(id, fromBook: false),
        (local: true, book: true));
    expect(binding.requests, isEmpty);
    final pull = books.pullAb(force: ForcePullAb.listAndCurrent, quiet: false);
    await bookResponse(tester, 'personal', {}, status: 404);
    binding.requests.last.complete(response({
      'data': jsonEncode({
        'peers': [
          {'id': id, 'hash': 'previous'}
        ]
      })
    }));
    await tester.pump();
    await pull;
    books.recentDevices.supported.value = true;
    expect(books.hasRecentBookPassword(id), isFalse);
    expect(await books.forgetPeerPassword(id, fromBook: false),
        (local: true, book: true));
    expect(books.currentAbPeers.single.hash, 'previous');
    expect(binding.requests, hasLength(2));
    expect(binding.deviceActions, ['forget', 'forget']);
  });

  testWidgets('offline legacy cache stays visible only to its own session',
      (tester) async {
    await startBooks();
    final books = gFFI.abModel;
    binding.cachedAb = jsonEncode({
      'access_token': binding.token,
      'ab_entries': [
        {
          'name': 'Legacy address book',
          'peers': [
            {'id': '123456789'}
          ],
          'tags': ['home'],
        }
      ],
    });
    await books.loadCache();
    gFFI.userModel.networkError.value = 'offline';
    await books.pullAb(force: ForcePullAb.current, quiet: true);
    expect(books.allPeers().single.id, '123456789');
    expect(books.current.canWrite(), isFalse);
    expect(books.addressBooksCanWrite(), isEmpty);
    expect(binding.requests, isEmpty);

    binding.token = 'next';
    expect(books.allPeers(), isEmpty);
    gFFI.userModel.refreshCurrentUser();
    expect(books.currentAbPeers, isEmpty);
    expect(books.currentAbTags, isEmpty);
    expect(books.idExistIn('123456789'), isEmpty);
    await tester.pump();
    expect(binding.requestPaths, ['/api/currentUser']);
    binding.requests.single.complete(response({}, status: 503));
    await tester.pump();
    expect(books.addressbooks, isEmpty);
    expect(binding.writes, isEmpty);
  });

  testWidgets(
      'restoring a book never clears caches or adopts a delayed account',
      (tester) async {
    await startBooks();
    final books = gFFI.abModel;
    binding.cachedAb = jsonEncode({
      'access_token': binding.token,
      'ab_entries': [
        {
          'guid': 'my-book',
          'name': 'My address book',
          'peers': [
            {'id': '123456789'}
          ],
        }
      ],
    });
    binding.options['geodom-recent-cache'] = 'keep';
    await books.loadCache();
    await tester.pump();
    expect(books.currentAbPeers.single.id, '123456789');
    expect(binding.writes, isEmpty);
    expect(binding.options['geodom-recent-cache'], 'keep');
    binding.token = 'second';
    binding.delayedAb = Completer<String>();
    final load = books.loadCache();
    binding.token = 'third';
    binding.delayedAb!.complete(binding.cachedAb.replaceAll('owner', 'second'));
    await load;
    expect(books.addressbooks, isEmpty);
    expect(binding.writes, isEmpty);
  });

  testWidgets('a delayed personal-book 401 cannot block or reset a new session',
      (tester) async {
    await startBooks();
    final books = gFFI.abModel;
    final old = books.pullAb(force: ForcePullAb.listAndCurrent, quiet: false);
    await tester.pump();
    expect(binding.requestPaths.single, '/api/ab/personal');
    binding.token = 'next';
    final fresh = books.pullAb(force: ForcePullAb.listAndCurrent, quiet: false);
    await tester.pump();
    expect(binding.requests, hasLength(2));
    binding.requests.first
        .complete(response({'error': 'expired'}, status: 401));
    await tester.pump();
    await old;
    expect(binding.token, 'next');
    expect(binding.writes, isEmpty);
    await bookResponse(tester, 'personal', {'guid': 'mine'});
    await bookResponse(tester, 'settings', {'max_peer_one_ab': 200});
    await bookResponse(tester, 'shared/profiles', {'total': 0, 'data': []});
    await bookResponse(tester, 'peers', {'total': 0, 'data': []});
    await bookResponse(tester, 'tags/mine', []);
    await fresh;
    expect(books.current.sharedProfile()?.guid, 'mine');
    expect(books.abPullError.value, isEmpty);
    expect(binding.token, 'next');
    expect(binding.writes, ['save-ab']);
  });

  testWidgets('shared names never replace personal or redirect a selected GUID',
      (tester) async {
    await startBooks();
    final books = gFFI.abModel;
    final pull = books.pullAb(force: ForcePullAb.listAndCurrent, quiet: false);
    await bookResponse(tester, 'personal', {'guid': 'my-book'});
    await bookResponse(tester, 'settings', {'max_peer_one_ab': 200});
    final shared = [
      {'name': 'My address book', 'guid': 'reserved', 'owner': '甲', 'rule': 2},
      {'name': '相同', 'guid': 'first', 'owner': '甲', 'rule': 1},
      {'name': '相同', 'guid': 'second', 'owner': '乙', 'rule': 2},
    ];
    await bookResponse(tester, 'shared/profiles', {'total': 3, 'data': shared});
    await bookResponse(tester, 'peers', {'total': 0, 'data': []});
    await bookResponse(tester, 'tags/my-book', []);
    await pull;
    final names = books.addressBookNames();
    expect(names, hasLength(4));
    expect(names.map(books.translatedName).toSet(), hasLength(4));
    expect(books.current.isPersonal(), isTrue);
    expect(books.current.sharedProfile()?.guid, 'my-book');
    expect(books.addressbooks[names[1]]!.isPersonal(), isFalse);
    expect(books.addressBooksCanWrite(), isNot(contains(names[2])));
    final choose = books.setCurrentName(names[3]);
    await tester.pump();
    expect(binding.requestUris.last.queryParameters['ab'], 'second');
    await bookResponse(tester, 'peers', {'total': 0, 'data': []});
    await bookResponse(tester, 'tags/second', []);
    await choose;
    final update = books.current.changeAlias(id: '123456789', alias: '改名');
    await tester.pump();
    expect(binding.requestPaths.last, '/api/ab/peer/update/second');
    binding.requests.last
        .complete(jsonEncode({'status_code': 200, 'body': '', 'headers': {}}));
    await tester.pump();
    expect(await update, isTrue);
    final refresh =
        books.pullAb(force: ForcePullAb.listAndCurrent, quiet: false);
    await bookResponse(tester, 'personal', {'guid': 'my-book'});
    await bookResponse(tester, 'shared/profiles', {
      'total': 1,
      'data': [shared[1]]
    });
    await bookResponse(tester, 'peers', {'total': 0, 'data': []});
    await bookResponse(tester, 'tags/my-book', []);
    await refresh;
    expect(books.current.sharedProfile()?.guid, 'my-book');
    expect(books.addressbooks.containsKey(names[3]), isFalse);
  });

  testWidgets(
      'incomplete pages, duplicate rows and tag errors preserve prior data',
      (tester) async {
    await startBooks();
    final books = gFFI.abModel;
    final pull = books.pullAb(force: ForcePullAb.listAndCurrent, quiet: false);
    await bookResponse(tester, 'personal', {'guid': 'mine'});
    await bookResponse(tester, 'settings', {'max_peer_one_ab': 200});
    await bookResponse(tester, 'shared/profiles', {'total': 0, 'data': []});
    await bookResponse(tester, 'peers', {
      'total': 1,
      'data': [
        {'id': 'original'}
      ]
    });
    await bookResponse(tester, 'tags/mine', [
      {'name': 'original-tag', 'color': 1}
    ]);
    await pull;
    final snapshot = binding.cachedAb;
    binding.writes.clear();
    final page = List.generate(100, (i) => {'id': 'device-$i'});
    for (final mode in [
      'short',
      'duplicate',
      'changed-total',
      'status',
      'tags'
    ]) {
      final retry = books.pullAb(force: ForcePullAb.current, quiet: false);
      await bookResponse(tester, 'peers', {
        'total': 101,
        'data': mode == 'short' ? page.take(99).toList() : page,
      });
      if (mode != 'short') {
        await bookResponse(
            tester,
            'peers',
            {
              'total': mode == 'changed-total' ? 102 : 101,
              'data': [
                mode == 'duplicate' ? page.first : {'id': 'last'}
              ],
            },
            status: mode == 'status' ? 503 : 200);
      }
      if (mode == 'tags') {
        await bookResponse(tester, 'tags/mine', [], status: 503);
      }
      await retry;
      expect(books.abPullError.value, isNotEmpty, reason: mode);
      expect(books.currentAbPeers.single.id, 'original');
      expect(books.currentAbTags.single, 'original-tag');
      expect(binding.cachedAb, snapshot);
      expect(binding.writes, isEmpty);
    }
    final retry = books.pullAb(force: null, quiet: false);
    await bookResponse(tester, 'peers', {
      'total': 1,
      'data': [
        {'id': 'updated'}
      ]
    });
    await bookResponse(tester, 'tags/mine', []);
    await retry;
    expect(books.currentAbPeers.single.id, 'updated');
    expect(books.abPullError.value, isEmpty);
    expect(binding.writes, ['save-ab']);
  });

  testWidgets(
      'switching companies leaves offline edits for the native owner change',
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

  testWidgets(
      'recent sync keeps deletions on short or repeated pages and coalesces refresh',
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
    for (final rows in [
      [row],
      [row, row]
    ]) {
      recent.schedule(force: true);
      await tester.pump();
      expect(binding.requestPaths.last, '/api/recent/peers');
      binding.requests.last.complete(response({'total': 2, 'data': rows}));
      await tester.pump();
      expect(recent.syncing.value, isFalse);
      expect(binding.writes, isEmpty);
    }
    // If the snapshot cannot be saved, its stale row must stay hidden.
    final complete = response({
      'total': 1,
      'data': [row]
    });
    final stale = jsonEncode({
      'peers': [
        {'id': '123456789'}
      ]
    });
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

  Future<GeodomRecentSync> startRecent() async {
    binding.token = 'sync-fixture';
    gFFI.userModel.userName.value = 'account';
    final recent = gFFI.abModel.recentDevices;
    final previousType = desktopType;
    desktopType = DesktopType.main;
    addTearDown(() {
      desktopType = previousType;
      gFFI.userModel.userName.value = '';
      recent.resetSupport();
    });
    await recent.setSupport(true, binding.token, edits: true);
    binding.writes.clear();
    return recent;
  }

  Map<String, dynamic> localRow(String id, int time,
          {String hash = '', Map<String, int> edits = const {}}) =>
      {
        'id': id,
        'alias': '本机别名',
        'platform': 'Linux',
        'hash': hash,
        'geodom_recent':
            jsonEncode({'timestamp': time, 'view_style': 'adaptive'}),
        if (edits.isNotEmpty) 'geodom_edit_times': jsonEncode(edits),
      };

  Future<void> snapshot(
      WidgetTester tester, List<Map<String, dynamic>> rows) async {
    await tester.pump();
    expect(binding.requestPaths.last, '/api/recent/peers');
    binding.requests.last
        .complete(response({'total': rows.length, 'data': rows}));
    await tester.pump();
  }

  Future<Map<String, dynamic>> acknowledge(WidgetTester tester,
      {int status = 200}) async {
    expect(binding.requestPaths.last, '/api/recent/peer');
    final sent =
        jsonDecode(binding.requestBodies.last!) as Map<String, dynamic>;
    binding.requests.last.complete(jsonEncode({
      'status_code': status,
      'body': '',
      'headers': <String, String>{},
    }));
    await tester.pump();
    return sent;
  }

  testWidgets('edit a cloud-only favorite after an account snapshot, then verify the move',
      (tester) async {
    final recent = await startRecent();
    const from = 'Cloud_A';
    const to = 'Cloud_B';
    binding.favoriteIds.add(from);
    final old = localRow(from, 100, hash: base64Encode(List.filled(32, 4)));
    // A server without the feature must not receive a destructive fallback.
    expect(await recent.replaceDeviceId(from, to, favorite: true), RecentIdMove.unavailable);
    expect(binding.deviceActions, isEmpty);
    expect(binding.requests, isEmpty);
    await recent.setSupport(true, binding.token, edits: true, revisions: true, moves: true);
    recent.schedule(force: true);
    await tester.pump();
    final edited = recent.replaceDeviceId(from, to, favorite: true);
    await snapshot(tester, [old]);
    if (binding.requestPaths.last == '/api/recent/peers') {
      // A legacy snapshot without a version is never reused.
      await snapshot(tester, [old]);
    }
    await snapshot(tester, [old]);
    expect(binding.deviceActions, ['check-favorite-cloud']);
    final request = await acknowledge(tester);
    expect(request.keys, unorderedEquals(['move_from', 'move_to', 'move_id', 'base_revision']));
    expect(request['move_from'], from);
    expect(request['move_to'], to);
    expect(request['base_revision'], 100);
    expect(binding.deviceActions, ['check-favorite-cloud']);
    final rows = [
      {
        'id': from,
        'geodom_recent': jsonEncode({
          'removed': true, 'timestamp': 120, 'moved_to': to,
          'move_id': request['move_id'], 'move_base': 100,
        }),
      },
      localRow(to, 120),
    ];
    await snapshot(tester, rows);
    expect(await edited, isNull);
    expect(binding.deviceActions, ['check-favorite-cloud', 'follow-recent-cloud']);
    expect(binding.favoriteIds, [to]);
    expect(binding.favoriteLoads, greaterThan(0));
    await snapshot(tester, rows);
    expect(binding.requestPaths.where((p) => p == '/api/recent/peer'), hasLength(1));
    expect(binding.deviceActions, hasLength(2));
    expect(binding.options['geodom-recent-sync-removals'] ?? '', isEmpty);
    expect(recent.syncing.value, isFalse);
  });

  testWidgets('a second signed-in client follows a confirmed move without a write',
      (tester) async {
    final recent = await startRecent();
    await recent.setSupport(true, binding.token, edits: true, revisions: true, moves: true);
    binding.favoriteIds.add('Remote_A');
    binding.localIds.add('Remote_A');
    recent.schedule(force: true);
    await snapshot(tester, [
      {
        'id': 'Remote_A',
        'geodom_recent': jsonEncode({
          'removed': true, 'timestamp': 140, 'moved_to': 'Remote_B',
          'move_id': '00000000-0000-4000-8000-000000000004', 'move_base': 130,
        }),
      },
      localRow('Remote_B', 140),
    ]);
    expect(binding.deviceActions, ['follow-recent']);
    expect(binding.favoriteIds, ['Remote_B']);
    expect(binding.localIds, ['Remote_B']);
    expect(binding.requestPaths, ['/api/recent/peers']);
    expect(recent.syncing.value, isFalse);
  });

  testWidgets('verified recent sync runs while the book list is incomplete',
      (tester) async {
    await startRecent();
    Timer? periodic;
    late final AbModel books;
    isTest = false;
    try {
      books = runZoned(() => AbModel(WeakReference(gFFI)),
          zoneSpecification: ZoneSpecification(
        createPeriodicTimer: (self, parent, zone, duration, callback) {
          return periodic =
              parent.createPeriodicTimer(zone, duration, callback);
        },
      ));
    } finally {
      isTest = true;
    }
    try {
      const disabled = 'geodom-recent-sync-disabled';
      binding.options[disabled] = '["account"]';
      final pull =
          books.pullAb(force: ForcePullAb.listAndCurrent, quiet: false);
      await bookResponse(tester, 'personal', {'guid': 'mine'});
      await bookResponse(tester, 'settings', {'geodom_recent_store': 1});
      await bookResponse(tester, 'shared/profiles', {}, status: 503);
      await pull;
      expect(books.listInitialized, isFalse);
      expect(books.recentDevices.supported.value, isTrue);
      // A saved capability only belongs to the verified session. A second
      // window changing the opt-out must not cause a probe for a new login.
      final token = binding.token;
      binding.token = 'another-account';
      binding.options.remove(disabled);
      await tester.pump(const Duration(milliseconds: 500));
      expect(binding.requestPaths, hasLength(3));
      binding.token = token;
      await tester.pump(const Duration(seconds: 3));
      await snapshot(tester, []);
      expect(binding.requestPaths.skip(3), ['/api/recent/peers']);
      expect(books.recentDevices.syncing.value, isFalse);
    } finally {
      periodic?.cancel();
      WidgetsBinding.instance.removeObserver(books.recentDevices);
      books.recentDevices.resetSupport();
    }
  });

  testWidgets(
      'offline rename cannot resend a forgotten hash, explicit save can',
      (tester) async {
    final recent = await startRecent();
    final saved = base64Encode(List.filled(32, 4));
    const id = '123456789';
    final cleared = {
      'id': id,
      'hash': '',
      'geodom_recent': jsonEncode({
        'timestamp': 200,
        'hash_updated_at': 180,
        'edited_fields': ['alias'],
      }),
    };
    binding.recentRows = jsonEncode([
      localRow(id, 300,
          hash: saved, edits: {'hash': 100, 'alias': 290, 'view_style': 260}),
    ]);
    recent.schedule(force: true);
    await snapshot(tester, [cleared]);
    final alias = await acknowledge(tester);
    expect(alias.containsKey('hash'), isFalse);
    expect(alias.containsKey('geodom_edit_times'), isFalse);
    expect(jsonDecode(alias['geodom_recent'])['edit_fields'],
        ['alias', 'view_style']);
    final renamed = {
      ...cleared,
      'geodom_recent': jsonEncode({'timestamp': 300, 'hash_updated_at': 180}),
    };
    await snapshot(tester, [renamed]);
    expect(recent.syncing.value, isFalse);

    binding.recentRows = jsonEncode([
      localRow(id, 360, hash: saved, edits: {'hash': 350})
    ]);
    recent.schedule(force: true);
    await snapshot(tester, [renamed]);
    final remembered = await acknowledge(tester);
    expect(remembered['hash'], saved);
    final active = {
      ...remembered,
      'geodom_recent': jsonEncode({'timestamp': 360, 'hash_updated_at': 360}),
    };
    await snapshot(tester, [active]);
    binding.recentRows = jsonEncode([
      localRow(id, 420, hash: saved, edits: {'hash': 350})
    ]);
    recent.schedule(force: true);
    await snapshot(tester, [active]);
    // The clock moved back after a settings write. The visit still follows the cloud row.
    expect(binding.requestPaths.last, '/api/recent/peers');
    binding.recentRows = jsonEncode([
      {
        ...localRow(id, 390, hash: saved, edits: {'hash': 350}),
        'geodom_visited_at': '385',
      }
    ]);
    recent.schedule(force: true);
    await snapshot(tester, [active]);
    final passive = await acknowledge(tester);
    expect(binding.recentQueries.last['known'][id], 360);
    expect(binding.recentQueries.last['reviewed'], isNull);
    expect(binding.recentQueries.last['unchanged'], {id: 420});
    expect(passive['platform'], 'Linux');
    expect(passive.containsKey('hash'), isFalse);
    expect(jsonDecode(passive['geodom_recent']).containsKey('edit_fields'),
        isFalse);
    await snapshot(tester, [passive]);
    expect(recent.syncing.value, isFalse);
  });

  testWidgets(
      'rebase only the newer fields of an offline edit and refresh after a conflict',
      (tester) async {
    final recent = await startRecent();
    await recent.setSupport(true, binding.token, edits: true, revisions: true);
    const id = '123456789';
    final saved = base64Encode(List.filled(32, 2));
    binding.recentRows = jsonEncode([
      localRow(id, 300,
          hash: saved, edits: {'alias': 280, 'view_style': 270, 'hash': 190}),
    ]);
    final cloud = {
      'id': id,
      'alias': 'Current',
      'geodom_recent': jsonEncode({
        'timestamp': 400,
        'hash_updated_at': 180,
        'edited_fields': ['alias', 'view_style'],
        'edit_versions': {'alias': 320, 'view_style': 220},
      }),
    };
    recent.schedule(force: true);
    await snapshot(tester, [cloud]);
    final sent = await acknowledge(tester, status: 409);
    expect(sent.containsKey('alias'), isFalse);
    expect(sent.containsKey('hostname'), isFalse);
    expect(sent['hash'], saved);
    expect(jsonDecode(sent['geodom_recent']), {
      'timestamp': 401,
      'visit': {'at': 400, 'revision': 401},
      'view_style': 'adaptive',
      'edit_fields': ['view_style'],
      'edit_times': {'view_style': 270, 'hash': 190},
      'base_revision': 400,
    });
    final deleted = {
      'id': id,
      'geodom_recent': jsonEncode({'timestamp': 450, 'removed': true}),
    };
    await snapshot(tester, [deleted]);
    expect(recent.syncing.value, isFalse);
    recent.schedule(force: true);
    await snapshot(tester, [deleted]);
    expect(recent.syncing.value, isFalse);
    expect(binding.requestPaths.where((p) => p == '/api/recent/peer'),
        hasLength(1));
    expect(binding.recentQueries.last['reviewed'][id], isNull);
  });

  testWidgets('row-only alias changes invalidate the prior field timestamps',
      (tester) async {
    final recent = await startRecent();
    await recent.setSupport(true, binding.token, edits: true, revisions: true);
    const id = '123456789';
    final cloud = {
      'id': id,
      'alias': 'Current',
      'geodom_recent': jsonEncode({
        'timestamp': 300,
        'edited_fields': ['alias'],
        'edit_versions': {'alias': 100},
        'edit_versions_at': 100,
      }),
    };
    for (final time in [200, 400]) {
      binding.recentRows = jsonEncode([
        {...localRow(id, time, edits: {'alias': 200}), 'geodom_visited_at': '150'}
      ]);
      recent.schedule(force: true);
      await snapshot(tester, [cloud]);
      expect(binding.requestPaths.where((p) => p == '/api/recent/peer'), isEmpty);
      expect(recent.syncing.value, isFalse);
    }
    binding.recentRows = jsonEncode([
      {...localRow(id, 350), 'geodom_visited_at': '345'}
    ]);
    recent.schedule(force: true);
    await snapshot(tester, [cloud]);
    final visit = await acknowledge(tester);
    await snapshot(tester, [visit]);
    expect(binding.recentQueries.last['known'][id], 300);
    expect(binding.recentQueries.last['reviewed'][id], 200);
    expect(binding.recentQueries.last['unchanged'], {id: 400});
    expect(jsonDecode(visit['geodom_recent'])['base_revision'], 300);
  });

  testWidgets('clearing a password before first sync preserves the imported order',
      (tester) async {
    final recent = await startRecent();
    await recent.setSupport(true, binding.token, edits: true, revisions: true);
    const id = 'device-a';
    const queue = 'geodom-recent-sync-forgotten';
    binding.options[queue] = jsonEncode({id: 250});
    binding.recentRows = jsonEncode([
      {
        ...localRow(id, 250, hash: base64Encode(List.filled(32, 7))),
        'geodom_legacy_order': '120',
      }
    ]);
    recent.schedule(force: true);
    await snapshot(tester, []);
    final sent = await acknowledge(tester);
    expect(jsonDecode(sent['geodom_recent'])['visit'], {'at': 120, 'revision': 250});
    expect(sent.containsKey('hash'), isFalse);
    await snapshot(tester, [sent]);
    expect(binding.options[queue], '{}');
    expect(recent.syncing.value, isFalse);
  });

  testWidgets('legacy order only seeds a device without cloud history',
      (tester) async {
    final recent = await startRecent();
    await recent.setSupport(true, binding.token, edits: true, revisions: true);
    const id = 'device-a';
    binding.recentRows = jsonEncode([
      {...localRow(id, 250, edits: {'alias': 250}), 'geodom_legacy_order': '120'}
    ]);
    recent.schedule(force: true);
    await snapshot(tester, []);
    final first = await acknowledge(tester);
    expect(jsonDecode(first['geodom_recent'])['visit'], {'at': 120, 'revision': 250});
    expect(first.containsKey('geodom_legacy_order'), isFalse);
    await snapshot(tester, [first]);

    binding.recentRows = jsonEncode([
      {...localRow(id, 400, edits: {'alias': 400}), 'geodom_legacy_order': '350'}
    ]);
    recent.schedule(force: true);
    await snapshot(tester, [first]);
    final edit = await acknowledge(tester);
    expect(jsonDecode(edit['geodom_recent'])['visit'], {'at': 120, 'revision': 400});
    await snapshot(tester, [edit]);

    binding.recentRows = jsonEncode([
      {...localRow(id, 550, edits: {'alias': 550}), 'geodom_legacy_order': '500'}
    ]);
    recent.schedule(force: true);
    await snapshot(tester, [
      {'id': id, 'geodom_recent': jsonEncode({'timestamp': 450, 'removed': true})}
    ]);
    expect(recent.syncing.value, isFalse);
    expect(binding.requestPaths.where((p) => p == '/api/recent/peer'), hasLength(2));
  });

  testWidgets('an offline visit before a cloud rename updates only the order',
      (tester) async {
    final recent = await startRecent();
    await recent.setSupport(true, binding.token, edits: true, revisions: true);
    const id = 'device-a';
    binding.recentRows = jsonEncode([
      {...localRow(id, 250), 'geodom_visited_at': '220'}
    ]);
    final cloud = {
      'id': id,
      'alias': 'Current',
      'geodom_recent': jsonEncode({
        'timestamp': 300,
        'visit': {'at': 100, 'revision': 300},
      }),
    };
    recent.schedule(force: true);
    await snapshot(tester, [cloud]);
    final sent = await acknowledge(tester);
    expect({...sent, 'geodom_recent': jsonDecode(sent['geodom_recent'])}, {
      'id': id,
      'geodom_recent': {
        'timestamp': 301,
        'base_revision': 300,
        'visit': {'at': 220, 'revision': 301},
      },
    });
    final saved = {...cloud, ...sent};
    await snapshot(tester, [saved]);
    recent.schedule(force: true);
    await snapshot(tester, [saved]);
    expect(binding.requestPaths.where((p) => p == '/api/recent/peer'),
        hasLength(1));
    expect(recent.syncing.value, isFalse);
  });

  testWidgets('offline edits retain the cloud host and untouched fields',
      (tester) async {
    final recent = await startRecent();
    const id = '987654321';
    final cloud = {
      'id': id,
      'hostname': 'Current',
      'alias': 'Other',
      'platform': 'Windows',
      'geodom_recent': jsonEncode({'timestamp': 200, 'view_style': 'original'}),
    };
    for (final (edits, revisions, visit, field) in [
      (true, true, '100', 'alias'),
      (true, false, '200', 'view_style'),
      (false, true, null, 'alias'),
      (false, false, null, 'view_style'),
    ]) {
      await recent.setSupport(true, binding.token,
          edits: edits, revisions: revisions);
      binding.recentRows = jsonEncode([
        {
          ...localRow(id, 300, edits: {field: 290}),
          'hostname': 'Old',
          'username': 'Old user',
          if (visit != null) 'geodom_visited_at': visit,
        }
      ]);
      recent.schedule(force: true);
      await snapshot(tester, [cloud]);
      final sent = await acknowledge(tester);
      await snapshot(tester, [{...cloud, ...sent}]);
      expect({...sent, 'geodom_recent': jsonDecode(sent['geodom_recent'])}, {
        'id': id,
        if (field == 'alias') 'alias': '本机别名',
        'geodom_recent': {
          'timestamp': 300,
          if (field == 'view_style') 'view_style': 'adaptive',
          if (edits) 'edit_fields': [field],
          if (edits && revisions) 'base_revision': 200,
          if (edits && revisions) 'visit': {'at': 200, 'revision': 300},
          if (edits && revisions) 'edit_times': {field: 290},
        },
      });
    }
  });

  testWidgets('a newer passive visit preserves an older offline rename',
      (tester) async {
    final recent = await startRecent();
    await recent.setSupport(true, binding.token, edits: true, revisions: true);
    const id = '123456789';
    binding.recentRows = jsonEncode([
      localRow(id, 150, edits: {'alias': 148})
    ]);
    recent.schedule(force: true);
    await snapshot(tester, [localRow(id, 400)]);
    final sent = await acknowledge(tester);
    expect(sent['alias'], '本机别名');
    expect(jsonDecode(sent['geodom_recent']), {
      'timestamp': 401,
      'visit': {'at': 400, 'revision': 401},
      'base_revision': 400,
      'edit_fields': ['alias'],
      'edit_times': {'alias': 148},
    });
    final confirmed = {
      ...sent,
      'geodom_recent': jsonEncode({
        'timestamp': 401,
        'edited_fields': ['alias']
      }),
    };
    await snapshot(tester, [confirmed]);
    recent.schedule(force: true);
    await snapshot(tester, [confirmed]);
    expect(binding.recentQueries.last['reviewed'][id], 150);
    expect(recent.syncing.value, isFalse);
  });

  testWidgets(
      'explicit alias removal uses the edit capability only when advertised',
      (tester) async {
    final recent = await startRecent();
    const id = '987654321';
    for (final supported in [true, false]) {
      await recent.setSupport(true, binding.token, edits: supported);
      final row = localRow(id, 300, edits: {'alias': 260, 'force_relay': 270});
      row['alias'] = '';
      row['geodom_recent'] =
          jsonEncode({'timestamp': 300, 'force_relay': false});
      binding.recentRows = jsonEncode([row]);
      recent.schedule(force: true);
      await snapshot(tester, [localRow(id, 200)]);
      final sent = await acknowledge(tester);
      final profile = jsonDecode(sent['geodom_recent']);
      expect(sent['alias'], '');
      expect(profile['force_relay'], isFalse);
      expect(
          profile['edit_fields'], supported ? ['alias', 'force_relay'] : null);
      await snapshot(tester, [sent]);
      expect(recent.syncing.value, isFalse);
    }
    expect(binding.favoriteLoads, greaterThan(0));
    expect(binding.favoriteLoads, binding.recentLoads);
  });

  testWidgets('a pending forget and a rename commit together in either order',
      (tester) async {
    final recent = await startRecent();
    final saved = base64Encode(List.filled(32, 7));
    const id = '123456789';
    const forget = 'geodom-recent-sync-forgotten';
    for (final edits in [true, false]) {
      await recent.setSupport(true, binding.token, edits: edits);
      for (final aliasAt in [110, 190]) {
        binding.options[forget] = jsonEncode({id: 120});
        binding.recentRows = jsonEncode([
          localRow(id, aliasAt < 120 ? 120 : 200,
              hash: saved, edits: {'alias': aliasAt, 'view_style': aliasAt}),
        ]);
        recent.schedule(force: true);
        await snapshot(tester, [
          {
            ...localRow(id, 100, hash: saved),
            'alias': 'Old',
            'hostname': 'Remote'
          },
        ]);
        final update = await acknowledge(tester);
        expect(binding.recentQueries.last['urgent'][id], 0);
        expect(update['hash'], '');
        expect(update['alias'], '本机别名');
        expect(update.containsKey('hostname'), isFalse);
        final profile = jsonDecode(update['geodom_recent']);
        expect(profile['timestamp'], greaterThanOrEqualTo(200));
        expect(profile['view_style'], 'adaptive');
        expect(profile['edit_fields'], edits ? ['alias', 'view_style'] : null);
        await snapshot(tester, [update]);
        expect(binding.options[forget], '{}');
        expect(recent.syncing.value, isFalse);
      }
    }
  });

  testWidgets('only a later connection can revive a deleted device',
      (tester) async {
    final recent = await startRecent();
    const removed = '123456789';
    const active = '987654321';
    final cloud = [
      {
        'id': removed,
        'geodom_recent': jsonEncode({'timestamp': 50, 'removed': true})
      },
      localRow(active, 60),
    ];
    final renamed = localRow(removed, 70, edits: {'alias': 65});
    binding.recentRows = jsonEncode([renamed]);
    recent.schedule(force: true);
    await snapshot(tester, cloud);
    expect(binding.recentQueries.last['removed'], {removed: 50});
    expect(recent.syncing.value, isFalse);
    binding.recentRows = jsonEncode([
      {...renamed, 'geodom_visited_at': '62'}
    ]);
    recent.schedule(force: true);
    await snapshot(tester, cloud);
    final sent = await acknowledge(tester);
    expect(sent.containsKey('geodom_visited_at'), isFalse);
    expect(sent['id'], removed);
    await snapshot(tester, [sent, localRow(active, 60)]);
    expect(recent.syncing.value, isFalse);
  });

  testWidgets('clearing a credential cannot reuse a visit before deletion',
      (tester) async {
    final recent = await startRecent();
    await recent.setSupport(true, binding.token, edits: true, revisions: true);
    const id = 'device-a';
    binding.options['geodom-recent-sync-forgotten'] = jsonEncode({id: 350});
    binding.recentRows = jsonEncode([localRow(id, 350)]);
    recent.schedule(force: true);
    await snapshot(tester, [
      {
        'id': id,
        'hash': base64Encode(List.filled(32, 4)),
        'geodom_recent': jsonEncode({
          'timestamp': 300,
          'reset_at': 200,
          'visit': {'at': 100, 'revision': 300},
        }),
      },
    ]);
    final sent = await acknowledge(tester);
    final profile = jsonDecode(sent['geodom_recent']);
    final revision = profile['timestamp'];
    expect(revision, greaterThanOrEqualTo(350));
    expect({...sent, 'geodom_recent': profile}, {
      'id': id,
      'hash': '',
      'geodom_recent': {
        'timestamp': revision,
        'visit': {'at': 300, 'revision': revision},
        'edit_times': {'hash': 350},
        'base_revision': 300,
      },
    });
    await snapshot(tester, [sent]);
    expect(binding.options['geodom-recent-sync-forgotten'], '{}');
    expect(recent.syncing.value, isFalse);
  });

  testWidgets('a later credential change supersedes a queued forget',
      (tester) async {
    final recent = await startRecent();
    const id = '123456789';
    const queue = 'geodom-recent-sync-forgotten';
    for (final (edits, revisions) in [(false, false), (true, false), (true, true)]) {
      await recent.setSupport(true, binding.token,
          edits: edits, revisions: revisions);
      binding.options[queue] = jsonEncode({id: 120});
      binding.recentRows = jsonEncode([localRow(id, 120)]);
      recent.schedule(force: true);
      await snapshot(tester, [
        {
          'id': id,
          'hash': base64Encode(List.filled(32, 4)),
          'geodom_recent': jsonEncode({'timestamp': 300, 'hash_updated_at': 180}),
        }
      ]);
      expect(binding.requestPaths, isNot(contains('/api/recent/peer')));
      expect(binding.options[queue], '{}');
      expect(recent.syncing.value, isFalse);
    }
  });

  testWidgets('a visit after an offline delete replaces only pre-delete data',
      (tester) async {
    final recent = await startRecent();
    await recent.setSupport(true, binding.token, edits: true, revisions: true);
    const id = '123456789';
    const pending = 'geodom-recent-sync-removals';
    final old = base64Encode(List.filled(32, 1));
    final saved = base64Encode(List.filled(32, 2));
    for (final remember in [false, true]) {
      binding.options[pending] = jsonEncode({id: 200});
      binding.recentRows = jsonEncode([
        {
          ...localRow(id, 250, hash: remember ? saved : '', edits: {
            'alias': 225,
            'view_style': 150,
            if (remember) 'hash': 230,
          }),
          'geodom_visited_at': '240',
        }
      ]);
      recent.schedule(force: true);
      await snapshot(tester, [localRow(id, 100, hash: old)]);
      final update = await acknowledge(tester, status: 409);
      expect(update['hash'], remember ? saved : '');
      final profile = jsonDecode(update['geodom_recent']);
      expect(profile['removed_at'], 200);
      expect(profile['edit_times'], {'alias': 225, if (remember) 'hash': 230});
      expect(profile['edit_fields'], ['alias']);
      await snapshot(tester, [localRow(id, 101, hash: old)]);
      expect(jsonDecode(binding.options[pending]!), {id: 200});
      recent.schedule(force: true);
      await snapshot(tester, [localRow(id, 101, hash: old)]);
      final retry = await acknowledge(tester);
      expect(jsonDecode(retry['geodom_recent'])['base_revision'], 101);
      await snapshot(tester, [
        {
          ...retry,
          'geodom_recent': jsonEncode({'timestamp': 250, 'reset_at': 200}),
        }
      ]);
      expect(binding.options[pending], '{}');
    }
  });

  testWidgets('an offline delete never removes a device restored elsewhere',
      (tester) async {
    final recent = await startRecent();
    await recent.setSupport(true, binding.token, edits: true, revisions: true);
    const id = '123456789';
    const pending = 'geodom-recent-sync-removals';
    for (final reset in [200, 240]) {
      binding.options[pending] = jsonEncode({id: 200});
      // No visit on this client, even if a stale settings write touched the file.
      binding.recentRows = jsonEncode([
        if (reset > 200)
          {
            ...localRow(id, 320, edits: {'alias': 180}),
            'geodom_visited_at': '180',
          }
      ]);
      final restored = [
        {
          'id': id,
          'alias': 'Restored elsewhere',
          'geodom_recent': jsonEncode({'timestamp': 300, 'reset_at': reset}),
        }
      ];
      recent.schedule(force: true);
      await snapshot(tester, restored);
      expect(binding.requestPaths, isNot(contains('/api/recent/peer')));
      expect(binding.options[pending], '{}');
      final cache = jsonDecode(binding.options['geodom-recent-cache']!);
      expect(cache['peers'].single['alias'], 'Restored elsewhere');
      expect(recent.syncing.value, isFalse);
      // The local file can still have a newer mtime after queue confirmation.
      recent.schedule(force: true);
      await snapshot(tester, restored);
      expect(binding.requestPaths, isNot(contains('/api/recent/peer')));
      expect(recent.syncing.value, isFalse);
      if (reset > 200) {
        binding.options[pending] = jsonEncode({id: 210});
        recent.schedule(force: true);
        await snapshot(tester, restored);
        expect(binding.recentQueries.last['urgent'][id], 210);
        expect(binding.recentQueries.last['unchanged'], isNull);
        expect(binding.options[pending], '{}');
        binding.recentRows = jsonEncode([
          {...localRow(id, 350), 'geodom_visited_at': '340'}
        ]);
        recent.schedule(force: true);
        await snapshot(tester, restored);
        // Skip the stale file in subsequent native batches, but a newer
        // connection must still be eligible with the actual cloud base.
        expect(binding.recentQueries.last['known'][id], 300);
        expect(binding.recentQueries.last['unchanged'], {id: 320});
        final visit = await acknowledge(tester);
        expect(visit['platform'], 'Linux');
        expect(jsonDecode(visit['geodom_recent'])['base_revision'], 300);
        await snapshot(tester, [visit]);
        expect(recent.syncing.value, isFalse);
      }
    }
  });

  testWidgets('only a new rename can edit a restored device without a new visit',
      (tester) async {
    final recent = await startRecent();
    await recent.setSupport(true, binding.token, edits: true, revisions: true);
    const id = '123456789';
    binding.recentRows = jsonEncode([
      {
        ...localRow(id, 350, edits: {'alias': 340, 'view_style': 180}),
        'geodom_visited_at': '180',
      },
    ]);
    recent.schedule(force: true);
    await snapshot(tester, [
      {
        'id': id,
        'alias': 'Restored elsewhere',
        'geodom_recent': jsonEncode({'timestamp': 300, 'reset_at': 240}),
      }
    ]);
    final update = await acknowledge(tester);
    expect(update['alias'], '本机别名');
    expect(update.containsKey('platform'), isFalse);
    expect(update.containsKey('hash'), isFalse);
    expect(jsonDecode(update['geodom_recent']), {
      'timestamp': 350,
      'visit': {'at': 300, 'revision': 350},
      'base_revision': 300,
      'edit_fields': ['alias'],
      'edit_times': {'alias': 340},
    });
    await snapshot(tester, [
      {
        ...update,
        'geodom_recent': jsonEncode({'timestamp': 350, 'reset_at': 240}),
      }
    ]);
    expect(recent.syncing.value, isFalse);
  });

  testWidgets('a newer row alone cannot acknowledge a pending delete',
      (tester) async {
    final recent = await startRecent();
    await recent.setSupport(true, binding.token, edits: true, revisions: true);
    const id = '123456789';
    const pending = 'geodom-recent-sync-removals';
    binding.options[pending] = jsonEncode({id: 200});
    final newer = localRow(id, 300);
    final olderReset = {
      'id': id,
      'geodom_recent': jsonEncode({'timestamp': 310, 'reset_at': 199}),
    };
    recent.schedule(force: true);
    await snapshot(tester, [newer]);
    final first = jsonDecode((await acknowledge(tester))['geodom_recent']);
    expect(first['removed'], isTrue);
    expect(first['base_revision'], 300);
    await snapshot(tester, [olderReset]);
    expect(jsonDecode(binding.options[pending]!), {id: 200});

    recent.schedule(force: true);
    await snapshot(tester, [olderReset]);
    final retry = jsonDecode((await acknowledge(tester))['geodom_recent']);
    expect(retry['removed'], isTrue);
    expect(retry['base_revision'], 310);
    // The other client reconnects before we can read back the deletion.
    final deletedAt = retry['timestamp'] as int;
    await snapshot(tester, [
      {
        'id': id,
        'geodom_recent': jsonEncode({
          'timestamp': deletedAt + 1,
          'reset_at': deletedAt,
        }),
      }
    ]);
    expect(binding.options[pending], '{}');
    expect(recent.syncing.value, isFalse);
  });

  testWidgets('a stale settings write cannot cancel a pending removal',
      (tester) async {
    final recent = await startRecent();
    const id = '123456789';
    const pending = 'geodom-recent-sync-removals';
    binding.options[pending] = jsonEncode({id: 200});
    binding.recentRows = jsonEncode([
      {
        ...localRow(id, 240, edits: {'alias': 230}),
        'geodom_visited_at': '180'
      },
    ]);
    recent.schedule(force: true);
    await snapshot(tester, [localRow(id, 140)]);
    final removal = await acknowledge(tester);
    expect(jsonDecode(removal['geodom_recent'])['removed'], isTrue);
    await snapshot(tester, [removal]);
    expect(binding.options[pending], '{}');
    expect(recent.syncing.value, isFalse);
  });

  testWidgets(
      'one rejected row defers independently and a newer revision retries',
      (tester) async {
    final recent = await startRecent();
    final first = localRow('123456789', 5);
    final second = localRow('987654321', 4);
    binding.recentRows = jsonEncode([first, second]);
    recent.schedule(force: true);
    await snapshot(tester, []);
    expect((await acknowledge(tester, status: 400))['id'], first['id']);
    expect((await acknowledge(tester))['id'], second['id']);
    await snapshot(tester, [second]);
    expect(recent.syncing.value, isFalse);
    recent.schedule(force: true);
    await snapshot(tester, [second]);
    expect(
        binding.recentQueries.last['known'], {'123456789': 5, '987654321': 4});
    expect(recent.syncing.value, isFalse);
    final corrected = localRow('123456789', 6);
    binding.recentRows = jsonEncode([corrected]);
    recent.schedule(force: true);
    await snapshot(tester, [second]);
    expect((await acknowledge(tester))['id'], corrected['id']);
    await snapshot(tester, [corrected, second]);
    expect(recent.syncing.value, isFalse);
  });

  testWidgets('throttling still stops the batch and preserves pending actions',
      (tester) async {
    final recent = await startRecent();
    const pending = 'geodom-recent-sync-removals';
    final queued = {'123456789': 20, '987654321': 20};
    binding.options[pending] = jsonEncode(queued);
    final first = localRow('123456789', 5);
    final second = localRow('987654321', 4);
    recent.schedule(force: true);
    await snapshot(tester, [first, second]);
    await acknowledge(tester, status: 429);
    expect(binding.requestPaths, ['/api/recent/peers', '/api/recent/peer']);
    expect(jsonDecode(binding.options[pending]!), queued);
    expect(recent.syncing.value, isFalse);
    recent.schedule();
    await tester.pump();
    expect(binding.requests, hasLength(2));
  });

  testWidgets('single deletion rejection leaves only its own queued action',
      (tester) async {
    final recent = await startRecent();
    const pending = 'geodom-recent-sync-removals';
    binding.options[pending] = jsonEncode({'123456789': 20, '987654321': 20});
    final first = localRow('123456789', 5);
    final second = localRow('987654321', 4);
    recent.schedule(force: true);
    await snapshot(tester, [first, second]);
    expect((await acknowledge(tester, status: 422))['id'], first['id']);
    expect((await acknowledge(tester))['id'], second['id']);
    await snapshot(tester, [first]);
    expect(jsonDecode(binding.options[pending]!), {'123456789': 20});
    expect(recent.syncing.value, isFalse);
    final before = binding.requests.length;
    recent.schedule(force: true);
    await snapshot(tester, [first]);
    expect(binding.requests.length, before + 1);
    expect(recent.syncing.value, isFalse);
  });

  testWidgets(
      'a confirmed full batch advances immediately without a polling loop',
      (tester) async {
    final recent = await startRecent();
    final local =
        List.generate(33, (i) => localRow((123456789 + i).toString(), i + 1));
    binding.recentRows = jsonEncode(local);
    recent.schedule(force: true);
    await snapshot(tester, []);
    for (int i = 0; i < 32; i++) {
      final row = await acknowledge(tester);
      expect(row['id'], local[i]['id']);
    }
    final firstBatch = local.take(32).toList();
    await snapshot(tester, firstBatch);
    expect(recent.syncing.value, isTrue);
    await snapshot(tester, firstBatch);
    expect((await acknowledge(tester))['id'], local.last['id']);
    await snapshot(tester, local);
    expect(recent.syncing.value, isFalse);
    expect(binding.requestPaths.where((p) => p == '/api/recent/peer'),
        hasLength(33));
  });

  testWidgets('failed local device edits cannot issue remote changes',
      (tester) async {
    final recent = await startRecent();
    const ids = ['987654321'];
    const action = 'geodom-account-devices';
    expect(await recent.editFavorites(ids, add: true), isTrue);
    expect(await recent.editFavorites(ids, add: false), isTrue);
    binding.failNextCommonWrite = action;
    expect(await recent.editFavorites(ids, add: true), isFalse);
    binding.failNextCommonWrite = action;
    expect(await recent.forgetCredential(ids.single), isFalse);
    binding.failNextCommonWrite = action;
    expect(await recent.deleteDevices(ids), isFalse);
    expect(binding.deviceActions, ['favorite', 'unfavorite']);
    expect(binding.writes, [action, action, action]);
    expect(binding.requests, isEmpty);
  });

  testWidgets(
      'failed offline queue write is never reported as a completed delete',
      (tester) async {
    final recent = await startRecent();
    const pending = 'geodom-recent-sync-removals';
    binding.options[pending] = jsonEncode({'987654321': 80});
    binding.failNextCommonWrite = 'geodom-account-devices';
    expect(await recent.deleteDevices(['123456789']), isFalse);
    expect(jsonDecode(binding.options[pending]!), {'987654321': 80});
    expect(binding.requests, isEmpty);
  });

  testWidgets('a delayed device cache cannot replace a new account',
      (tester) async {
    binding.token = 'previous';
    binding.cachedGroup = Completer<String>();
    final load = gFFI.groupModel.loadCache();
    binding.token = 'next';
    binding.cachedGroup!.complete(jsonEncode({
      'access_token': 'previous',
      'users': [
        {'name': 'stale'}
      ]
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

  testWidgets(
      'a malformed provider response is visible without a password form',
      (tester) async {
    binding.hidePasswordLogin = 'Y';
    binding.authResult = jsonEncode({
      'state_msg': '',
      'failed_msg': '',
      'auth_body': {'type': 'access_token', 'access_token': ''},
    });
    await openLogin(tester);
    await tester.tap(find.text('Continue with Microsoft'));
    await tester.pump();
    await tester.pump(const Duration(seconds: 2));
    await tester.pump();
    expect(find.text('Invalid login response'), findsOneWidget);
    expect(find.byType(TextField), findsNothing);
    binding.authResult = '';
    await tester.tap(find.text('Continue with Microsoft'));
    await tester.pump();
    expect(find.text('Invalid login response'), findsNothing);
    gFFI.dialogManager.dismissAll();
    await tester.pumpAndSettle();
  });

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
