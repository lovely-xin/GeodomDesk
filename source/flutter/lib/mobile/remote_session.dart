import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../common.dart';
import '../common/shared_state.dart';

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
  ffi.dialogManager.hideMobileActionsOverlay(store: false);
  ffi.inputModel.listenToMouse(false);
  ffi.imageModel.disposeImage();
  ffi.cursorModel.disposeImages();
  ffi.chatModel.onVoiceCallClosed("End connection");
  final closing = ffi.close();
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

/// Keep disconnect and collapse reachable at either end, even when large
/// controls or a display cutout leave too little space for the middle row.
class MobileSessionBar extends StatelessWidget {
  const MobileSessionBar({
    super.key,
    required this.onDisconnect,
    required this.actions,
    required this.collapse,
  });

  final VoidCallback onDisconnect;
  final List<Widget> actions;
  final Widget collapse;

  @override
  Widget build(BuildContext context) {
    return BottomAppBar(
      elevation: 10,
      color: MyTheme.accent,
      padding: EdgeInsets.zero,
      child: Row(children: [
        IconButton(
          color: Colors.white,
          tooltip: translate('Disconnect'),
          icon: const Icon(Icons.clear),
          onPressed: onDisconnect,
        ),
        Expanded(
          child: SingleChildScrollView(
            scrollDirection: Axis.horizontal,
            child: Row(children: actions),
          ),
        ),
        collapse,
      ]),
    );
  }
}
