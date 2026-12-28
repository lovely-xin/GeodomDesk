import 'dart:async';
import 'dart:convert';

import 'package:dash_chat_2/dash_chat_2.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/common.dart'
    show OverlayDialogManager, SessionID, globalKey, isMobile, msgBox;
import 'package:flutter_hbb/common/widgets/keyboard_shortcuts/shortcut_constants.dart';
import 'package:flutter_hbb/common/widgets/toolbar.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/chat_model.dart';
import 'package:flutter_hbb/models/input_model.dart';
import 'package:flutter_hbb/models/local_flutter_shortcuts.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/models/shortcut_model.dart';
import 'package:uuid/uuid.dart';

class _ChatBinding extends Fake implements RustdeskImpl {
  final sent = <(SessionID, String)>[];
  final cmSent = <(int, String)>[];

  @override
  String translate(
          {required String name, required String locale, dynamic hint}) =>
      name;

  @override
  Future<void> sessionSendChat(
      {required SessionID sessionId,
      required String text,
      dynamic hint}) async {
    sent.add((sessionId, text));
  }

  @override
  Future<void> cmSendChat(
      {required int connId, required String msg, dynamic hint}) async {
    cmSent.add((connId, msg));
  }
}

class _ToolbarBinding extends _ChatBinding {
  String option = '';
  int voiceCallRequests = 0;
  final password = Completer<String?>();
  final disconnect = Completer<void>();
  final inputs = <String>[];

  @override
  Future<String?> sessionGetOption(
          {required SessionID sessionId, required String arg, dynamic hint}) =>
      arg == 'os-password' ? password.future : Future.value('');

  @override
  Future<void> sessionInputOsPassword(
      {required SessionID sessionId,
      required String value,
      dynamic hint}) async {
    inputs.add('password');
  }

  @override
  Future<void> sessionInputString(
      {required SessionID sessionId,
      required String value,
      dynamic hint}) async {
    inputs.add('clipboard');
  }

  @override
  Future<void> sessionPeerOption(
      {required SessionID sessionId,
      required String name,
      required String value,
      dynamic hint}) async {
    inputs.add(name);
  }

  @override
  void sessionEnqueueMouse(
      {required SessionID sessionId, required String msg, dynamic hint}) {}

  @override
  Future<void> sessionSetCommon(
          {required SessionID sessionId,
          required String key,
          required String value,
          dynamic hint}) =>
      disconnect.future;

  @override
  String mainGetPeerOptionSync(
          {required String id, required String key, dynamic hint}) =>
      '';

  @override
  Future<void> sessionRequestVoiceCall(
      {required SessionID sessionId, dynamic hint}) async {
    voiceCallRequests++;
  }

  @override
  String mainGetBuildinOption({required String key, dynamic hint}) =>
      key == option ? 'Y' : '';
  @override
  bool isDisableAccount({dynamic hint}) => false;
  @override
  int versionToNumber({required String v, dynamic hint}) => 1;
  @override
  int peerGetSessionsCount(
          {required String id, required int connType, dynamic hint}) =>
      1;
  @override
  String? sessionGetCommonSync(
          {required SessionID sessionId,
          required String key,
          required String param,
          dynamic hint}) =>
      key == 'is_screenshot_supported' ? 'true' : null;
}

class _Chat extends ChatModel {
  _Chat(FFI session) : super(WeakReference(session));

  final opened = <MessageKey>[];

  @override
  void toggleChatOverlay(
      {Offset? chatInitPos, bool requestSoftKeyboard = true}) {
    opened.add(currentKey);
  }
}

class _LegacyBinding extends _ChatBinding {
  @override
  String mainGetBuildinOption({required String key, dynamic hint}) => '';

  final keys = <(String, bool, bool)>[];

  @override
  bool sessionGetToggleOptionSync(
          {required SessionID sessionId, required String arg, dynamic hint}) =>
      false;

