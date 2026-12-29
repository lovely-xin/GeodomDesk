import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/common/widgets/toolbar.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/mobile/widgets/custom_scale_widget.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_test/flutter_test.dart';

import 'fixtures/client_binding.dart';

class _Binding extends ClientBinding {
  String percent = '95';
  final writes = <String>[];
  int refreshes = 0;
  Completer<void>? firstWrite;
  Completer<void>? selectStyle;
  Completer<String?>? firstStyleRead;
  int recentChoices = 0;

  @override
  Future<String?> sessionGetFlutterOption(
      {required SessionID sessionId, required String k, dynamic hint}) async {
    return k == kCustomScalePercentKey ? percent : null;
  }

  @override
  Future<void> sessionSetFlutterOption({
    required SessionID sessionId,
    required String k,
    required String v,
    dynamic hint,
  }) async {
    if (k == 'geodom-recent-edit-view_style') recentChoices++;
    if (k != kCustomScalePercentKey) return;
    writes.add(v);
    if (writes.length == 1) await firstWrite?.future;
    percent = v;
  }

  @override
  Future<String?> sessionGetViewStyle(
      {required SessionID sessionId, dynamic hint}) async {
    refreshes++;
    if (refreshes == 1 && firstStyleRead != null) {
      return firstStyleRead!.future;
    }
    return null;
  }

  @override
  Future<void> sessionSetViewStyle(
      {required SessionID sessionId, required String value, dynamic hint}) async {
    await selectStyle?.future;
  }
}

void main() {
  final binding = _Binding();
  setUpAll(() async {
    isTest = true;
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
  });

  Future<void> open(WidgetTester tester) async {
    await tester.pumpWidget(MaterialApp(
      home: Scaffold(body: MobileCustomScaleControls(ffi: gFFI)),
    ));
    await tester.pump();
  }

  setUp(() {
    binding.percent = '95';
    binding.writes.clear();
    binding.firstWrite = null;
    binding.refreshes = 0;
    binding.selectStyle = null;
    binding.firstStyleRead = null;
    binding.recentChoices = 0;
  });

  testWidgets('a single step survives immediate menu dismissal', (tester) async {
    await open(tester);
    await tester.tap(find.byIcon(Icons.remove));
    await tester.pumpWidget(const SizedBox.shrink());
    await tester.pump();
    expect(binding.writes, ['94']);
    expect(binding.refreshes, 1);
    await open(tester);
    expect(tester.widget<Slider>(find.byType(Slider)).label, '94%');
  });

  testWidgets('drag release saves once, including a return to 100 percent',
      (tester) async {
    await open(tester);
    final slider = tester.widget<Slider>(find.byType(Slider));
    slider.onChanged!(0);
    slider.onChanged!(kScaleCustomPivotPos);
    expect(binding.writes, isEmpty);
    slider.onChangeEnd!(kScaleCustomPivotPos);
    await tester.pump();
    expect(binding.writes, ['100']);
    await tester.pump(kDebounceCustomScaleDuration);
    expect(binding.writes, ['100']);
  });

  testWidgets('a slow save cannot overwrite a newer step after reopening',
      (tester) async {
    await open(tester);
    binding.firstWrite = Completer<void>();
    await tester.tap(find.byIcon(Icons.remove));
    await tester.pump();
    await tester.tap(find.byIcon(Icons.remove));
    await tester.pumpWidget(const SizedBox.shrink());
    expect(binding.writes, ['94']);
    await open(tester);
    binding.firstWrite!.complete();
    await tester.pump();
    await tester.pump();
    expect(binding.writes, ['94', '93']);
    expect(binding.refreshes, 1);
    expect(tester.widget<Slider>(find.byType(Slider)).label, '93%');
  });

  testWidgets('a drag interrupted by menu dismissal commits its last position',
      (tester) async {
    await open(tester);
    tester.widget<Slider>(find.byType(Slider)).onChanged!(0);
    await tester.pumpWidget(const SizedBox.shrink());
    await tester.pump();
    expect(binding.writes, ['5']);
  });

  testWidgets('the menu reveals custom controls after the native choice completes',
      (tester) async {
    await tester.pumpWidget(const SizedBox());
    final context = tester.element(find.byType(SizedBox));
    binding.selectStyle = Completer<void>();
    var shown = 0;
    addTearDown(() => gFFI.shortcutModel.clear());
    final styles = await toolbarViewStyle(context, gFFI.id, gFFI,
        onCustomSelected: () => shown++);
    final custom = styles.firstWhere((e) => e.value == kRemoteViewStyleCustom);
    custom.onChanged!(custom.value);
    expect(shown, 0);
    binding.selectStyle!.complete();
    await tester.pump();
    expect(shown, 1);
  });

  testWidgets('a late style read cannot reapply zoom after another choice',
      (tester) async {
    await open(tester);
    binding.firstStyleRead = Completer<String?>();
    await tester.tap(find.byIcon(Icons.remove));
    await tester.pump();
    expect(binding.refreshes, 1);
    await gFFI.canvasModel.updateViewStyle(userInitiated: true);
    binding.firstStyleRead!.complete(kRemoteViewStyleCustom);
    await tester.pump();
    expect(binding.refreshes, 2);
    expect(binding.recentChoices, 0);
  });

  testWidgets('changing display mode keeps the last percentage without a repaint',
      (tester) async {
    await open(tester);
    binding.firstWrite = Completer<void>();
    await tester.tap(find.byIcon(Icons.remove));
    await tester.pump();
    await tester.tap(find.byIcon(Icons.remove));
    await tester.pump();
    expect(binding.writes, ['94']);
    await gFFI.canvasModel.updateViewStyle(userInitiated: true);
    binding.firstWrite!.complete();
    await tester.pump();
    expect(binding.writes, ['94', '93']);
    expect(binding.percent, '93');
    expect(binding.refreshes, 1);
  });

  testWidgets('a delayed slider edit cannot cross a reconnect', (tester) async {
    await open(tester);
    tester.widget<Slider>(find.byType(Slider)).onChanged!(0);
    gFFI.ffiModel.clear();
    await tester.pump(kDebounceCustomScaleDuration);
    expect(binding.writes, isEmpty);
    expect(binding.refreshes, 0);
  });
}
