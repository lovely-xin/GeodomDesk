import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';

import '../common.dart';
import '../common/shared_state.dart';
import '../models/platform_model.dart';

/// Both pages share the mobile FFI. Dispatch the native close before any
/// platform await, and never close the reused session ID a second time.
Future<void> closeMobileRemote(String peer, UniqueKey wakeLock, int epoch) async {
  // A new page can already own the FFI. Release only this page's key.
  WakelockManager.disable(wakeLock);
  final ffi = gFFI;
  if (ffi.sessionEpoch != epoch) {
    if (ffi.id != peer) removeSharedStates(peer);
    return;
  }
  unawaited(bind.sessionClose(sessionId: ffi.sessionId));
  ffi.dialogManager.hideMobileActionsOverlay(store: false);
  ffi.inputModel.listenToMouse(false);
  ffi.imageModel.disposeImage();
  ffi.cursorModel.disposeImages();
  ffi.chatModel.onVoiceCallClosed("End connection");
  final closing = ffi.close(closeSession: false);
  // A delayed platform reply must not block session cleanup or system bars.
  unawaited(_restoreKeyboard());
  await closing;
  if (ffi.sessionEpoch != epoch) {
    if (ffi.id != peer) removeSharedStates(peer);
    return;
  }
  removeSharedStates(peer);
  ffi.dialogManager.dismissAll();
  await SystemChrome.setEnabledSystemUIMode(SystemUiMode.manual,
      overlays: SystemUiOverlay.values);
}

Future<void> _restoreKeyboard() async {
  try {
    await gFFI.invokeMethod("enable_soft_keyboard", true);
  } on PlatformException catch (error) {
    debugPrint('Cannot restore keyboard: ${error.code}');
  }
}
