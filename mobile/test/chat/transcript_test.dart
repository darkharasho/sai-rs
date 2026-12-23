import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/chat/transcript.dart';

/// The protocol's fixtures (`crates/link/fixtures/v1`), from `mobile/`.
final fixtures = Directory('../crates/link/fixtures/v1');

Map<String, Object?> readJson(File f) =>
    jsonDecode(f.readAsStringSync()) as Map<String, Object?>;

List<Object?> itemsJson(Transcript t) => [for (final i in t.items) i.toJson()];

void main() {
  test('transcript_fold_matches_fixtures', () {
    final files =
        Directory('${fixtures.path}/fold')
            .listSync()
            .whereType<File>()
            .where((f) => f.path.endsWith('.json'))
            .toList()
          ..sort((a, b) => a.path.compareTo(b.path));
    expect(files.length, greaterThanOrEqualTo(10));
    for (final f in files) {
      final fx = readJson(f);
      final events = fx['events']! as List<Object?>;
      final trace = fx['working_after']! as List<Object?>;
      final step = Transcript();
      for (var i = 0; i < events.length; i++) {
        step.apply(events[i]);
        expect(step.working, trace[i], reason: '${f.path} working after $i');
      }
      final t = Transcript.fold(events);
      final want = fx['items']! as List<Object?>;
      final have = itemsJson(t);
      expect(have.length, want.length, reason: f.path);
      for (var i = 0; i < want.length; i++) {
        expect(have[i], want[i], reason: '${f.path} item $i');
      }
      expect(t.working, fx['working'], reason: '${f.path} working');
    }
  });

  test('chat_fixtures_parse_and_reencode', () {
    for (final name in ['chat_snapshot.json', 'chat_snapshot_expired.json']) {
      final data = readJson(File('${fixtures.path}/$name'))['data']! as Map;
      final items = data['items']! as List<Object?>;
      final parsed = Item.listFrom(items);
      expect(parsed.length, items.length, reason: name);
      expect([for (final i in parsed) i.toJson()], items, reason: name);
    }
    // The events of chat_events.json fold onto the snapshot's items.
    final snap = ChatSnapshot.from(
      readJson(File('${fixtures.path}/chat_snapshot.json'))['data'],
    )!;
    expect(snap.header.origin, 'Pixel 9');
    expect(snap.header.provider, 'claude');
    final t = Transcript.fromSnapshot(snap.items, working: snap.working);
    expect(t.waitingOnUser, isTrue);
    final batch = ChatBatch.from(
      readJson(File('${fixtures.path}/chat_events.json'))['data'],
    )!;
    expect(batch.queued, ['then run clippy']);
    t.applyAll(batch.events);
    expect(t.working, isFalse);
    // The turn end expired the snapshot's open approval and question.
    expect(
      t.items.whereType<ApprovalItem>().map((a) => a.state),
      everyElement(ApprovalState.expired),
    );
    expect(t.items.whereType<QuestionItem>().single.answers, <String>[]);
  });

  test('unknown_kinds_are_skipped', () {
    expect(
      Item.listFrom([
        {'kind': 'hologram', 'value': 1},
        {'kind': 'user', 'value': 'hi'},
        'garbage',
      ]).map((i) => i.toJson()),
      [
        {'kind': 'user', 'value': 'hi'},
      ],
    );
    final t = Transcript.fold([
      {'kind': 'user', 'text': 'hi'},
      {'kind': 'teleport', 'text': 'x'},
      {'kind': 'text_delta'},
      42,
    ]);
    expect(itemsJson(t), [
      {'kind': 'user', 'value': 'hi'},
    ]);
  });

  test('big_batches_fold_off_the_ui_isolate', () async {
    final events = <Object?>[
      {'kind': 'user', 'text': 'go'},
      for (var i = 0; i < 500; i++) ...[
        {'kind': 'text_delta', 'text': '$i '},
        if (i % 50 == 0)
          {
            'kind': 'tool_start',
            'id': 't$i',
            'name': 'Bash',
            'input': {'command': 'echo $i'},
          },
      ],
      {'kind': 'turn_done'},
    ];
    expect(events.length, greaterThan(Transcript.isolateBatch));
    final sync = Transcript()..applyAll(events);
    final t = await Transcript().applyBatch(events);
    expect(itemsJson(t), itemsJson(sync));
    expect(t.working, sync.working);
  });
}
