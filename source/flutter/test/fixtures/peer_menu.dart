import 'package:flutter_test/flutter_test.dart';

/// The Windows shortcut entry can push later actions below the viewport.
Future<void> tapPeerMenuItem(WidgetTester tester, String label) async {
  final item = find.text(label);
  await tester.ensureVisible(item);
  await tester.pumpAndSettle();
  await tester.tap(item.hitTestable());
  await tester.pumpAndSettle();
}
