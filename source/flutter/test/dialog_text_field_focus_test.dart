import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/common/widgets/dialog.dart';

void main() {
  testWidgets('verification input follows its current controller exactly once',
      (tester) async {
    final original = TextEditingController();
    final replacement = TextEditingController();
    addTearDown(original.dispose);
    addTearDown(replacement.dispose);
    final changes = <String>[];
    Future<void> show(TextEditingController controller) => tester.pumpWidget(
          MaterialApp(
              home: Scaffold(
                  body: DialogVerificationCodeField(
            controller: controller,
            title: 'Verification code',
            autoFocus: false,
            onChanged: (_, __) => changes.add(controller.text),
          ))),
        );

    await show(original);
    await show(original);
    final field = tester.widget<TextField>(find.byType(TextField));
    expect(field.autofocus, isFalse);
    expect(field.autocorrect, isFalse);
    expect(field.enableSuggestions, isFalse);
    original.text = '1';
    original.selection = const TextSelection.collapsed(offset: 0);
    await show(replacement);
    original.text = '2';
    replacement.text = '3';
    await tester.pumpWidget(const SizedBox.shrink());
    replacement.clear();
    expect(changes, ['1', '3']);
  });

  // Passes trivially on Flutter 3.24; the macOS arm64 CI job runs it against
  // the 3.44-patched sources, where desktop fields select all on focus (#17143).
  testWidgets('dialog text field keeps the caret when it regains focus',
      (tester) async {
    final controller = TextEditingController();
    final focusNode = FocusNode();
    addTearDown(controller.dispose);
    addTearDown(focusNode.dispose);

    await tester.pumpWidget(MaterialApp(
      home: Scaffold(
        body: DialogTextField(
          title: '2FA code',
          controller: controller,
          focusNode: focusNode,
        ),
      ),
    ));
    await tester.enterText(find.byType(TextField), '1');
    focusNode.unfocus();
    await tester.pump();
    focusNode.requestFocus();
    await tester.pump();

    expect(controller.selection, const TextSelection.collapsed(offset: 1));
  }, variant: TargetPlatformVariant.desktop());
}
