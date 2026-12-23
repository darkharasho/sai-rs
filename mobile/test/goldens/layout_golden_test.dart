// Golden screenshots of the shell at the three layouts, rendered on Linux
// (the fedora44-build distrobox) with the bundled Lilex and IBM Plex Sans.
// Regenerate with `flutter test --update-goldens test/goldens`.
import 'dart:io';
import 'dart:ui';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/layout/shell_state.dart';

import '../support/fake_link_api.dart';
import '../support/link_harness.dart';
import '../support/shell_harness.dart';

Future<void> _loadFonts() async {
  Future<ByteData> bytes(String path) async =>
      ByteData.sublistView(await File(path).readAsBytes());
  final lilex = FontLoader('Lilex')
    ..addFont(bytes('assets/fonts/lilex/Lilex-Regular.ttf'))
    ..addFont(bytes('assets/fonts/lilex/Lilex-Bold.ttf'))
    ..addFont(bytes('assets/fonts/lilex/Lilex-Italic.ttf'));
  final plex = FontLoader('IBM Plex Sans')
    ..addFont(bytes('assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf'))
    ..addFont(bytes('assets/fonts/ibm-plex-sans/IBMPlexSans-SemiBold.ttf'));
  await Future.wait([lilex.load(), plex.load()]);
}

/// Text antialiasing can differ a little between Flutter releases and
/// hosts (CI pins an older Flutter): allow a tiny share of pixels to
/// differ. 0.02 % is under what a small real change makes (a new 16 px
/// top-bar glyph on the phone moved 0.13 %).
class _TolerantComparator extends LocalFileComparator {
  _TolerantComparator(super.testFile);

  static const tolerance = 0.0002;

  @override
  Future<bool> compare(Uint8List imageBytes, Uri golden) async {
    final result = await GoldenFileComparator.compareLists(
      imageBytes,
      await getGoldenBytes(golden),
    );
    if (result.passed || result.diffPercent <= tolerance) {
      result.dispose();
      return true;
    }
    final error = await generateFailureOutput(result, golden, basedir);
    result.dispose();
    throw FlutterError(error);
  }
}

/// Two computers: one on the LAN with two projects (an approval waiting,
/// a chat working), one reached through the relay.
FakeLinkApi _desks() {
  final api = FakeLinkApi();
  FakeDesktops(api)
    ..add('d1', 'studio', [
      wsJson('/home/u/code/app', [
        chatJson('c1', 'fix the build', status: 'working', modified: 300),
        chatJson('c2', 'add a settings page', modified: 200),
        chatJson('c3', 'migrate the db', status: 'waiting', modified: 100),
      ]),
      wsJson('/home/u/code/site', [
        chatJson('s1', 'new landing copy', modified: 50, origin: 'Phone'),
      ]),
    ])
    ..add('d2', 'laptop', [
      wsJson('/home/u/notes', [
        chatJson('n1', 'weekly summary', status: 'background', modified: 10),
      ]),
    ])
    ..setup = (id, l) {
      if (id == 'd2') l.path = 'relay';
      l.topic('chat/c1').snapshotOnSubscribe(_chat);
      // The expanded sidebar lists the project's files.
      l.reply('fs.list', {
        'entries': [
          for (final (name, kind) in [
            ('crates', 'dir'),
            ('docs', 'dir'),
            ('src', 'dir'),
            ('Cargo.toml', 'file'),
            ('README.md', 'file'),
          ])
            {'name': name, 'kind': kind, 'size': 0, 'modified': 0},
        ],
      });
    };
  return api;
}

