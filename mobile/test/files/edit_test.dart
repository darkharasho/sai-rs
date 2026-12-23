import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/files/edit_ops.dart' show diffEdits;
import 'package:sai_rs/files/editor_view.dart';
import 'package:sai_rs/files/buffer_text.dart' show utf8Length;
import 'package:sai_rs/files/files_data.dart';
import 'package:sai_rs/files/unsent_store.dart';
import 'package:sai_rs/layout/screen.dart';
import 'package:sai_rs/layout/shell_state.dart';
import 'package:sai_rs/link/link_api.dart';

import '../support/fake_link_api.dart';
import '../support/link_harness.dart';
import '../support/shell_harness.dart';
import 'files_test.dart'
    show
        FilesDesk,
        big,
        bufferSnap,
        bufferTopic,
        container,
        fixtures,
        openFile,
        root,
        spansFor;

/// Versions are seeded from the desktop's clock in milliseconds: past
/// 32 bits.
const v0 = 1766400000000;

/// A desktop that applies `buffer.edit`s as the real one does when
/// nothing else changed: the event (with the `edit_id`) goes out first,
/// then the answer.
class EditServer {
  EditServer(this.path, {this.version = v0});

  final String path;
  int version;

  /// Hold the next answers until completed (null answers at once).
  Completer<void>? gate;

  /// Echo nothing: the test sends the events itself.
  bool manual = false;

  void install(FakeLink link) {
    link.on('buffer.edit', (args) async {
      final a = args! as Map;
      await gate?.future;
      if (manual) return {'version': version};
      version++;
      link.topic(bufferTopic(path)).event({
        'version': version,
        'edits': a['edits'],
        'edit_id': a['edit_id'],
      });
      return {'version': version};
    });
  }
}

FileKey keyOf(String path) => FileKey('d1', root, path);

BufferState bufferOf(WidgetTester tester, String path) =>
    container(tester).read(bufferProvider(keyOf(path)));

BufferController ctrlOf(WidgetTester tester, String path) =>
    container(tester).read(bufferProvider(keyOf(path)).notifier);

/// What the keyboard has: the editor's last value, typed into.
class Ime {
  Ime(this.tester);

  final WidgetTester tester;
  TextEditingValue? _value;
  int _seen = -1;

  TextEditingValue get value {
    final log = tester.testTextInput.log;
    final last = log.lastIndexWhere(
      (c) => c.method == 'TextInput.setEditingState',
    );
    if (last > _seen || _value == null) {
      _seen = last;
      _value = TextEditingValue.fromJSON(tester.testTextInput.editingState!);
    }
    return _value!;
  }

  /// Type [s] at the caret (over the selection).
  Future<void> type(String s) async {
    final v = value;
    final sel = v.selection;
    final text = v.text.replaceRange(sel.start, sel.end, s);
    final next = TextEditingValue(
      text: text,
      selection: TextSelection.collapsed(offset: sel.start + s.length),
    );
    _value = next;
    _seen = tester.testTextInput.log.lastIndexWhere(
      (c) => c.method == 'TextInput.setEditingState',
    );
    tester.testTextInput.updateEditingValue(next);
    await tester.pump();
  }

  /// Backspace once.
  Future<void> backspace() async {
    final v = value;
    final sel = v.selection;
    final start = sel.isCollapsed ? sel.start - 1 : sel.start;
    final next = TextEditingValue(
      text: v.text.replaceRange(start, sel.end, ''),
      selection: TextSelection.collapsed(offset: start),
    );
    _value = next;
    _seen = tester.testTextInput.log.lastIndexWhere(
      (c) => c.method == 'TextInput.setEditingState',
    );
    tester.testTextInput.updateEditingValue(next);
    await tester.pump();
  }
}

/// Open [path] (a snapshot of [text]) on a phone, turn editing on and
/// tap line [line] at column [col].
Future<Ime> openEditing(
  WidgetTester tester,
  FilesDesk desk,
  String path, {
  int line = 0,
  int col = 0,
}) async {
  await openFile(tester, desk, path);
  await tester.tap(find.byKey(FilesKeys.editToggle));
  await tester.pumpAndSettle();
  await tapAt(tester, line, col);
  return Ime(tester);
}

/// Tap the editor at [line], [col] (columns of a monospace cell).
Future<void> tapAt(WidgetTester tester, int line, int col) async {
  final origin = tester.getTopLeft(find.byKey(FilesKeys.editorScroll));
  final cell = EditorPainter.debugCell;
  final lineH = EditorPainter.debugLineHeight;
  final y = editorScrollY(tester);
  await tester.tapAt(
    origin +
        Offset(
          EditorPainter.debugTextLeft + col * cell + 1,
          (line + 0.5) * lineH - y,
        ),
  );
  await tester.pumpAndSettle();
}

double editorScrollY(WidgetTester tester) => tester
    .state<ScrollableState>(
      find
          .descendant(
            of: find.byKey(FilesKeys.editorScroll),
            matching: find.byType(Scrollable),
          )
          .first,
    )
    .position
    .pixels;

FilesDesk deskWith(
  String path,
  String text, {
  EditServer? server,
  int version = v0,
  void Function(FakeLink)? setup,
}) => FilesDesk(
  setup: (link) {
    link
        .topic(bufferTopic(path))
        .snapshotOnSubscribe(bufferSnap(text, version: version));
    link.on('buffer.spans', (a) => spansFor(a, version));
    server?.install(link);
    setup?.call(link);
  },
);

/// iOS's answer on the Duo cover screen: the status bar runs down the
/// right-hand column, under the camera.
class _DuoScreen extends NativeScreenNotifier {
  @override
  NativeScreen build() => const NativeScreen(
    statusBar: Rect.fromLTWH(407, 0, 59, 230),
    safeArea: EdgeInsets.fromLTRB(0, 0, 59, 21),
  );
}

