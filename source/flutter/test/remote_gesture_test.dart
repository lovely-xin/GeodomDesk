import 'package:flutter/gestures.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_hbb/common/widgets/gestures.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  const a = Offset(100, 130);
  const b = Offset(160, 140);
  const later = Duration(milliseconds: 90);
  const settle = Duration(milliseconds: 610);
  late List<String> events;

  Widget surface({bool hold = true}) => RawGestureDetector(
        behavior: HitTestBehavior.opaque,
        gestures: {
          TapGestureRecognizer:
              GestureRecognizerFactoryWithHandlers<TapGestureRecognizer>(
                  () => TapGestureRecognizer(),
                  (r) => r.onTapUp = (_) => events.add('single')),
          RemoteTapPairRecognizer:
              GestureRecognizerFactoryWithHandlers<RemoteTapPairRecognizer>(
                  () => RemoteTapPairRecognizer(),
                  (r) {
                    r.onDoubleTap = hold ? (_) => events.add('double') : null;
                    r.onTwoFingerTap = (_) => events.add('right');
                    r.onHoldDragStart = hold ? (_) => events.add('down') : null;
                    r.onHoldDragUpdate = (_) => events.add('move');
                    r.onHoldDragCancel = () => events.add('cancel');
                    r.onHoldDragEnd = (_) => events.add('up');
                  }),
          CustomTouchGestureRecognizer:
              GestureRecognizerFactoryWithHandlers<CustomTouchGestureRecognizer>(
                  () => CustomTouchGestureRecognizer(),
                  (r) {
                    r.onOneFingerPanStart = (_) => events.add('start');
                    r.onOneFingerPanEnd = (_) => events.add('end');
                    r.onOneFingerPanCancel = () => events.add('abort');
                    r.onTwoFingerScaleStart = (_) => events.add('pinch');
                    r.onTwoFingerScaleEnd = (_) => events.add('release');
                  }),
        },
        child: const SizedBox.expand(),
      );

  setUp(() => events = []);

  testWidgets('two sequential taps never become a right click or held drag',
      (tester) async {
    await tester.pumpWidget(surface());
    final first = await tester.startGesture(a);
    await first.up();
    await tester.pump(later);
    final second = await tester.createGesture();
    await second.down(a, timeStamp: later);
    await second.up(timeStamp: later);
    await tester.pump(settle);
    expect(events, ['double']);
    await tester.tapAt(a);
    await tester.pump(settle);
    expect(events, ['double', 'single']);
  });

  testWidgets('direct touch releases each tap before the next frame',
      (tester) async {
    await tester.pumpWidget(surface(hold: false));
    await tester.tapAt(a);
    expect(events, ['single']);
    await tester.pump(later);
    await tester.tapAt(b);
    expect(events, ['single', 'single']);
    await tester.pump(settle);
    expect(events, ['single', 'single']);
  });

  for (final reverse in [false, true]) {
    testWidgets('overlapping fingers right click once, reverse=$reverse',
        (tester) async {
      await tester.pumpWidget(surface());
      final first = await tester.startGesture(a);
      final second = await tester.startGesture(b);
      await (reverse ? second : first).up();
      await (reverse ? first : second).up();
      expect(events, ['right']);
      await tester.pump(settle);
      expect(events, ['right']);
    });
  }

  testWidgets('cancel or remove between taps cannot trigger a delayed press',
      (tester) async {
    await tester.pumpWidget(surface());
    final first = await tester.startGesture(a);
    final other = await tester.startGesture(b);
    await other.cancel();
    await first.cancel();
    await tester.pump(settle);
    expect(events, isEmpty);

    await tester.tapAt(a);
    final second = await tester.createGesture();
    await second.down(a, timeStamp: later);
    await tester.pumpWidget(const SizedBox.shrink());
    await second.cancel();
    await tester.pump(settle);
    expect(events, isEmpty);
  });

  for (final cancel in [false, true]) {
    testWidgets('a tap followed by a hold completes only once, cancel=$cancel',
        (tester) async {
      await tester.pumpWidget(surface());
      await tester.tapAt(a);
      await tester.pump(later);
      final second = await tester.createGesture();
      await second.down(a, timeStamp: later);
      await tester.pump(settle);
      await second.moveBy(const Offset(1, 1));
      if (cancel) {
        await second.cancel();
      } else {
        await second.up();
      }
      await tester.pump(settle);
      expect(events, ['down', 'move', cancel ? 'cancel' : 'up']);
    });
  }

  testWidgets('a new drag starts immediately following another drag',
      (tester) async {
    await tester.pumpWidget(surface(hold: false));
    for (var i = 0; i < 2; i++) {
      final drag = await tester.startGesture(a);
      await drag.moveBy(const Offset(50, 0));
      await drag.moveBy(const Offset(10, 0));
      await drag.up();
      await tester.pump(const Duration(milliseconds: 12));
    }
    await tester.pump(settle);
    expect(events, ['start', 'end', 'start', 'end']);
  });

  testWidgets('the remaining finger after a pinch does not press a button',
      (tester) async {
    await tester.pumpWidget(surface());
    final first = await tester.startGesture(a);
    final second = await tester.startGesture(b);
    await second.moveBy(const Offset(100, 0));
    await second.moveBy(const Offset(20, 0));
    await second.up();
    await first.moveBy(const Offset(-40, 0));
    await first.moveBy(const Offset(-20, 0));
    await first.up();
    await tester.pump(settle);
    expect(events, ['pinch', 'release']);
  });
}
