import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/files/unsent_store.dart';

void main() {
  late Directory tmp;
  setUp(() => tmp = Directory.systemTemp.createTempSync('sai-unsent'));
  tearDown(() => tmp.deleteSync(recursive: true));

  test('file_store_keeps_lists_expires_and_forgets', () async {
    final protected = <String>[];
    // Fails once: tried again on the next write, then not again.
    final store = FileUnsentStore(
      () async => tmp.path,
      protect: (dir) async {
        protected.add(dir);
        return protected.length > 1;
      },
    );
    var changes = 0;
    store.changes.addListener(() => changes++);
    const base = 'fn main() {}\n"quoted"\n';
    await store.write('d1', 'id-a', '/r', 'src/a.rs', {
      'base': base,
      'batches': [],
    });
    await store.write('d1', 'id-a', '/r', 'src/a.rs', {
      'base': base,
      'batches': [1],
    });
    await store.write('d1', 'id-b', '/r', 'b.rs', {'base': 'x'});
    await store.write('d2', 'id-c', '/q', 'c.rs', {'base': 'y'});
    // The whole folder, until it worked; a change per new entry only.
    expect(protected, ['${tmp.path}/unsent', '${tmp.path}/unsent']);
    expect(changes, 3);
    final a = await store.read('d1', 'id-a');
    expect(a?['base'], base);
    expect(a?['batches'], [1]);
    expect(await store.read('d1', 'id-c'), isNull);
    expect((await store.list('d1')).toSet(), {
      const UnsentEntry('/r', 'src/a.rs'),
      const UnsentEntry('/r', 'b.rs'),
    });
    // Valid JSON on disk, the base included.
    final files = Directory('${tmp.path}/unsent')
        .listSync(recursive: true)
        .whereType<File>()
        .where((f) => f.path.endsWith('.json'));
    for (final f in files) {
      expect(jsonDecode(f.readAsStringSync()), isA<Map<String, Object?>>());
    }
    // Over 14 days old: gone.
    final old = DateTime.now().subtract(const Duration(days: 15));
    for (final f in files) {
      if (jsonDecode(f.readAsStringSync())['id'] == 'id-b') {
        f.setLastModifiedSync(old);
      }
    }
    expect(await store.list('d1'), [const UnsentEntry('/r', 'src/a.rs')]);
    expect(await store.read('d1', 'id-b'), isNull);
    // Forgetting a computer drops its folder only.
    await store.forget('d1');
    expect(await store.list('d1'), isEmpty);
    expect(await store.read('d1', 'id-a'), isNull);
    expect(await store.list('d2'), [const UnsentEntry('/q', 'c.rs')]);
    await store.remove('d2', 'id-c');
    expect(await store.list('d2'), isEmpty);
  });

  test('memory_store_expires', () async {
    var now = DateTime(2026, 12, 1);
    final store = MemoryUnsentStore(now: () => now);
    await store.write('d1', 'a', '/r', 'a.rs', {'base': ''});
    now = now.add(const Duration(days: 13));
    expect(await store.list('d1'), hasLength(1));
    now = now.add(const Duration(days: 2));
    expect(await store.read('d1', 'a'), isNull);
    expect(await store.list('d1'), isEmpty);
  });
}
