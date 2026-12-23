import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/files/editor_view.dart' show FilesKeys;
import 'package:sai_rs/files/file_reveal.dart';
import 'package:sai_rs/files/files_data.dart';
import 'package:sai_rs/layout/shell_state.dart';
import 'package:sai_rs/layout/views.dart';
import 'package:sai_rs/search/search_data.dart';
import 'package:sai_rs/search/search_view.dart';

import '../support/fonts.dart';
import '../support/git_desk.dart';
import '../support/link_harness.dart';

const topic = 'search/$root';

/// The search view on a phone.
Future<void> openSearch(WidgetTester tester, GitDesk desk) async {
  usePhone(tester);
  await openApp(tester, desk);
  container(tester).read(shellProvider.notifier).setView(SaiView.search);
  await tester.pumpAndSettle();
}

/// The highlighted parts of a result's preview.
List<String> highlighted(WidgetTester tester, String path, int line) {
  final text = tester.widget<RichText>(
    find.descendant(
      of: find.byKey(SearchKeys.match(path, line)),
      matching: find.byKey(SearchKeys.preview),
    ),
  );
  final out = <String>[];
  text.text.visitChildren((span) {
    if (span is TextSpan &&
        span.style?.backgroundColor != null &&
        span.text != null) {
      out.add(span.text!);
    }
    return true;
  });
  return out;
}