  @override
  String mainGetInputSource({dynamic hint}) => 'Input source 2';
  @override
  bool mainCurrentIsWayland({dynamic hint}) => false;
  @override
  String mainGetLocalOption({required String key, dynamic hint}) =>
      '{"enabled":true,"bindings":[{"action":"toggle_mute",'
      '"key":"s","mods":["alt"]}]}';

  @override
  Future<void> sessionInputKey(
      {required SessionID sessionId,
      required String name,
      required bool down,
      required bool press,
      required bool alt,
      required bool ctrl,
      required bool shift,
      required bool command,
      dynamic hint}) async {
    expect([press, ctrl, shift, command], [false, false, false, false]);
    keys.add((name, down, alt));
  }

  @override
  void sessionEnqueueMouse(
      {required SessionID sessionId, required String msg, dynamic hint}) {
    expect(jsonDecode(msg)['relative_mouse_mode'], '0');
  }
}

Future<void> _rawKey(InputModel input,
    {required int scan,
    required int key,
    bool down = true,
    bool alt = true}) async {
  final data = RawKeyEventDataLinux(
      keyHelper: GtkKeyHelper(),
      scanCode: scan,
      keyCode: key,
      unicodeScalarValues: key < 256 ? key : 0,
      modifiers: alt ? GtkKeyHelper.modifierMod1 : 0,
      isDown: down);
  final event = down ? RawKeyDownEvent(data: data) : RawKeyUpEvent(data: data);
  RawKeyboard.instance.handleRawKeyEvent(event);
  input.handleRawKeyEvent(event);
}

class _Session extends Fake implements FFI {
  @override
  int sessionEpoch = 1;
  @override
  late final dialogManager = OverlayDialogManager(this);
  @override
  late final inputModel = InputModel(WeakReference<FFI>(this));
  @override
  bool closed = false;
  @override
  final String id = 'test-peer';
  @override
  final SessionID sessionId = const Uuid().v4obj();
  @override
  late final FfiModel ffiModel = FfiModel(WeakReference(this));
  @override
  late final _Chat chatModel = _Chat(this);
  @override
  late final ElevationModel elevationModel = ElevationModel(WeakReference(this));
  @override
  late ShortcutModel shortcutModel;
  @override
  ConnType connType = ConnType.defaultConn;
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  late _Session session;
  late ShortcutModel model;

  setUp(() {
    session = _Session();
    model = ShortcutModel(WeakReference(session));
    session.shortcutModel = model;
  });

  tearDown(() => model.clear());

