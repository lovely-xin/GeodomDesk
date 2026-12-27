import 'package:flutter/material.dart';
import 'package:flutter_hbb/common/formatter/id_formatter.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  group('formatID', () {
    test('groups typed IDs from the right', () {
      expect(formatID('53464938'), '53 464 938');
      expect(formatID('123456789'), '123 456 789');
      expect(formatID('1234'), '1 234');
    });

    test('ignores line breaks, tabs and non-breaking spaces from a paste', () {
      expect(formatID('53464938\r\n'), '53 464 938');
      expect(formatID('53464938\n'), '53 464 938');
      expect(formatID('\t53464938'), '53 464 938');
      expect(formatID('53\u00a0464\u00a0938'), '53 464 938');
    });

    test('keeps the relay suffix', () {
      expect(formatID(r'53464938\r'), r'53 464 938\r');
    });

    test('leaves non-numeric input alone', () {
      expect(formatID('my-host.example.com'), 'my-host.example.com');
    });
  });

  test('trimID drops all whitespace', () {
    expect(trimID('53 464 938\r\n'), '53464938');
    expect(trimID('53\u00a0464\u00a0938'), '53464938');
  });

  test('paste and selection keep the original platform offsets', () {
    final controller = IDTextEditingController();
    addTearDown(controller.dispose);
    const pasted = TextEditingValue(
      text: ' 12\t345678 /r\r\n',
      selection: TextSelection(baseOffset: 10, extentOffset: 4),
    );
    controller.value = pasted;
    expect(controller.id, '12345678/r');
    expect(controller.value, pasted);
    expect(formatID(controller.id), '12 345 678/r');
    controller.id = r'53 464 938\r';
    expect(controller.text, r'53464938\r');
    expect(controller.selection.isValid, isFalse);
    controller.id = '研发 01';
    expect(controller.text, '研发 01');
  });

  testWidgets('rapid digit changes do not send stale edits back to the IME',
      (tester) async {
    final controller = IDTextEditingController();
    addTearDown(controller.dispose);
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(body: TextField(controller: controller))));
    await tester.showKeyboard(find.byType(TextField));
    await tester.pump();
    final input = tester.testTextInput;
    input.log.clear();
    const id = '799919231';
    for (var i = 1; i <= id.length; i++) {
      input.updateEditingValue(TextEditingValue(
          text: id.substring(0, i),
          selection: TextSelection.collapsed(offset: i)));
    }
    await tester.pump();
    expect(controller.text, id);
    expect(controller.selection.extentOffset, id.length);
    expect(input.log.where((c) => c.method == 'TextInput.setEditingState'),
        isEmpty);
  });

  testWidgets('spacing is visual only including with a relay suffix',
      (tester) async {
    final controller = IDTextEditingController();
    addTearDown(controller.dispose);
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(body: TextField(controller: controller))));
    final context = tester.element(find.byType(TextField));
    for (final text in [
      '123', '1234', '53464938', '123456789/r', r'0123456\r',
    ]) {
      controller.text = text;
      final span = controller.buildTextSpan(
          context: context,
          style: const TextStyle(fontSize: 20),
          withComposing: true);
      expect(span.toPlainText(), text);
      final drawn = StringBuffer(span.text ?? '');
      for (final child in span.children ?? const <InlineSpan>[]) {
        drawn.write(child.toPlainText());
        if ((child.style?.letterSpacing ?? 0) > 0) drawn.write(' ');
      }
      expect(drawn.toString(), formatID(text));
    }
  });

  testWidgets('composition and long pasted text stay on the default path',
      (tester) async {
    final controller = IDTextEditingController();
    addTearDown(controller.dispose);
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(body: TextField(controller: controller))));
    final context = tester.element(find.byType(TextField));
    TextSpan painted() => controller.buildTextSpan(
        context: context, style: const TextStyle(), withComposing: true);
    const composing = TextEditingValue(
      text: '123456',
      composing: TextRange(start: 0, end: 6),
      selection: TextSelection.collapsed(offset: 6),
    );
    controller.value = composing;
    expect(painted().toPlainText(), composing.text);
    expect(controller.value, composing);
    expect(painted().children!.any((s) =>
        s.style?.decoration == TextDecoration.underline), isTrue);
    controller.value = composing.copyWith(composing: TextRange.empty);
    expect(painted().children!.any((s) => s.style?.letterSpacing != null),
        isTrue);
    for (final text in ['user.example:22', '智库 01', '1' * 4096]) {
      controller.text = text;
      expect(painted().text, text);
      expect(controller.text, text);
    }
  });

  test('backspace and delete operate on digits without a hidden separator', () {
    final controller = IDTextEditingController();
    addTearDown(controller.dispose);
    controller.id = '123 456/r';
    expect(controller.text, '123456/r');
    const caret = TextSelection.collapsed(offset: 3);
    controller.selection = caret;
    final raw = controller.value;
    expect(raw.replaced(const TextRange(start: 2, end: 3), '').text, '12456/r');
    expect(raw.replaced(const TextRange(start: 3, end: 4), '').text, '12356/r');
  });

  test('search normalizes IDs, preserving spaces in names and host strings',
      () {
    expect(peerSearchQuery('12\u00a0345\t678'), '12345678');
    expect(peerSearchQuery('  QA Server  '), 'qa server');
    expect(peerSearchQuery('研发 01'), '研发 01');
    expect(formatID('0xABCD'), '0xABCD');
    expect(formatID('server.example:22'), 'server.example:22');
  });
}