void main() {
  setUpAll(loadAppFonts);

  test('scalar_columns_to_utf16', () {
    const s = '// 🦀 needle';
    final m = SearchMatch.from({
      'path': 'src/c.rs',
      'line': 1,
      'col': 6,
      'preview': s,
      'ranges': [
        [5, 11],
      ],
    })!;
    expect(m.utf16Ranges, [(6, 12)]);
    expect(s.substring(6, 12), 'needle');
    // Out of range columns are clamped, not thrown.
    final odd = SearchMatch.from({
      'path': 'x',
      'line': 2,
      'col': 1,
      'preview': 'ab',
      'ranges': [
        [1, 40],
      ],
    })!;
    expect(odd.utf16Ranges, [(1, 2)]);
  });

  testWidgets('search_streams_and_opens_line', (tester) async {
    final desk = GitDesk(
      setup: (link) => link.topic('buffer/$root/src/b.rs').snapshotOnSubscribe({
        'path': '$root/src/b.rs',
        'version': 1,
        'lines': 3,
        'language': 'Rust',
        'text': 'fn needle() {}\nfn other() {}\n',
      }),
    );
    await openSearch(tester, desk);
    expect(find.byKey(SearchKeys.field), findsOneWidget);
    await tester.enterText(find.byKey(SearchKeys.field), 'needle');
    // Typing settles first.
    await tester.pump(const Duration(milliseconds: 50));
    expect(desk.link.topic(topic).subscribes, isEmpty);
    await tester.pump(SearchController.settle);
    await tester.pump();
    final t = desk.link.topic(topic);
    expect(t.subscribes.single, fixtureData('sub_search'));
    t.snapshot({'matches': <Object?>[]});
    t.event(fixtureData('ev_search_matches'));
    await tester.pump();
    await tester.pump();
    // Grouped by file, as they come.
    expect(find.byKey(SearchKeys.file('a.txt')), findsOneWidget);
    expect(find.byKey(SearchKeys.file('src/b.rs')), findsOneWidget);
    expect(find.byKey(SearchKeys.file('src/c.rs')), findsOneWidget);
    expect(find.byKey(SearchKeys.match('src/c.rs', 1)), findsOneWidget);
    // Columns count scalars: the crab is one, the highlight lands on
    // the word.
    expect(highlighted(tester, 'src/c.rs', 1), ['needle']);
    expect(highlighted(tester, 'a.txt', 1), ['needle']);
    expect(find.text('Searching… 3 lines in 3 files'), findsOneWidget);
    t.event(fixtureData('ev_search_done'));
    await tester.pump();
    await tester.pump();
    expect(find.text('3 lines in 3 files'), findsOneWidget);

    // A new query stops the old search and starts a new one.
    t.subscribes.clear();
    final before = t.unsubscribes;
    await tester.enterText(find.byKey(SearchKeys.field), 'Needle');
    await tester.pump(SearchController.settle);
    await tester.pump();
    expect(t.unsubscribes, greaterThanOrEqualTo(before));
    expect(t.subscribes.single, {
      'query': 'Needle',
      'case': false,
      'regex': false,
      'whole_word': false,
    });
    // The toggles go with it, and stop the running search.
    final runningUnsubs = t.unsubscribes;
    await tester.tap(find.byKey(SearchKeys.toggle('case')));
    await tester.tap(find.byKey(SearchKeys.toggle('regex')));
    await tester.tap(find.byKey(SearchKeys.toggle('word')));
    await tester.pump(SearchController.settle);
    await tester.pump();
    expect(t.unsubscribes, greaterThan(runningUnsubs));
    expect(t.subscribes.last, {
      'query': 'Needle',
      'case': true,
      'regex': true,
      'whole_word': true,
    });
    // The new search starts empty and fills as it streams.
    expect(find.byKey(SearchKeys.file('a.txt')), findsNothing);
    t.snapshot({'matches': <Object?>[]});
    t.event(fixtureData('ev_search_matches'));
    await tester.pump();
    await tester.pump();
    expect(find.byKey(SearchKeys.file('a.txt')), findsOneWidget);

    // Tapping a line opens the file there.
    await tester.tap(find.byKey(SearchKeys.match('src/b.rs', 1)));
    await tester.pumpAndSettle();
    final s = container(tester).read(shellProvider);
    expect(s.view, SaiView.files);
    expect(s.file, 'src/b.rs');
    final buf = container(tester)
        .read(bufferProvider(const FileKey('d1', root, 'src/b.rs')));
    expect(buf.selection?.start, (0, 3));
    expect(buf.selection?.end, (0, 9));

    // In edit mode, with the keyboard up, a reveal moves the selection and
    // leaves editing on.
    const key = FileKey('d1', root, 'src/b.rs');
    await tester.tap(find.byKey(FilesKeys.editToggle));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(FilesKeys.editorScroll));
    await tester.pumpAndSettle();
    expect(tester.testTextInput.isVisible, isTrue);
    container(tester)
        .read(fileRevealProvider.notifier)
        .request(const FileReveal(key, 1, col: 3, length: 5));
    await tester.pumpAndSettle();
    final edited = container(tester).read(bufferProvider(key));
    expect(edited.editing, isTrue);
    expect(edited.selection?.start, (1, 3));
    expect(edited.selection?.end, (1, 8));
    expect(container(tester).read(fileRevealProvider), isNull);
    expect(tester.testTextInput.isVisible, isTrue);
  });

  testWidgets('search_error_shown', (tester) async {
    final desk = GitDesk();
    await openSearch(tester, desk);
    await tester.tap(find.byKey(SearchKeys.toggle('regex')));
    await tester.enterText(find.byKey(SearchKeys.field), '(');
    await tester.pump(SearchController.settle);
    await tester.pump();
    final t = desk.link.topic(topic);
    t.snapshot({'matches': <Object?>[]});
    t.event(fixtureData('ev_search_error'));
    await tester.pump();
    await tester.pump();
    expect(find.text('bad regex: unclosed group'), findsOneWidget);
  });

  testWidgets('search_on_duo_cover_with_rail', (tester) async {
    useDuo(tester);
    final desk = GitDesk();
    await openApp(tester, desk, overrides: [duoScreen]);
    container(tester).read(shellProvider.notifier).setView(SaiView.search);
    await tester.pumpAndSettle();
    for (final k in [
      SearchKeys.field,
      SearchKeys.toggle('case'),
      SearchKeys.toggle('regex'),
      SearchKeys.toggle('word'),
    ]) {
      final r = tester.getRect(find.byKey(k));
      expect(r.right, lessThanOrEqualTo(407.01), reason: '$k');
      expect(r.height, greaterThanOrEqualTo(44), reason: '$k');
    }
  });
}
