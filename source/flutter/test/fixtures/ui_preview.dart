import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

import 'client_binding.dart';

// Only branch validation renders these synthetic fixtures. No user session,
// network connection, screenshots of the host or access to local credentials.
final _enabled = Platform.environment['GEODOM_UI_PREVIEW'] == '1';
final _boundary = GlobalKey();

Future<void> preparePreviews(WidgetTester tester, ClientBinding binding) async {
  if (!_enabled) return;
  await tester.runAsync(() async {
    final translations = await File('../src/lang/cn.rs').readAsString();
    for (final pair
        in RegExp(r'^\s*\("([^"]+)", "([^"]+)"\),\s*$', multiLine: true)
            .allMatches(translations)) {
      binding.labels[pair[1]!] = pair[2]!;
    }
    final cjk = ByteData.sublistView(
        await File('/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc')
            .readAsBytes());
    final latin = ByteData.sublistView(
        await File('/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf')
            .readAsBytes());
    for (final name in ['Roboto', 'WorkSans', 'Preview']) {
      await (FontLoader(name)
            ..addFont(Future.value(latin))
            ..addFont(Future.value(cjk)))
          .load();
    }
    for (final font in {
      'MaterialIcons': 'fonts/MaterialIcons-Regular.otf',
      'Tabbar': 'assets/tabbar.ttf',
      'PeerSearchbar': 'assets/peer_searchbar.ttf',
      'AddressBook': 'assets/address_book.ttf',
      'DeviceGroup': 'assets/device_group.ttf',
      'More': 'assets/more.ttf',
    }.entries) {
      await (FontLoader(font.key)..addFont(rootBundle.load(font.value))).load();
    }
  });
}

Future<void> renderFixture(
    WidgetTester tester, Widget child, Size size, ThemeData theme,
    {double scale = 1}) async {
  await tester.binding.setSurfaceSize(size);
  await tester.pumpWidget(RepaintBoundary(
    key: _boundary,
    child: MaterialApp(
      debugShowCheckedModeBanner: false,
      themeAnimationDuration: Duration.zero,
      theme: _enabled
          ? theme.copyWith(
              textTheme: theme.textTheme.apply(fontFamily: 'Preview'),
              primaryTextTheme:
                  theme.primaryTextTheme.apply(fontFamily: 'Preview'),
            )
          : theme,
      builder: (context, child) => MediaQuery(
        data: MediaQuery.of(context)
            .copyWith(textScaler: TextScaler.linear(scale)),
        child: child!,
      ),
      home: Scaffold(body: child),
    ),
  ));
  await tester.pump();
}

Future<void> captureFixture(WidgetTester tester, String name) async {
  expect(tester.takeException(), isNull, reason: name);
  if (!_enabled) return;
  await tester.pump(const Duration(milliseconds: 300));
  final boundary =
      tester.renderObject<RenderRepaintBoundary>(find.byKey(_boundary));
  await tester.runAsync(() async {
    final image = await boundary.toImage(pixelRatio: 1.5);
    try {
      final bytes = await image.toByteData(format: ui.ImageByteFormat.png);
      final file = File('build/ui-previews/$name.png');
      await file.parent.create(recursive: true);
      await file.writeAsBytes(bytes!.buffer.asUint8List());
    } finally {
      image.dispose();
    }
  });
}
