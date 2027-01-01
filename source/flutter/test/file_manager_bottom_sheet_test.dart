import 'package:flutter/material.dart';
import 'package:flutter_hbb/mobile/pages/file_manager_page.dart';
import 'package:flutter_hbb/models/file_model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:get/get.dart' show Obx;

import 'fixtures/client_binding.dart';

void main() {
  Widget buildSubject({
    VoidCallback? onCanceled,
    List<IconButton>? actions,
  }) {
    return MaterialApp(
      home: Scaffold(
        bottomSheet: BottomSheetBody(
          leading: const Icon(Icons.check),
          title: 'Wybrano',
          text: '1 elementów [Lokalny]',
          onCanceled: onCanceled,
          actions: actions,
        ),
      ),
    );
  }

  testWidgets('mobile cancel stays with the active removal, including its parent',
      (tester) async {
    platformFFI.setBindingForTesting(ClientBinding());
    final jobs = JobController(() => throw StateError('native call'), () => null);
    final upload = jobs.addTransferJob(Entry()..path = '/upload', false);
    final file = jobs.addDeleteFileJob(Entry()..path = '/first', true);
    await tester.pumpWidget(MaterialApp(
      home: Scaffold(
        bottomSheet: Obx(() =>
            BottomSheetBody.removal(jobs) ?? const Text('ordinary actions')),
      ),
    ));
    expect(find.text('ordinary actions'), findsOneWidget);
    final first = jobs.removeEntry(file, 0, () async {});
    await tester.pump();
    expect(find.text('first'), findsOneWidget);
    final button = find.byIcon(Icons.cancel_outlined);
    final oldCancel = tester.widget<BottomSheetBody>(
        find.byType(BottomSheetBody)).onCanceled!;
    await tester.tap(button);
    await tester.pump();
    expect(await first, isFalse);

    final folder = jobs.addDeleteDirJob(Entry()..path = '/folder', true, 1);
    final parent = jobs.removeEntry(JobController.jobID.next(), 0, () async {},
        directoryJob: folder);
    await tester.pump();
    oldCancel();
    expect(find.text('folder'), findsOneWidget);
    expect(jobs.pendingRemoval?.id, folder);
    await tester.tap(button);
    await tester.pump();
    expect(await parent, isFalse);
    expect(jobs.jobTable.single, same(upload));
    expect(upload.state, JobState.inProgress);
    expect(find.text('ordinary actions'), findsOneWidget);
  });

  testWidgets('keeps action buttons above bottom system navigation bar',
      (tester) async {
    tester.view.physicalSize = const Size(360, 800);
    tester.view.devicePixelRatio = 1.0;
    tester.view.padding = const FakeViewPadding(bottom: 48);
    tester.view.viewPadding = const FakeViewPadding(bottom: 48);
    addTearDown(tester.view.reset);

    var canceled = false;
    await tester.pumpWidget(buildSubject(
      onCanceled: () => canceled = true,
      actions: [
        IconButton(icon: const Icon(Icons.save_alt), onPressed: () {}),
        IconButton(icon: const Icon(Icons.compare_arrows), onPressed: () {}),
        IconButton(icon: const Icon(Icons.delete_forever), onPressed: () {}),
      ],
    ));

    expect(tester.takeException(), isNull);
    expect(tester.getSize(find.byType(BottomSheetBody)).height, 113.0);
    for (final icon in const [
      Icons.save_alt,
      Icons.compare_arrows,
      Icons.delete_forever,
      Icons.cancel_outlined,
    ]) {
      expect(tester.getBottomRight(find.byIcon(icon)).dy,
          lessThanOrEqualTo(752.0));
    }

    await tester.tap(find.byIcon(Icons.cancel_outlined));
    await tester.pump();
    expect(canceled, isTrue);
  });

  testWidgets('preserves default height when bottom inset is zero',
      (tester) async {
    tester.view.physicalSize = const Size(360, 800);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);

    await tester.pumpWidget(buildSubject());

    expect(tester.takeException(), isNull);
    expect(tester.getSize(find.byType(BottomSheetBody)).height, 65.0);
  });
}
