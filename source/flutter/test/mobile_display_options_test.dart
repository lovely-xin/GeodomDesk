import 'dart:async';

import 'package:flutter/widgets.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/common/shared_state.dart';
import 'package:flutter_hbb/mobile/pages/remote_page.dart' as remote;
import 'package:flutter_hbb/mobile/pages/view_camera_page.dart' as camera;
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_test/flutter_test.dart';

import 'fixtures/client_binding.dart';

class _OptionsBinding extends ClientBinding {
  Completer<String?>? viewStyle;
  Completer<String?>? quality;

  @override
  Future<String?> sessionGetViewStyle(
      {required SessionID sessionId, dynamic hint}) {
    viewStyle = Completer<String?>();
    return viewStyle!.future;
  }

  @override
  Future<String?> sessionGetImageQuality(
      {required SessionID sessionId, dynamic hint}) {
    quality = Completer<String?>();
    return quality!.future;
  }
}

void main() {
  final binding = _OptionsBinding();
  setUpAll(() async {
    isTest = true;
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
  });

  for (final page in [
    ('remote', remote.showOptions),
    ('camera', camera.showOptions)
  ]) {
    testWidgets('${page.$1} display settings expire on reconnect',
        (tester) async {
      const peer = 'mobile-peer';
      final previous = gFFI.id;
      gFFI.id = peer;
      PrivacyModeState.init(peer);
      addTearDown(() {
        PrivacyModeState.delete(peer);
        gFFI.id = previous;
      });
      binding.viewStyle = null;
      binding.quality = null;
      await tester.pumpWidget(const SizedBox());
      final context = tester.element(find.byType(SizedBox));
      page.$2(context, peer, gFFI.dialogManager);
      expect(binding.viewStyle, isNotNull);

      // The page, shared FFI, and peer are unchanged while the attempt resets.
      gFFI.ffiModel.clear();
      binding.viewStyle!.complete('original');
      await tester.pump();
      expect(binding.quality, isNull);
      expect(gFFI.dialogManager.hasAny, isFalse);
    });
  }
}