void main() {
  testWidgets('typing_sends_debounced_edits', (tester) async {
    final server = EditServer('a.rs');
    final desk = deskWith('a.rs', 'fn a() {}\nfn b() {}\n', server: server);
    final ime = await openEditing(tester, desk, 'a.rs', line: 1, col: 9);
    expect(tester.testTextInput.isVisible, isTrue);
    for (final ch in ['x', 'y', 'z']) {
      await ime.type(ch);
      await tester.pump(const Duration(milliseconds: 50));
    }
    // Typing still going on: nothing sent yet.
    expect(desk.link.sent('buffer.edit'), isEmpty);
    expect(bufferOf(tester, 'a.rs').text!.line(1), 'fn b() {}xyz');
    await tester.pump(const Duration(milliseconds: 150));
    await tester.pump();
    final sent = desk.link.sent('buffer.edit');
    expect(sent, hasLength(1));
    final args = sent.single.args! as Map;
    expect(args['root'], root);
    expect(args['path'], 'a.rs');
    expect(args['base_version'], v0);
    expect(args['edits'], [
      {
        'range': [19, 19],
        'text': 'xyz',
      },
    ]);
    expect(args['edit_id'], isA<String>());
    // The request has the fixture's shape (docs/link-protocol.md).
    final req = jsonDecode(
      File('${fixtures.path}/req_buffer_edit.json').readAsStringSync(),
    ) as Map<String, Object?>;
    expect(args.keys.toSet(), (req['args']! as Map).keys.toSet());
    await tester.pumpAndSettle();
    // Its own event changed nothing more.
    var s = bufferOf(tester, 'a.rs');
    expect(s.version, v0 + 1);
    expect(s.text!.text, 'fn a() {}\nfn b() {}xyz\n');
    expect(s.unsaved, isTrue);

    // A backspace and a letter: the next request is made against the
    // version the first one made.
    await ime.backspace();
    await ime.type('Z');
    await tester.pump(const Duration(milliseconds: 200));
    await tester.pumpAndSettle();
    final second = desk.link.sent('buffer.edit').last.args! as Map;
    expect(second['base_version'], v0 + 1);
    s = bufferOf(tester, 'a.rs');
    expect(s.text!.text, 'fn a() {}\nfn b() {}xyZ\n');
    expect(s.version, v0 + 2);
    expect(desk.link.sent('buffer.edit'), hasLength(2));
  });

  testWidgets('unacked_edits_survive_incoming_change', (tester) async {
    final server = EditServer('a.rs')..manual = true;
    final gate = server.gate = Completer<void>();
    final desk = deskWith('a.rs', 'line one\nline two\n', server: server);
    final ime = await openEditing(tester, desk, 'a.rs', line: 1);
    await ime.type('X');
    await tester.pump(const Duration(milliseconds: 200));
    final sent = desk.link.sent('buffer.edit');
    expect(sent, hasLength(1));
    final id = (sent.single.args! as Map)['edit_id'];
    expect((sent.single.args! as Map)['edits'], [
      {
        'range': [9, 9],
        'text': 'X',
      },
    ]);
    // The computer types at the top before the phone's edit gets there.
    final topic = desk.link.topic(bufferTopic('a.rs'));
    topic.event({
      'version': v0 + 1,
      'edits': [
        {
          'range': [0, 0],
          'text': '// top\n',
        },
      ],
    });
    await tester.pump();
    var s = bufferOf(tester, 'a.rs');
    expect(s.text!.text, '// top\nline one\nXline two\n');
    expect(s.version, v0 + 1);
    // Typing goes on meanwhile: kept, and sent after the first is in.
    await ime.type('Y');
    await tester.pump(const Duration(milliseconds: 200));
    expect(desk.link.sent('buffer.edit'), hasLength(1));
    expect(
      bufferOf(tester, 'a.rs').text!.text,
      '// top\nline one\nXYline two\n',
    );
    // The phone's edit, rebased by the computer past the new line.
    topic.event({
      'version': v0 + 2,
      'edits': [
        {
          'range': [16, 16],
          'text': 'X',
        },
      ],
      'edit_id': id,
    });
    gate.complete();
    await tester.pump();
    await tester.pump();
    s = bufferOf(tester, 'a.rs');
    expect(s.text!.text, '// top\nline one\nXYline two\n');
    expect(s.version, v0 + 2);
    final next = desk.link.sent('buffer.edit');
    expect(next, hasLength(2));
    final a2 = next.last.args! as Map;
    expect(a2['base_version'], v0 + 2);
    expect(a2['edits'], [
      {
        'range': [17, 17],
        'text': 'Y',
      },
    ]);
    // Another edit from the computer after the phone's: applied as is.
    topic.event({
      'version': v0 + 3,
      'edits': [
        {
          'range': [0, 2],
          'text': '#',
        },
      ],
    });
    topic.event({
      'version': v0 + 4,
      'edits': [
        {
          'range': [16, 16],
          'text': 'Y',
        },
      ],
      'edit_id': a2['edit_id'],
    });
    await tester.pumpAndSettle();
    s = bufferOf(tester, 'a.rs');
    expect(s.version, v0 + 4);
    // The second edit was sent against v0 + 2, so the computer moved it
    // past its own; the phone's guess and the computer's agree.
    expect(s.text!.text, '# top\nline one\nXYline two\n');
  });

  testWidgets('conflict_resyncs_keeps_undo', (tester) async {
    final desk = deskWith(
      'a.rs',
      'abc\n',
      setup: (link) => link.on(
        'buffer.edit',
        (_) => throw const LinkError(LinkErrorKind.failed, 'conflict'),
      ),
    );
    final ime = await openEditing(tester, desk, 'a.rs', col: 1);
    final topic = desk.link.topic(bufferTopic('a.rs'));
    // The computer changed the same place meanwhile.
    topic.snapshotOnSubscribe(bufferSnap('xyz\n', version: v0 + 5));
    await ime.type('!');
    expect(bufferOf(tester, 'a.rs').text!.text, 'a!bc\n');
    await tester.pump(const Duration(milliseconds: 200));
    await tester.pumpAndSettle();
    expect(desk.link.sent('buffer.edit'), hasLength(1));
    // Subscribed again: the computer's text, with a note.
    expect(topic.subscribes, hasLength(2));
    var s = bufferOf(tester, 'a.rs');
    expect(s.text!.text, 'xyz\n');
    expect(s.version, v0 + 5);
    expect(find.byKey(FilesKeys.note), findsOneWidget);
    // Undo brings the phone's text back, sent as an edit of the new text.
    desk.link.on('buffer.edit', (args) {
      final a = args! as Map;
      topic.event({
        'version': v0 + 6,
        'edits': a['edits'],
        'edit_id': a['edit_id'],
      });
      return {'version': v0 + 6};
    });
    await tester.tap(find.byKey(FilesKeys.key('undo')));
    await tester.pump();
    expect(bufferOf(tester, 'a.rs').text!.text, 'a!bc\n');
    await tester.pump(const Duration(milliseconds: 200));
    await tester.pumpAndSettle();
    final a = desk.link.sent('buffer.edit').last.args! as Map;
    expect(a['base_version'], v0 + 5);
    s = bufferOf(tester, 'a.rs');
    expect(s.text!.text, 'a!bc\n');
    expect(s.version, v0 + 6);
    // And redo takes the computer's text again.
    await tester.tap(find.byKey(FilesKeys.key('redo')));
    await tester.pump();
    expect(bufferOf(tester, 'a.rs').text!.text, 'xyz\n');
    await tester.pump(const Duration(milliseconds: 200));
    await tester.pumpAndSettle();
  });

  testWidgets('conflict_twice_gives_up_to_undo', (tester) async {
    final desk = deskWith(
      'a.rs',
      'abc\n',
      setup: (link) => link.on(
        'buffer.edit',
        (_) => throw const LinkError(LinkErrorKind.failed, 'conflict'),
      ),
    );
    final ime = await openEditing(tester, desk, 'a.rs', col: 3);
    final topic = desk.link.topic(bufferTopic('a.rs'));
    // Next to the phone's edit, not over it: rebased once, then the
    // computer refuses again and the phone stops trying.
    topic.snapshotOnSubscribe(bufferSnap('abd\n', version: v0 + 5));
    await ime.type('!');
    await tester.pump(const Duration(milliseconds: 200));
    await tester.pumpAndSettle();
    expect(desk.link.sent('buffer.edit'), hasLength(2));
    final s = bufferOf(tester, 'a.rs');
    expect(s.text!.text, 'abd\n');
    expect(s.canUndo, isTrue);
    expect(find.byKey(FilesKeys.note), findsOneWidget);
  });

  testWidgets('edits_out_survive_a_dropped_subscription', (tester) async {
    final server = EditServer('a.rs')
      ..manual = true
      ..gate = Completer<void>();
    final desk = deskWith('a.rs', 'abc\n', server: server);
    final ime = await openEditing(tester, desk, 'a.rs', col: 3);
    await ime.type('1');
    await tester.pump(const Duration(milliseconds: 200));
    expect(desk.link.sent('buffer.edit'), hasLength(1));
    final topic = desk.link.topic(bufferTopic('a.rs'));
    // The subscription drops before the edit's event; the computer never
    // got it: sent again against the fresh text.
    topic.snapshotOnSubscribe(bufferSnap('abc\n', version: v0 + 3));
    topic.lose();
    await tester.pump(const Duration(seconds: 3));
    await tester.pump();
    var sent = desk.link.sent('buffer.edit');
    expect(sent, hasLength(2));
    final a2 = sent.last.args! as Map;
    expect(a2['base_version'], v0 + 3);
    expect(a2['edit_id'], isNot((sent.first.args! as Map)['edit_id']));
    expect(bufferOf(tester, 'a.rs').text!.text, 'abc1\n');
    // Dropped again, and this time it got in: not sent a third time.
    topic.snapshotOnSubscribe(bufferSnap('abc1\n', version: v0 + 4));
    topic.lose();
    await tester.pump(const Duration(seconds: 3));
    await tester.pump();
    sent = desk.link.sent('buffer.edit');
    expect(sent, hasLength(2));
    final s = bufferOf(tester, 'a.rs');
    expect(s.text!.text, 'abc1\n');
    expect(s.version, v0 + 4);
    // Typing goes on from there.
    await ime.type('2');
    await tester.pump(const Duration(milliseconds: 200));
    expect(
      (desk.link.sent('buffer.edit').last.args! as Map)['base_version'],
      v0 + 4,
    );
  });

  testWidgets('save_and_disk_conflict_sheet', (tester) async {
    final server = EditServer('a.rs');
    final saves = <Map<Object?, Object?>>[];
    final desk = deskWith(
      'a.rs',
      'hello\n',
      server: server,
      setup: (link) => link.on('buffer.save', (args) {
        final a = args! as Map;
        saves.add(a);
        if (a['force'] != true && saves.length == 1) {
          return {'saved': false, 'conflict': 'disk'};
        }
        return {'saved': true, 'version': a['version']};
      }),
    );
    final ime = await openEditing(tester, desk, 'a.rs', col: 5);
    await ime.type('!');
    // Saving straight away sends the edit first, then saves its version.
    await tester.tap(find.byKey(FilesKeys.save));
    await tester.pumpAndSettle();
    expect(desk.link.sent('buffer.edit'), hasLength(1));
    expect(saves.first, {'root': root, 'path': 'a.rs', 'version': v0 + 1});
    // The disk changed under it: a sheet asks.
    expect(find.byKey(FilesKeys.saveSheet), findsOneWidget);
    expect(find.text('KEEP MINE'), findsOneWidget);
    expect(find.text('RELOAD'), findsOneWidget);
    await tester.tap(find.text('KEEP MINE'));
    await tester.pumpAndSettle();
    expect(saves.last, {
      'root': root,
      'path': 'a.rs',
      'version': v0 + 1,
      'force': true,
    });
    expect(find.byKey(FilesKeys.saveSheet), findsNothing);
    expect(bufferOf(tester, 'a.rs').unsaved, isFalse);

    // Again, and this time reload: the computer throws the edits away
    // and takes its disk's text (buffer.revert), as one whole-text event.
    saves.clear();
    ctrlOf(tester, 'a.rs').edit(const EditorSelection((0, 6), (0, 6)), '?');
    final topic = desk.link.topic(bufferTopic('a.rs'));
    final reverts = <Map<Object?, Object?>>[];
    desk.link.on('buffer.revert', (args) {
      final a = args! as Map;
      reverts.add(a);
      topic.event({
        'version': v0 + 3,
        'edits': [
          {
            'range': [0, 8],
            'text': 'from disk\n',
          },
        ],
      });
      return {'version': v0 + 3};
    });
    await tester.tap(find.byKey(FilesKeys.save));
    await tester.pumpAndSettle();
    expect(find.byKey(FilesKeys.saveSheet), findsOneWidget);
    await tester.tap(find.text('RELOAD'));
    await tester.pumpAndSettle();
    expect(find.byKey(FilesKeys.saveSheet), findsNothing);
    expect(reverts, [
      {'root': root, 'path': 'a.rs', 'version': v0 + 2},
    ]);
    // The request has the fixture's shape (docs/link-protocol.md).
    final req = jsonDecode(
      File('${fixtures.path}/req_buffer_revert.json').readAsStringSync(),
    ) as Map<String, Object?>;
    expect(reverts.single.keys.toSet(), (req['args']! as Map).keys.toSet());
    expect(topic.subscribes, hasLength(1));
    var s = bufferOf(tester, 'a.rs');
    expect(s.text!.text, 'from disk\n');
    expect(s.version, v0 + 3);
    expect(s.unsaved, isFalse);
    expect(saves, hasLength(1));
    // The text from before is one undo away (sent as an edit again).
    ctrlOf(tester, 'a.rs').undo();
    await tester.pump();
    expect(bufferOf(tester, 'a.rs').text!.text, 'hello!?\n');
    await tester.pump(const Duration(milliseconds: 200));
    await tester.pumpAndSettle();
    s = bufferOf(tester, 'a.rs');
    expect(s.text!.text, 'hello!?\n');
    expect(s.unsaved, isTrue);
    expect(
      (desk.link.sent('buffer.edit').last.args! as Map)['base_version'],
      v0 + 3,
    );
  });

  testWidgets('typing_waits_during_reload', (tester) async {
    final answer = Completer<void>();
    final desk = deskWith('a.rs', 'hello\n', server: EditServer('a.rs'));
    final topic = desk.link.topic(bufferTopic('a.rs'));
    desk.link.on('buffer.revert', (_) async {
      await answer.future;
      return {'version': v0 + 2};
    });
    final ime = await openEditing(tester, desk, 'a.rs', col: 5);
    await ime.type('!');
    await tester.pump(const Duration(milliseconds: 200));
    await tester.pumpAndSettle();
    final ctrl = ctrlOf(tester, 'a.rs');
    unawaited(ctrl.reload());
    await tester.pump();
    // Asked, not answered: typing waits.
    ctrl.edit(const EditorSelection((0, 0), (0, 0)), 'X');
    expect(bufferOf(tester, 'a.rs').text!.text, 'hello!\n');
    answer.complete();
    await tester.pump();
    // Answered, the text not in yet: still waits.
    ctrl.edit(const EditorSelection((0, 0), (0, 0)), 'X');
    ctrl.undo();
    expect(bufferOf(tester, 'a.rs').text!.text, 'hello!\n');
    topic.event({
      'version': v0 + 2,
      'edits': [
        {
          'range': [0, 7],
          'text': 'hello\n',
        },
      ],
    });
    await tester.pumpAndSettle();
    var s = bufferOf(tester, 'a.rs');
    expect(s.text!.text, 'hello\n');
    expect(s.unsaved, isFalse);
    expect(desk.link.sent('buffer.edit'), hasLength(1));
    // In: typing works again.
    ctrl.edit(const EditorSelection((0, 0), (0, 0)), 'X');
    s = bufferOf(tester, 'a.rs');
    expect(s.text!.text, 'Xhello\n');
    expect(s.unsaved, isTrue);
    await tester.pump(const Duration(milliseconds: 200));
    await tester.pumpAndSettle();
  });

  testWidgets('lost_echo_then_desktop_types_same_line_keeps_both', (
    tester,
  ) async {
    // A long line: line-wise, "not in" would explain the fresh text with
    // one byte less change than "in".
    final long = 'a' * 200;
    final text = '$long\nend\n';
    final server = EditServer('a.rs')
      ..manual = true
      ..gate = Completer<void>();
    final desk = deskWith('a.rs', text, server: server);
    final ime = await openEditing(tester, desk, 'a.rs', col: 10);
    await ime.type('x');
    await tester.pump(const Duration(milliseconds: 200));
    expect(desk.link.sent('buffer.edit'), hasLength(1));
    // The edit got in but its echo was lost with the link; then the
    // computer typed on the same line.
    final mine = text.replaceRange(10, 10, 'x');
    final theirs = mine.replaceRange(150, 150, 'yz');
    final topic = desk.link.topic(bufferTopic('a.rs'));
    topic.snapshotOnSubscribe(bufferSnap(theirs, version: v0 + 2));
    topic.lose();
    await tester.pump(const Duration(seconds: 3));
    await tester.pumpAndSettle();
    final s = bufferOf(tester, 'a.rs');
    expect(s.text!.text, theirs);
    expect(s.note, isNull);
    expect(s.version, v0 + 2);
    // Not sent again (it's in), and undo takes back only the phone's x.
    expect(desk.link.sent('buffer.edit'), hasLength(1));
    ctrlOf(tester, 'a.rs').undo();
    await tester.pump(const Duration(milliseconds: 200));
    await tester.pumpAndSettle();
    expect(
      bufferOf(tester, 'a.rs').text!.text,
      theirs.replaceRange(10, 11, ''),
    );
  });

  testWidgets('reload_without_revert_rereads', (tester) async {
    final desk = deskWith(
      'a.rs',
      'hello\n',
      server: EditServer('a.rs'),
      setup: (link) {
        link.hostInfo = const HostInfo(
          name: 'studio',
          appVersion: '0.9.0',
          features: ['chat', 'files', 'buffer', 'buffer_edit'],
        );
        link.on('buffer.save', (_) => {'saved': false, 'conflict': 'disk'});
      },
    );
    final ime = await openEditing(tester, desk, 'a.rs', col: 5);
    await ime.type('!');
    final topic = desk.link.topic(bufferTopic('a.rs'));
    topic.snapshotOnSubscribe(bufferSnap('hello!\n', version: v0 + 1));
    await tester.tap(find.byKey(FilesKeys.save));
    await tester.pumpAndSettle();
    await tester.tap(find.text('RELOAD'));
    await tester.pumpAndSettle();
    // An older computer: no revert; its text again, edits still unsaved.
    expect(desk.link.sent('buffer.revert'), isEmpty);
    expect(topic.subscribes, hasLength(2));
    expect(find.textContaining('still unsaved there'), findsOneWidget);
  });

  testWidgets('offline_edit_survives_far_desktop_edit', (tester) async {
    final lines = [for (var i = 0; i < 30; i++) 'line $i\n'].join();
    var snap = bufferSnap(lines, version: v0);
    final desk = deskWith(
      'a.rs',
      lines,
      server: EditServer('a.rs', version: v0 + 5),
      setup: (link) =>
          link.topic(bufferTopic('a.rs')).snapshotOnSubscribe(snap),
    );
    final ime = await openEditing(tester, desk, 'a.rs', line: 20);
    // The computer drops off; the phone edits line 20 meanwhile.
    desk.link.connected = false;
    desk.link.topic(bufferTopic('a.rs')).lose();
    await tester.pump();
    await ime.type('X');
    await tester.pump(const Duration(seconds: 3));
    expect(bufferOf(tester, 'a.rs').offline, isTrue);
    expect(bufferOf(tester, 'a.rs').unsent, isTrue);
    expect(find.byKey(FilesKeys.notSent), findsOneWidget);
    expect(find.text('NOT SENT'), findsOneWidget);
    // The computer's line 1 changed while it was away.
    final theirs = lines.replaceFirst('line 1\n', 'LINE ONE\n');
    snap = bufferSnap(theirs, version: v0 + 5);
    desk.link.topic(bufferTopic('a.rs')).snapshotOnSubscribe(snap);
    // The link comes back.
    desk.link.connected = true;
    await tester.pump(const Duration(seconds: 3));
    await tester.pumpAndSettle();
    // Both: the computer's change kept, the phone's moved past it and
    // sent against the fresh text.
    final want = theirs.replaceFirst('line 20\n', 'Xline 20\n');
    final last = desk.link.sent('buffer.edit').last.args! as Map;
    expect(last['base_version'], v0 + 5);
    final at = utf8Length(theirs, theirs.indexOf('line 20'));
    expect(last['edits'], [
      {
        'range': [at, at],
        'text': 'X',
      },
    ]);
    final s = bufferOf(tester, 'a.rs');
    expect(s.text!.text, want);
    expect(s.version, v0 + 6);
    expect(s.unsent, isFalse);
    expect(s.note, isNull);
    expect(find.byKey(FilesKeys.notSent), findsNothing);
  });

  testWidgets('conflict_far_from_edit_rebases_not_undo', (tester) async {
    final lines = [for (var i = 0; i < 30; i++) 'line $i\n'].join();
    final theirs = lines.replaceFirst('line 2\n', 'line two\n');
    var refuse = true;
    final desk = deskWith(
      'a.rs',
      lines,
      setup: (link) {
        link.on('buffer.edit', (args) {
          // The first try: the computer's coarse record of its own
          // typing overlapped it.
          if (refuse) {
            refuse = false;
            throw const LinkError(LinkErrorKind.failed, 'conflict');
          }
          final a = args! as Map;
          link.topic(bufferTopic('a.rs')).event({
            'version': v0 + 8,
            'edits': a['edits'],
            'edit_id': a['edit_id'],
          });
          return {'version': v0 + 8};
        });
      },
    );
    final ime = await openEditing(tester, desk, 'a.rs', line: 25);
    desk.link
        .topic(bufferTopic('a.rs'))
        .snapshotOnSubscribe(bufferSnap(theirs, version: v0 + 7));
    await ime.type('Y');
    await tester.pump(const Duration(milliseconds: 200));
    await tester.pumpAndSettle();
    final sent = desk.link.sent('buffer.edit');
    expect(sent, hasLength(2));
    expect((sent.last.args! as Map)['base_version'], v0 + 7);
    final s = bufferOf(tester, 'a.rs');
    expect(s.text!.text, theirs.replaceFirst('line 25', 'Yline 25'));
    expect(s.note, isNull);
    expect(s.version, v0 + 8);
  });

  testWidgets('unsent_edits_survive_app_kill', (tester) async {
    final store = MemoryUnsentStore();
    final lines = [for (var i = 0; i < 10; i++) 'line $i\n'].join();
    var text = lines;
    final desk = FilesDesk(
      setup: (link) {
        link
            .topic(bufferTopic('a.rs'))
            .snapshotOnSubscribe(bufferSnap(text, version: v0 + 2));
        link.on('buffer.spans', (a) => spansFor(a, v0 + 2));
        EditServer('a.rs', version: v0 + 2).install(link);
      },
    );
    usePhone(tester);
    await tester.pumpWidget(shellApp(desk.api, unsent: store));
    await tester.pumpAndSettle();
    final shell = container(tester).read(shellProvider.notifier);
    shell.openProject('d1', root);
    await tester.pumpAndSettle();
    shell.openFile('a.rs');
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(FilesKeys.editToggle));
    await tester.pumpAndSettle();
    await tapAt(tester, 6, 0);
    desk.link.connected = false;
    await Ime(tester).type('Z');
    await tester.pump(const Duration(milliseconds: 200));
    await tester.pump();
    // Kept on the phone in a moment.
    await tester.pump(BufferController.keepAfter);
    expect(store.values, hasLength(1));
    // The app is killed; the computer's first line changed meanwhile.
    await tester.pumpWidget(const SizedBox());
    await tester.pumpAndSettle();
    text = lines.replaceFirst('line 0', 'line zero');
    await tester.pumpWidget(shellApp(desk.api, unsent: store));
    await tester.pumpAndSettle();
    final shell2 = container(tester).read(shellProvider.notifier);
    shell2.openProject('d1', root);
    await tester.pumpAndSettle();
    shell2.openFile('a.rs');
    await tester.pump(const Duration(milliseconds: 200));
    await tester.pumpAndSettle();
    // Back, moved past the computer's change, and sent.
    final link = desk.link;
    final sent = link.sent('buffer.edit');
    expect(sent, hasLength(1));
    final at = utf8Length(text, text.indexOf('line 6'));
    expect((sent.single.args! as Map)['edits'], [
      {
        'range': [at, at],
        'text': 'Z',
      },
    ]);
    final s = bufferOf(tester, 'a.rs');
    expect(s.text!.text, text.replaceFirst('line 6', 'Zline 6'));
    expect(s.unsaved, isTrue);
    expect(s.unsent, isFalse);
    expect(find.textContaining('when sai-rs closed'), findsOneWidget);
    // In now: nothing left to keep.
    await tester.pump(BufferController.keepAfter);
    expect(store.values, isEmpty);
  });

  testWidgets('restored_clash_stays_kept_until_undo_is_used', (tester) async {
    final store = MemoryUnsentStore();
    final lines = [for (var i = 0; i < 10; i++) 'line $i\n'].join();
    var text = lines;
    var version = v0 + 2;
    final desk = FilesDesk(
      setup: (link) {
        link
            .topic(bufferTopic('a.rs'))
            .snapshotOnSubscribe(bufferSnap(text, version: version));
        link.on('buffer.spans', (a) => spansFor(a, version));
        EditServer('a.rs', version: v0 + 2).install(link);
      },
    );
    Future<void> launch() async {
      await tester.pumpWidget(shellApp(desk.api, unsent: store));
      await tester.pumpAndSettle();
      final shell = container(tester).read(shellProvider.notifier);
      shell.openProject('d1', root);
      await tester.pumpAndSettle();
      shell.openFile('a.rs');
      await tester.pump(const Duration(milliseconds: 200));
      await tester.pumpAndSettle();
    }

    Future<void> kill() async {
      await tester.pumpWidget(const SizedBox());
      await tester.pumpAndSettle();
    }

    usePhone(tester);
    await launch();
    await tester.tap(find.byKey(FilesKeys.editToggle));
    await tester.pumpAndSettle();
    await tapAt(tester, 6, 2);
    desk.link.connected = false;
    await Ime(tester).type('Z');
    await tester.pump(const Duration(milliseconds: 200));
    await tester.pump(BufferController.keepAfter);
    expect(store.values, hasLength(1));
    await kill();
    // The computer changed the same words meanwhile: a clash.
    text = lines.replaceFirst('line 6', 'LINE SIX');
    version = v0 + 3;
    desk.link.connected = true;
    await launch();
    expect(bufferOf(tester, 'a.rs').text!.text, text);
    expect(find.textContaining('clash with'), findsOneWidget);
    await tester.pump(BufferController.keepAfter);
    // Still kept (as the clash), so another kill doesn't lose it.
    expect(store.values.keys.single, endsWith('\nclash'));
    await kill();
    await launch();
    expect(bufferOf(tester, 'a.rs').text!.text, text);
    expect(bufferOf(tester, 'a.rs').canUndo, isTrue);
    expect(find.textContaining('clash with'), findsOneWidget);
    expect(store.values, hasLength(1));
    // Undo brings them back: sent, and not kept any more once in.
    ctrlOf(tester, 'a.rs').undo();
    expect(
      bufferOf(tester, 'a.rs').text!.text,
      lines.replaceFirst('line 6', 'liZne 6'),
    );
    await tester.pump(const Duration(milliseconds: 200));
    await tester.pumpAndSettle();
    await tester.pump(BufferController.keepAfter);
    expect(desk.link.sent('buffer.edit'), isNotEmpty);
    expect(store.values, isEmpty);
  });

  testWidgets('inbox_notes_unsent_edits_and_opens_the_file', (tester) async {
    final store = MemoryUnsentStore();
    const text = 'abc\n';
    final desk = deskWith('a.rs', text, server: EditServer('a.rs'));
    await store.write('d1', 'd1\n$root\na.rs', root, 'a.rs', {
      'base': text,
      'first_sent': false,
      'batches': [
        [
          {
            'range': [3, 3],
            'text': '!',
          },
        ],
      ],
    });
    usePhone(tester);
    await tester.pumpWidget(shellApp(desk.api, unsent: store));
    await tester.pumpAndSettle();
    expect(find.text('Unsent edits in a.rs'), findsOneWidget);
    await tester.tap(find.text('Unsent edits in a.rs'));
    await tester.pump(const Duration(milliseconds: 200));
    await tester.pumpAndSettle();
    expect(container(tester).read(shellProvider).file, 'a.rs');
    expect(bufferOf(tester, 'a.rs').text!.text, 'abc!\n');
    await tester.pump(BufferController.keepAfter);
    expect(store.values, isEmpty);
  });

  testWidgets('big_snapshot_is_diffed_off_the_ui_isolate', (tester) async {
    final gate = Completer<void>();
    final runner = BufferController.diffRunner;
    var diffs = 0;
    BufferController.diffRunner = (from, to) async {
      diffs++;
      await gate.future;
      return [for (final f in from) diffEdits(f, to)];
    };
    addTearDown(() => BufferController.diffRunner = runner);
    final lines = [for (var i = 0; i < 4000; i++) 'line $i of a long file\n']
        .join();
    expect(lines.length, greaterThan(BufferController.bigDiff));
    final server = EditServer('a.rs', version: v0 + 5)
      ..manual = true
      ..gate = Completer<void>();
    final desk = deskWith('a.rs', lines, server: server);
    final ime = await openEditing(tester, desk, 'a.rs', line: 30);
    desk.link.connected = false;
    desk.link.topic(bufferTopic('a.rs')).lose();
    await tester.pump();
    await ime.type('X');
    await tester.pump(const Duration(seconds: 3));
    final before = desk.link.sent('buffer.edit').length;
    final theirs = lines.replaceFirst('line 1 of', 'LINE ONE of');
    desk.link
        .topic(bufferTopic('a.rs'))
        .snapshotOnSubscribe(bufferSnap(theirs, version: v0 + 5));
    desk.link.connected = true;
    await tester.pump(const Duration(seconds: 3));
    await tester.pump();
    expect(diffs, 1);
    // While it's worked out: an event waits, nothing is sent.
    desk.link.topic(bufferTopic('a.rs')).event({
      'version': v0 + 6,
      'edits': [
        {
          'range': [0, 0],
          'text': 'Q',
        },
      ],
    });
    await tester.pump();
    expect(desk.link.sent('buffer.edit'), hasLength(before));
    gate.complete();
    await tester.pump();
    await tester.pump();
    final want = 'Q${theirs.replaceFirst('line 30 of', 'Xline 30 of')}';
    final s = bufferOf(tester, 'a.rs');
    expect(s.text!.text, want);
    expect(s.version, v0 + 6);
    final sent = desk.link.sent('buffer.edit');
    expect(sent, hasLength(before + 1));
    final a = sent.last.args! as Map;
    expect(a['base_version'], v0 + 5);
    final at = utf8Length(theirs, theirs.indexOf('line 30 of'));
    expect(a['edits'], [
      {
        'range': [at, at],
        'text': 'X',
      },
    ]);
  });

  testWidgets('stale_store_with_two_batches_in_restores_once', (tester) async {
    // The app went before the store caught up: it says the first batch
    // was sent and the second not, but both got in.
    final store = MemoryUnsentStore();
    const base = 'abc\n';
    final desk = deskWith('a.rs', 'abc12\n', server: EditServer('a.rs'));
    await store.write('d1', 'd1\n$root\na.rs', root, 'a.rs', {
      'base': base,
      'first_sent': true,
      'batches': [
        [
          {
            'range': [3, 3],
            'text': '1',
          },
        ],
        [
          {
            'range': [4, 4],
            'text': '2',
          },
        ],
      ],
    });
    usePhone(tester);
    await tester.pumpWidget(shellApp(desk.api, unsent: store));
    await tester.pumpAndSettle();
    final shell = container(tester).read(shellProvider.notifier);
    shell.openProject('d1', root);
    await tester.pumpAndSettle();
    shell.openFile('a.rs');
    await tester.pump(const Duration(milliseconds: 200));
    await tester.pumpAndSettle();
    expect(bufferOf(tester, 'a.rs').text!.text, 'abc12\n');
    expect(desk.link.sent('buffer.edit'), isEmpty);
    await tester.pump(BufferController.keepAfter);
    expect(store.values, isEmpty);
  });

  testWidgets('in_the_background_the_store_follows_each_echo', (tester) async {
    final server = EditServer('a.rs')..gate = Completer<void>();
    final desk = deskWith('a.rs', 'abc\n', server: server);
    final ime = await openEditing(tester, desk, 'a.rs', col: 3);
    final store =
        container(tester).read(unsentStoreProvider) as MemoryUnsentStore;
    await ime.type('1');
    await tester.pump(const Duration(milliseconds: 200));
    expect(desk.link.sent('buffer.edit'), hasLength(1));
    await ime.type('2');
    // To the background: the first batch out, the second waiting; kept.
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    await tester.pump();
    expect(store.values, hasLength(1));
    // Both get in before a debounce could fire: kept (as nothing) at once.
    server.gate!.complete();
    await tester.pump();
    await tester.pump();
    await tester.pump();
    expect(desk.link.sent('buffer.edit'), hasLength(2));
    expect(bufferOf(tester, 'a.rs').unsent, isFalse);
    expect(store.values, isEmpty);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pumpAndSettle();
  });

  testWidgets('going_to_background_sends_at_once', (tester) async {
    final desk = deskWith('a.rs', 'abc\n', server: EditServer('a.rs'));
    final ime = await openEditing(tester, desk, 'a.rs', col: 3);
    await ime.type('!');
    expect(desk.link.sent('buffer.edit'), isEmpty);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    await tester.pump();
    expect(desk.link.sent('buffer.edit'), hasLength(1));
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pumpAndSettle();
  });

  testWidgets('late_error_of_an_old_send_is_ignored', (tester) async {
    final first = Completer<void>();
    final second = Completer<void>();
    var calls = 0;
    final ids = <Object?>[];
    final desk = deskWith(
      'a.rs',
      'abc\n',
      setup: (link) => link.on('buffer.edit', (args) async {
        ids.add((args! as Map)['edit_id']);
        if (++calls == 1) {
          await first.future;
          throw const LinkError(LinkErrorKind.timeout, 'no answer');
        }
        await second.future;
        link.topic(bufferTopic('a.rs')).event({
          'version': v0 + 4,
          'edits': (args as Map)['edits'],
          'edit_id': args['edit_id'],
        });
        return {'version': v0 + 4};
      }),
    );
    final ime = await openEditing(tester, desk, 'a.rs', col: 3);
    await ime.type('1');
    await tester.pump(const Duration(milliseconds: 200));
    // Dropped before the answer; the fresh text lacks it: sent again.
    final topic = desk.link.topic(bufferTopic('a.rs'));
    topic.snapshotOnSubscribe(bufferSnap('abc\n', version: v0 + 3));
    topic.lose();
    await tester.pump(const Duration(seconds: 3));
    await tester.pump();
    expect(calls, 2);
    // The first send's answer comes late, as an error: not this send's.
    first.complete();
    await tester.pump();
    await tester.pump();
    expect(topic.subscribes, hasLength(2));
    // The second's event still counts.
    second.complete();
    await tester.pumpAndSettle();
    final s = bufferOf(tester, 'a.rs');
    expect(s.version, v0 + 4);
    expect(s.text!.text, 'abc1\n');
    expect(s.unsent, isFalse);
  });

  testWidgets('big_edits_split_and_huge_paste_refused', (tester) async {
    final desk = deskWith('a.rs', 'abc\n', server: EditServer('a.rs'));
    await openEditing(tester, desk, 'a.rs', col: 3);
    final ctrl = ctrlOf(tester, 'a.rs');
    // Two 1 MiB edits (2 bytes a char) typed together: over
    // a request's text, so two requests.
    final mib = 'é' * (1 << 19);
    ctrl.edit(const EditorSelection((0, 0), (0, 0)), mib);
    ctrl.edit(const EditorSelection((0, 0), (0, 0)), mib);
    await tester.pump(const Duration(milliseconds: 200));
    await tester.pumpAndSettle();
    final sent = desk.link.sent('buffer.edit');
    expect(sent, hasLength(2));
    for (final r in sent) {
      final edits = (r.args! as Map)['edits'] as List;
      final bytes = edits.fold<int>(
        0,
        (n, e) => n + utf8Length((e as Map)['text'] as String),
      );
      expect(bytes, lessThanOrEqualTo(BufferController.maxEditBytes));
    }
    // A paste over the limit is refused up front, with a word why.
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      SystemChannels.platform,
      (call) async => call.method == 'Clipboard.getData'
          ? {'text': 'y' * (BufferController.maxEditBytes + 1)}
          : null,
    );
    addTearDown(
      () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform,
        null,
      ),
    );
    final before = bufferOf(tester, 'a.rs').text!.text.length;
    await tester.sendKeyDownEvent(LogicalKeyboardKey.metaLeft);
    await tester.sendKeyEvent(LogicalKeyboardKey.keyV);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.metaLeft);
    await tester.pumpAndSettle();
    expect(bufferOf(tester, 'a.rs').text!.text.length, before);
    expect(find.textContaining('Too big to paste'), findsOneWidget);
  });

  testWidgets('stopped_file_says_unsent_edits_are_lost', (tester) async {
    final server = EditServer('a.rs')
      ..manual = true
      ..gate = Completer<void>();
    final desk = deskWith('a.rs', 'abc\n', server: server);
    final ime = await openEditing(tester, desk, 'a.rs', col: 3);
    await ime.type('!');
    await tester.pump(const Duration(milliseconds: 200));
    desk.link.topic(bufferTopic('a.rs')).event({'error': 'outside project'});
    await tester.pumpAndSettle();
    final s = bufferOf(tester, 'a.rs');
    expect(s.text!.text, 'abc!\n');
    expect(s.note, contains('still here to copy'));
    expect(find.textContaining('still here to copy'), findsOneWidget);
  });

  testWidgets('save_failure_shows_reason', (tester) async {
    final desk = deskWith(
      'a.rs',
      'hello\n',
      server: EditServer('a.rs'),
      setup: (link) => link.on(
        'buffer.save',
        (_) => throw const LinkError(LinkErrorKind.failed, 'permission denied'),
      ),
    );
    await openEditing(tester, desk, 'a.rs');
    await tester.tap(find.byKey(FilesKeys.save));
    await tester.pumpAndSettle();
    expect(find.textContaining('permission denied'), findsOneWidget);
  });

  testWidgets('editor_cursor_stays_above_keyboard_short', (tester) async {
    const duo = Size(466, 678);
    useScreen(tester, duo);
    const r = 3.0;
    const pad = FakeViewPadding(right: 59 * r, bottom: 21 * r);
    tester.view.padding = pad;
    tester.view.viewPadding = pad;
    addTearDown(tester.view.resetPadding);
    addTearDown(tester.view.resetViewPadding);
    addTearDown(tester.view.resetViewInsets);
    final desk = deskWith('a.rs', big(200), server: EditServer('a.rs'));
    await tester.pumpWidget(
      shellApp(
        desk.api,
        overrides: [nativeScreenProvider.overrideWith(_DuoScreen.new)],
      ),
    );
    await tester.pumpAndSettle();
    final shell = container(tester).read(shellProvider.notifier);
    shell.openProject('d1', root);
    await tester.pumpAndSettle();
    shell.openFile('a.rs');
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(FilesKeys.editToggle));
    await tester.pumpAndSettle();
    // A line near the foot of the editor.
    final editor = tester.getRect(find.byKey(FilesKeys.editorScroll));
    final lineH = EditorPainter.debugLineHeight;
    final line = ((editor.height - lineH * 2) / lineH).floor();
    await tapAt(tester, line, 4);
    // The keyboard comes up over the lower half.
    tester.view.viewInsets = const FakeViewPadding(bottom: 300 * r);
    await tester.pumpAndSettle();
    const kbTop = 678.0 - 300;
    final row = tester.getRect(find.byKey(FilesKeys.keyRow));
    expect(row.bottom, lessThanOrEqualTo(kbTop));
    expect(row.bottom, greaterThan(kbTop - 8));
    // Off the rail.
    expect(row.right, lessThanOrEqualTo(407));
    expect(row.height, greaterThanOrEqualTo(44));
    // Every key a full target.
    for (final name in FilesKeys.keyNames) {
      final k = find.byKey(FilesKeys.key(name));
      expect(k, findsOneWidget, reason: name);
    }
    final caret = caretRect(tester);
    expect(caret, isNotNull);
    final top = tester.getTopLeft(find.byKey(FilesKeys.editorScroll)).dy;
    expect(caret!.top, greaterThanOrEqualTo(top));
    expect(caret.bottom, lessThanOrEqualTo(row.top));
    expect(bufferOf(tester, 'a.rs').selection!.start, (line, 4));

    // Typing on the last line of the file keeps it in view too.
    final ime = Ime(tester);
    container(tester)
        .read(bufferProvider(keyOf('a.rs')).notifier)
        .select(const EditorSelection((199, 0), (199, 0)));
    await tester.pumpAndSettle();
    await ime.type('\n\n\n');
    await tester.pumpAndSettle();
    final c2 = caretRect(tester)!;
    expect(c2.bottom, lessThanOrEqualTo(row.top));
    expect(c2.top, greaterThanOrEqualTo(top));
    expect(bufferOf(tester, 'a.rs').selection!.start, (202, 0));
  });

  testWidgets('key_row_pairs_and_moves', (tester) async {
    final desk = deskWith('a.rs', 'ab\ncd\n', server: EditServer('a.rs'));
    await openEditing(tester, desk, 'a.rs', col: 1);
    await tester.tap(find.byKey(FilesKeys.key('parens')));
    await tester.pump();
    expect(bufferOf(tester, 'a.rs').text!.line(0), 'a()b');
    expect(bufferOf(tester, 'a.rs').selection!.start, (0, 2));
    await tester.tap(find.byKey(FilesKeys.key('down')));
    await tester.pump();
    expect(bufferOf(tester, 'a.rs').selection!.start, (1, 2));
    await tester.tap(find.byKey(FilesKeys.key('tab')));
    await tester.pump();
    expect(bufferOf(tester, 'a.rs').text!.line(1), 'cd    ');
    await tester.tap(find.byKey(FilesKeys.key('undo')));
    await tester.pump();
    expect(bufferOf(tester, 'a.rs').text!.line(1), 'cd');
    await tester.tap(find.byKey(FilesKeys.key('undo')));
    await tester.pump();
    expect(bufferOf(tester, 'a.rs').text!.line(0), 'ab');
    await tester.pump(const Duration(milliseconds: 200));
    await tester.pumpAndSettle();
  });

  testWidgets('edit_toggle_hidden_without_feature', (tester) async {
    final desk = deskWith(
      'a.rs',
      'fn a() {}\n',
      setup: (link) => link.hostInfo = const HostInfo(
        name: 'studio',
        appVersion: '0.9.0',
        features: ['chat', 'workspaces', 'notify', 'files', 'buffer'],
      ),
    );
    await openFile(tester, desk, 'a.rs');
    expect(bufferOf(tester, 'a.rs').text!.line(0), 'fn a() {}');
    expect(find.byKey(FilesKeys.editToggle), findsNothing);
    expect(find.byKey(FilesKeys.save), findsNothing);
    // Taps don't bring a keyboard up.
    final origin = tester.getTopLeft(find.byKey(FilesKeys.editorScroll));
    await tester.tapAt(origin + const Offset(80, 8));
    await tester.pumpAndSettle();
    expect(tester.testTextInput.isVisible, isFalse);
  });

  testWidgets('read_only_until_pencil', (tester) async {
    final desk = deskWith('a.rs', 'fn a() {}\n', server: EditServer('a.rs'));
    await openFile(tester, desk, 'a.rs');
    expect(find.byKey(FilesKeys.editToggle), findsOneWidget);
    expect(find.byKey(FilesKeys.save), findsOneWidget);
    // Scrolling and tapping a file to read it doesn't start editing.
    await tapAt(tester, 0, 2);
    expect(tester.testTextInput.isVisible, isFalse);
    expect(find.byKey(FilesKeys.keyRow), findsNothing);
    await tester.tap(find.byKey(FilesKeys.editToggle));
    await tester.pumpAndSettle();
    await tapAt(tester, 0, 2);
    expect(tester.testTextInput.isVisible, isTrue);
    expect(find.byKey(FilesKeys.keyRow), findsOneWidget);
    // Off again: the keyboard goes.
    await tester.tap(find.byKey(FilesKeys.editToggle));
    await tester.pumpAndSettle();
    expect(tester.testTextInput.isVisible, isFalse);
    expect(find.byKey(FilesKeys.keyRow), findsNothing);
  });

  testWidgets('cmd_s_saves', (tester) async {
    final saves = <Object?>[];
    final desk = deskWith(
      'a.rs',
      'hello\n',
      server: EditServer('a.rs'),
      setup: (link) => link.on('buffer.save', (args) {
        saves.add(args);
        return {'saved': true, 'version': (args! as Map)['version']};
      }),
    );
    await openFile(tester, desk, 'a.rs');
    await tester.sendKeyDownEvent(LogicalKeyboardKey.metaLeft);
    await tester.sendKeyEvent(LogicalKeyboardKey.keyS);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.metaLeft);
    await tester.pumpAndSettle();
    expect(saves, hasLength(1));
  });
}

/// The caret on screen, from the last paint.
Rect? caretRect(WidgetTester tester) {
  final c = EditorPainter.debugCaret;
  if (c == null) return null;
  return c.shift(tester.getTopLeft(find.byKey(FilesKeys.editorScroll)));
}