  testWidgets('deferred input belongs to the originating connection attempt',
      (tester) async {
    final binding = _ToolbarBinding();
    platformFFI.setBindingForTesting(binding);
    final clipboard = Completer<Object?>();
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform,
        (call) async =>
            call.method == 'Clipboard.getData' ? await clipboard.future : null);
    await tester.pumpWidget(const SizedBox());
    final context = tester.element(find.byType(SizedBox));
    void send() {
      final entries = toolbarControls(context, session.id, session);
      entries.singleWhere((e) => e.trailingIcon != null).onPressed!();
      entries
          .singleWhere(
              (e) => e.actionId == kShortcutActionSendClipboardKeystrokes)
          .onPressed!();
    }

    send();
    session.sessionEpoch++; // Reopening the same peer reuses the native ID.
    binding.password.complete('fixture');
    await tester.pump();
    expect(binding.inputs, isEmpty);
    send();
    await tester.pump();
    expect(binding.inputs, ['password']);
    // Invalidate the attempt without changing the ID or page epoch.
    session.ffiModel.clear();
    clipboard.complete({'text': 'fixture'});
    await tester.pump();
    expect(binding.inputs, ['password']);
    send();
    await tester.pump();
    expect(binding.inputs, ['password', 'password', 'clipboard']);
  });

  testWidgets('an old password prompt cannot save or type on a reopened peer',
      (tester) async {
    final binding = _ToolbarBinding()..password.complete('');
    platformFFI.setBindingForTesting(binding);
    await tester.pumpWidget(
        MaterialApp(navigatorKey: globalKey, home: const Scaffold()));
    Future<void> submit({required bool replaced}) async {
      toolbarControls(globalKey.currentContext!, session.id, session)
          .singleWhere((e) => e.trailingIcon != null)
          .onPressed!();
      await tester.pumpAndSettle();
      await tester.enterText(find.byType(TextField), 'fixture');
      if (replaced) session.sessionEpoch++;
      await tester.tap(find.text('OK'));
      await tester.pumpAndSettle();
      expect(session.dialogManager.hasAny, isFalse);
    }

    await submit(replaced: true);
    expect(binding.inputs, isEmpty);
    await submit(replaced: false);
    expect(binding.inputs, ['os-password', 'auto-login', 'password']);
  });

  testWidgets('a mobile Wayland confirmation expires on page replacement',
      (tester) async {
    final binding = _ToolbarBinding();
    platformFFI.setBindingForTesting(binding);
    final previous = isMobile;
    isMobile = true;
    final first = waylandKeyboardConnectionId(session);
    addTearDown(() {
      clearWaylandKeyboardPromptSuppressedForConnection(first);
      isMobile = previous;
      session.dialogManager.dismissAll();
      session.closed = true;
      session.inputModel.disposeRelativeMouseMode();
    });
    session.ffiModel.pi
      ..platform = kPeerPlatformLinux
      ..platformAdditions[kPlatformAdditionsIsWayland] = true;
    final pending = Completer<void>();
    tester.binding.defaultBinaryMessenger
        .setMockMethodCallHandler(SystemChannels.platform, (call) async {
      if (call.method == 'Clipboard.getData') {
        if (session.sessionEpoch > 1) await pending.future;
        return {'text': 'fixture'};
      }
      if (call.method == 'Clipboard.hasStrings') return {'value': true};
      return null;
    });
    await tester.pumpWidget(
        MaterialApp(navigatorKey: globalKey, home: const Scaffold()));
    void send() {
      toolbarControls(globalKey.currentContext!, session.id, session)
          .singleWhere(
              (e) => e.actionId == kShortcutActionSendClipboardKeystrokes)
          .onPressed!();
    }

    send();
    await tester.pump();
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    send();
    await tester.pump();
    expect(binding.inputs, ['clipboard', 'clipboard']);
    session.sessionEpoch++;
    send();
    await tester.pump();
    expect(find.text('OK'), findsOneWidget);
    expect(session.inputModel.keyboardInputAllowed, isFalse);
    await tester.tap(find.text('OK'));
    await tester.pump();
    session.sessionEpoch++;
    pending.complete();
    await tester.pumpAndSettle();
    expect(session.inputModel.keyboardInputAllowed, isFalse);
    expect(session.dialogManager.hasAny, isFalse);
    expect(binding.inputs, hasLength(2));
  });

  testWidgets('late disconnect cannot dismiss a replacement connection prompt',
      (tester) async {
    final binding = _ToolbarBinding();
    platformFFI.setBindingForTesting(binding);
    await tester.pumpWidget(
        MaterialApp(navigatorKey: globalKey, home: const Scaffold()));
    final dialogs = session.dialogManager;
    var closed = false;
    msgBox(session.sessionId, 'insecure-connection', 'Warning', 'Confirm', '',
        dialogs, onCloseSession: () => closed = true);
    await tester.pump();
    await tester.tap(find.text('Disconnect'));
    dialogs.dismissAll();
    session.ffiModel.clear();
    final next = dialogs.showLoading('Connecting...');
    binding.disconnect.complete();
    await tester.pump();
    expect(closed, isFalse);
    expect(dialogs.existing(next), isTrue);
    dialogs.dismissAll();
    await tester.pumpAndSettle();
  });

  for (final peer in [
    kPeerPlatformWindows,
    kPeerPlatformLinux,
    kPeerPlatformMacOS
  ]) {
    for (final alt in [(64, 0xffe9, 'VK_MENU'), (108, 0xffea, 'RAlt')]) {
      test('Legacy $peer ${alt.$3} shortcut releases modifiers before dispatch',
          () async {
        final binding = _LegacyBinding();
        platformFFI.setBindingForTesting(binding);
        session.ffiModel.pi.platform = peer;
        final input = InputModel(WeakReference(session))
          ..keyboardMode = kKeyLegacyMode;
        addTearDown(() {
          session.closed = true;
          input.resetModifiers();
          input.disposeRelativeMouseMode();
          RawKeyboard.instance.clearKeysPressed();
          LocalFlutterShortcutDispatcher.resetFiredKeys();
          session.ffiModel.dispose();
        });
        final firedAt = <int>[];
        model.register(
            kShortcutActionToggleMute, () => firedAt.add(binding.keys.length));
        await _rawKey(input, scan: alt.$1, key: alt.$2);
        await _rawKey(input, scan: 39, key: 0x73);
        await pumpEventQueue();

        expect(binding.keys, [
          (alt.$3, true, true),
          if (peer == kPeerPlatformWindows) ('VK_CONTROL', true, true),
          // GTK reports Alt without a side on the letter event.
          ('VK_MENU', false, false),
          ('RAlt', false, false),
          if (peer == kPeerPlatformWindows) ('VK_CONTROL', false, false),
        ]);
        expect(firedAt, [binding.keys.length]);
        await _rawKey(input, scan: 39, key: 0x73, down: false);
        await _rawKey(input, scan: 38, key: 0x61);
        expect(binding.keys.last, ('VK_A', true, true));
        await _rawKey(input, scan: 38, key: 0x61, down: false);
        await _rawKey(input,
            scan: alt.$1, key: alt.$2, down: false, alt: false);
        await _rawKey(input, scan: 38, key: 0x61, alt: false);
        expect(binding.keys.last, ('VK_A', true, false));
        await _rawKey(input, scan: 38, key: 0x61, down: false, alt: false);
        expect(binding.keys.where((key) => key.$1 == 'VK_S'), isEmpty);
      });
    }
  }

  for (final (option, label) in [
    (kOptionHideToolbarOsPassword, 'OS Password'),
    (kOptionHideToolbarSendClipboardKeystrokes, 'Send clipboard keystrokes'),
    (kOptionHideToolbarViewCamera, 'View camera'),
    (kOptionHideToolbarTerminal, 'Terminal (beta)'),
    (kOptionHideToolbarTcpTunneling, 'TCP tunneling'),
    (kOptionHideViewCameraMenu, 'View camera'),
    (kOptionHideTerminalMenu, 'Terminal (beta)'),
    (kOptionHideTcpTunnelingMenu, 'TCP tunneling'),
  ]) {
    testWidgets('$option hides $label', (tester) async {
      final binding = _ToolbarBinding();
      platformFFI.setBindingForTesting(binding);
      Future<void> showControls() => tester.pumpWidget(MaterialApp(
            home: Builder(builder: (context) {
              return Column(children: [
                for (final item in toolbarControls(context, session.id, session))
                  item.getChild(),
              ]);
            }),
          ));

      await showControls();
      expect(find.text(label), findsOneWidget);
      binding.option = option;
      await showControls();
      expect(find.text(label), findsNothing);
      expect(find.text('Transfer file'), findsOneWidget);
    });
  }

  for (final (option, action) in [
    (kOptionHideToolbarSwitchSides, kShortcutActionSwitchSides),
    (kOptionHideToolbarScreenshot, kShortcutActionScreenshot),
  ]) {
    testWidgets('hiding $action removes its menu entry', (tester) async {
      final binding = _ToolbarBinding();
      platformFFI.setBindingForTesting(binding);
      await tester.pumpWidget(const SizedBox());
      final context = tester.element(find.byType(SizedBox));
      bool hasEntry() => toolbarControls(context, session.id, session)
          .any((item) => item.actionId == action);

      expect(hasEntry(), isTrue);
      binding.option = option;
      expect(hasEntry(), isFalse);
      if (action == kShortcutActionScreenshot) {
        session.connType = ConnType.viewCamera;
        expect(hasEntry(), isFalse);
        binding.option = '';
        expect(hasEntry(), isTrue);
      }
    });
  }

  for (final (option, action) in [
    (kOptionHideToolbarDisplaySettings, kShortcutActionToggleMute),
    (kOptionHideToolbarKeyboardSettings, kShortcutActionKeyboardModeMap),
  ]) {
    test('$option blocks $action but allows text chat',
        () async {
      final binding = _ToolbarBinding();
      platformFFI.setBindingForTesting(binding);
      final calls = <String>[];
      model.register(action, () => calls.add(action));
      model.register(kShortcutActionToggleChat, () => calls.add('chat'));
      model.onTriggered(action);
      await pumpEventQueue();
      binding.option = option;
      model.onTriggered(action);
      model.onTriggered(kShortcutActionToggleChat);
      await pumpEventQueue();
      expect(calls, [action, 'chat']);
    });
  }

  test('the voice call shortcut respects the toolbar option', () async {
    final binding = _ToolbarBinding();
    platformFFI.setBindingForTesting(binding);
    registerSessionShortcutActions(session);
    model.onTriggered(kShortcutActionToggleVoiceCall);
    await pumpEventQueue();
    expect(binding.voiceCallRequests, 1);
    binding.option = kOptionHideToolbarVoiceCall;
    model.onTriggered(kShortcutActionToggleVoiceCall);
    await pumpEventQueue();
    expect(binding.voiceCallRequests, 1);
  });

  test('fresh Chat shortcut sends through its outgoing session', () async {
    final binding = _ChatBinding();
    platformFFI.setBindingForTesting(binding);
    final chat = session.chatModel;
    addTearDown(() {
      chat.dispose();
      session.ffiModel.dispose();
    });
    expect(chat.currentKey.isOut, isFalse);
    expect(chat.messages, isEmpty);
    registerSessionShortcutActions(session);

    model.onTriggered(kShortcutActionToggleChat);
    await pumpEventQueue();
    chat.send(ChatMessage(
        text: 'first message', user: chat.me, createdAt: DateTime.now()));
    await pumpEventQueue();

    expect(binding.sent, [(session.sessionId, 'first message')]);
    expect(binding.cmSent, isEmpty);
    expect(chat.opened, [MessageKey(session.id, ChatModel.clientModeID)]);
    expect(
        chat.messages.keys, [MessageKey(session.id, ChatModel.clientModeID)]);

    chat.textController.text = 'unfinished';
    chat.resetClientMode(session.id);
    expect(chat.textController.text, 'unfinished');
    expect(chat.messages, hasLength(1));
    chat.resetClientMode('another-device');
    expect(chat.currentKey.isOut, isFalse);
    expect(chat.textController.text, isEmpty);
    expect(chat.messages, isEmpty);
  });

  test('a removed menu action cannot run its cached callback', () async {
    var calls = 0;
    model.register('mute', () => calls++);
    model.registerRefresher(['mute'], () => model.unregister('mute'));

    model.onTriggered('mute');
    await pumpEventQueue();

    expect(calls, 0);
  });

  test('an action becomes available without reopening its menu', () async {
    var calls = 0;
    model.registerRefresher(['screenshot'], () {
      model.register('screenshot', () => calls++);
    });

    model.onTriggered('screenshot');
    await pumpEventQueue();

    expect(calls, 1);
  });

  test('refresh finishes before invoking the current callback', () async {
    final ready = Completer<void>();
    final calls = <String>[];
    model.register('cursor', () => calls.add('stale'));
    model.registerRefresher(['cursor'], () async {
      await ready.future;
      model.register('cursor', () => calls.add('current'));
    });

    model.onTriggered('cursor');
    expect(calls, isEmpty);
    ready.complete();
    await pumpEventQueue();

    expect(calls, ['current']);
  });

  test('closing during a refresh prevents late registration and dispatch',
      () async {
    final ready = Completer<void>();
    var calls = 0;
    model.registerRefresher(['mute'], () async {
      await ready.future;
      model.register('mute', () => calls++);
    });

    model.onTriggered('mute');
    session.closed = true;
    model.clear();
    ready.complete();
    await pumpEventQueue();
    model.onTriggered('mute');
    await pumpEventQueue();

    expect(calls, 0);
  });
}
