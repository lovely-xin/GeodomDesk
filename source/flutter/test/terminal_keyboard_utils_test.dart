import 'package:flutter/material.dart';
import 'package:flutter_hbb/mobile/pages/terminal_page.dart'
    show TerminalExtraKeys;
import 'package:flutter_hbb/mobile/terminal_keyboard_utils.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_test/flutter_test.dart';

import 'fixtures/client_binding.dart';

void main() {
  group('mobile terminal keyboard layout', () {
    test('keeps keys in their expected rows', () {
      expect(
        terminalKeyboardRow1Keys,
        ['Esc', '/', '|', 'Home', '↑', 'End', r'\'],
      );
      expect(
        terminalKeyboardRow2Keys,
        ['Tab', 'Ctrl+C', '~', '←', '↓', '→'],
      );
      expect(
        terminalKeyboardRow3Keys,
        ['Ctrl', 'Alt', '-', 'PgUp', 'PgDn'],
      );
    });

    for (final width in [320.0, 360.0]) {
      for (final scale in [1.0, 2.5]) {
        testWidgets('all keys fit $width dp at text scale $scale',
            (tester) async {
          platformFFI.setBindingForTesting(ClientBinding());
          var expanded = false;
          final sent = <String>[];
          await tester.pumpWidget(MaterialApp(
            theme: ThemeData(
              visualDensity: VisualDensity.standard,
              materialTapTargetSize: MaterialTapTargetSize.padded,
            ),
            home: Scaffold(
              body: MediaQuery(
                data: MediaQueryData(textScaler: TextScaler.linear(scale)),
                child: SizedBox(
                  width: width,
                  child: StatefulBuilder(
                    builder: (_, update) => TerminalExtraKeys(
                      expanded: expanded,
                      ctrlLocked: false,
                      altLocked: false,
                      onToggle: () => update(() => expanded = !expanded),
                      onKey: sent.add,
                    ),
                  ),
                ),
              ),
            ),
          ));
          final keys = find.byType(ElevatedButton);
          expect(keys, findsNWidgets(14));
          await tester.tap(keys.at(6));
          await tester.tap(keys.at(8));
          await tester.tap(keys.at(13));
          await tester.pumpAndSettle();
          expect(keys, findsNWidgets(19));
          expect(tester.takeException(), isNull);
          for (var i = 0; i < 19; i++) {
            final key = tester.getRect(keys.at(i));
            expect(key.width, width == 320 ? 44 : 48);
            expect(key.height, greaterThanOrEqualTo(48));
            expect(key.left, greaterThanOrEqualTo(0));
            expect(key.right, lessThanOrEqualTo(width));
            expect(key.left, tester.getRect(keys.at(i % 7)).left);
          }
          await tester.tap(keys.at(14));
          await tester.tap(keys.at(15));
          await tester.tap(keys.at(18));
          expect(sent, [r'\', 'Ctrl+C', 'Ctrl', 'Alt', 'PgDn']);
          await tester.tap(keys.at(13));
          await tester.pumpAndSettle();
          expect(keys, findsNWidgets(14));
        });
      }
    }
  });
}
