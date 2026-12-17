import 'package:flutter/services.dart';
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

  test('pasting an ID with a trailing newline formats it like typing', () {
    final formatted = IDTextInputFormatter().formatEditUpdate(
      TextEditingValue.empty,
      const TextEditingValue(
        text: '53464938\r\n',
        selection: TextSelection.collapsed(offset: 10),
      ),
    );
    expect(formatted.text, '53 464 938');
  });

  test('active composition waits for a commit, even when text is identical',
      () {
    const composing = TextEditingValue(
      text: '123456',
      composing: TextRange(start: 0, end: 6),
      selection: TextSelection.collapsed(offset: 6),
    );
    final formatter = IDTextInputFormatter();
    expect(formatter.formatEditUpdate(TextEditingValue.empty, composing),
        composing);
    final committed = composing.copyWith(composing: TextRange.empty);
    final formatted = formatter.formatEditUpdate(composing, committed);
    expect(formatted.text, '123 456');
    expect(formatted.selection.extentOffset, 7);
  });

  test('selection direction and relay suffix survive a grouped paste', () {
    const pasted = TextEditingValue(
      text: ' 12\t345678 /r',
      selection: TextSelection(baseOffset: 10, extentOffset: 4),
    );
    final formatted =
        IDTextInputFormatter().formatEditUpdate(TextEditingValue.empty, pasted);
    expect(formatted.text, '12 345 678/r');
    expect(formatted.selection,
        const TextSelection(baseOffset: 10, extentOffset: 3));
    final noSelection = IDTextInputFormatter().formatEditUpdate(
        TextEditingValue.empty, const TextEditingValue(text: '123456'));
    expect(noSelection.selection.isValid, isFalse);
  });

  test('backspace and forward delete move across an automatic separator', () {
    final formatter = IDTextInputFormatter();
    TextEditingValue at(String text, int index) => TextEditingValue(
        text: text, selection: TextSelection.collapsed(offset: index));
    final deletedSpace = at('123456/r', 3);
    final left = formatter.formatEditUpdate(at('123 456/r', 4), deletedSpace);
    expect(left, at('123 456/r', 3));
    final right = formatter.formatEditUpdate(at('123 456/r', 3), deletedSpace);
    expect(right, at('123 456/r', 4));
    expect(
        formatter.formatEditUpdate(left, at('12 456/r', 2)).text, '12 456/r');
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