/// Chat c1 as the open chat shows it: one of most kinds of item.
const _chat = {
  'header': {
    'chat_id': 'c1',
    'provider': 'claude',
    'project': '/home/u/code/app',
    'created': 1766400000,
  },
  'items': [
    {'kind': 'user', 'value': 'fix the build'},
    {
      'kind': 'thinking',
      'value': 'The error is in the imports.\nCheck main.rs.',
    },
    {
      'kind': 'assistant',
      'value':
          'The build fails on a **missing import** in `src/main.rs`:\n\n'
          '```\nerror[E0432]: unresolved import `crate::cfg`\n```\n\n'
          '- add the `use`\n- run the tests again',
    },
    {
      'kind': 'tool',
      'value': {
        'id': 't1',
        'name': 'Bash',
        'input': {'command': 'cargo build'},
        'output': 'error[E0432]',
        'status': 'failed',
      },
    },
    {
      'kind': 'tool',
      'value': {
        'id': 't2',
        'name': 'Read',
        'input': {'file_path': 'src/main.rs'},
        'output': 'fn main() {}\n',
        'status': 'done',
      },
    },
    {'kind': 'notice', 'value': 'rate limited, retrying'},
    {
      'kind': 'approval',
      'value': {
        'id': 'a1',
        'title': 'Edit main.rs',
        'detail': 'src/main.rs: add use crate::cfg;',
        'state': 'pending',
      },
    },
  ],
  'first_index': 0,
  'working': true,
  'queued': ['then run clippy'],
};

Future<void> _pump(WidgetTester tester, Size size, FakeLinkApi api) async {
  tester.platformDispatcher.platformBrightnessTestValue = Brightness.dark;
  addTearDown(tester.platformDispatcher.clearPlatformBrightnessTestValue);
  useScreen(tester, size, ratio: 2);
  await tester.pumpWidget(shellApp(api));
  await tester.pumpAndSettle();
  api.link('d1').topic('notify').event({
    'kind': 'approval',
    'project': '/home/u/code/app',
    'chat_id': 'c3',
    'title': 'migrate the db',
    'message': 'Run: sqlx migrate run',
  });
  await tester.pumpAndSettle();
}

void _openChat(WidgetTester tester) =>
    ProviderScope.containerOf(tester.element(find.byKey(ShellKeys.root)))
        .read(shellProvider.notifier)
        .openChat('d1', '/home/u/code/app', 'c1');

void main() {
  setUpAll(() async {
    await _loadFonts();
    final base = goldenFileComparator as LocalFileComparator;
    goldenFileComparator = _TolerantComparator(
      base.basedir.resolve('layout_golden_test.dart'),
    );
  });

  testWidgets('golden_phone_inbox', (tester) async {
    await _pump(tester, const Size(390, 844), _desks());
    await expectLater(
      find.byType(WidgetsApp),
      matchesGoldenFile('phone_390x844.png'),
    );
  });

  testWidgets('golden_duo_cover_short_chat', (tester) async {
    // The iPhone Duo's cover screen: the short compact layout, under a
    // status bar and camera (59 pt) with a home indicator (21 pt).
    const pad = FakeViewPadding(top: 59 * 2, bottom: 21 * 2);
    tester.view.padding = pad;
    tester.view.viewPadding = pad;
    addTearDown(tester.view.resetPadding);
    addTearDown(tester.view.resetViewPadding);
    await _pump(tester, const Size(466, 678), _desks());
    _openChat(tester);
    await tester.pumpAndSettle();
    await expectLater(
      find.byType(WidgetsApp),
      matchesGoldenFile('duo_cover_466x678.png'),
    );
  });

  testWidgets('golden_foldable_unfolded_with_hinge', (tester) async {
    tester.view.displayFeatures = [
      const DisplayFeature(
        bounds: Rect.fromLTWH(437, 0, 10, 1104),
        type: DisplayFeatureType.hinge,
        state: DisplayFeatureState.postureFlat,
      ),
    ];
    addTearDown(tester.view.resetDisplayFeatures);
    await _pump(tester, const Size(884, 1104), _desks());
    _openChat(tester);
    await tester.pumpAndSettle();
    await expectLater(
      find.byType(WidgetsApp),
      matchesGoldenFile('foldable_884x1104_hinge.png'),
    );
  });

  testWidgets('golden_ipad_landscape', (tester) async {
    await _pump(tester, const Size(1366, 1024), _desks());
    _openChat(tester);
    await tester.pumpAndSettle();
    await expectLater(
      find.byType(WidgetsApp),
      matchesGoldenFile('ipad_1366x1024.png'),
    );
  });
}
