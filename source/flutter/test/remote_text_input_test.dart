import 'package:flutter/widgets.dart';
import 'package:flutter_hbb/mobile/remote_text_input.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  late TextEditingController editor;
  late RemoteTextInput input;
  final sent = <String>[];
  var allowed = true;
  const prefix = '111';

  setUp(() {
    allowed = true;
    sent.clear();
    editor = TextEditingController(text: prefix);
    input = RemoteTextInput(editor,
        allowed: () => allowed,
        backspace: () => sent.add('BACK'),
        insert: sent.add);
    addTearDown(() {
      input.dispose();
      editor.dispose();
    });
  });

  void edit(String text, {bool composing = false}) {
    final value = prefix + text;
    editor.value = TextEditingValue(
      text: value,
      selection: TextSelection.collapsed(offset: value.length),
      composing: composing
          ? TextRange(start: prefix.length, end: value.length)
          : TextRange.empty,
    );
  }

  test(
      'composition is not sent before commit, including composition-only changes',
      () {
    edit('n', composing: true);
    edit('ni', composing: true);
    edit('你', composing: true);
    expect(sent, isEmpty);
    edit('你');
    edit('你a', composing: true);
    edit('你啊');
    expect(sent, ['你', '啊']);
  });

  test('replacements, paired punctuation and multi-grapheme deletion', () {
    edit('a');
    edit('啊');
    edit('啊（）');
    edit('啊（你）');
    expect(sent, ['a', 'BACK', '啊', '（）', 'BACK', '你）']);
    input.reset();
    sent.clear();
    edit('欢迎👨‍👩‍👧');
    edit('');
    expect(sent, ['欢迎👨‍👩‍👧', 'BACK', 'BACK', 'BACK']);
  });

  test('backspace padding, paste, newline, selection and lost control', () {
    editor.text = '11';
    editor.text = '11a';
    editor.text = '粘贴';
    editor.text = '粘贴\n';
    editor.selection = const TextSelection.collapsed(offset: 0);
    expect(sent, ['BACK', 'a', '粘贴', '\n']);
    allowed = false;
    editor.text = 'blocked';
    allowed = true;
    editor.text = 'blocked!';
    expect(sent, hasLength(4));
    input.reset();
    edit('ok');
    expect(sent.last, 'ok');
  });
}
