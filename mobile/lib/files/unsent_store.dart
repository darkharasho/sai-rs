/// Edits the phone made to a computer's file that hadn't reached it yet,
/// kept on the phone so they outlive the app being killed: one small JSON
/// file per file edited, in a folder per computer under the app's support
/// directory. On iOS the folder is left out of backups and its files can't
/// be read while the phone is locked (`sai/files`, ios/Runner). Entries
/// older than [UnsentStore.maxAge] are dropped, and a computer's go when
/// it is forgotten.
library;

import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../link/connections.dart';
import '../link/providers.dart';

/// A file with unsent edits kept for it.
@immutable
class UnsentEntry {
  const UnsentEntry(this.root, this.path);

  final String root;
  final String path;

  @override
  bool operator ==(Object other) =>
      other is UnsentEntry && other.root == root && other.path == path;

  @override
  int get hashCode => Object.hash(root, path);
}

abstract class UnsentStore {
  /// How long unsent edits are kept.
  static const maxAge = Duration(days: 14);

  /// Bumped when an entry comes or goes (not when one is rewritten).
  final changes = ValueNotifier<int>(0);

  /// The entry [id] of computer [machine], or null (none, or too old).
  Future<Map<String, Object?>?> read(String machine, String id);

  /// Keep [data] as entry [id] of [machine]: [root] and [path] are the
  /// file's, for [list]. A `base` string identical to the one written
  /// last for [id] isn't encoded again.
  Future<void> write(
    String machine,
    String id,
    String root,
    String path,
    Map<String, Object?> data,
  );

  Future<void> remove(String machine, String id);

  /// The files [machine] has unsent edits kept for (too old ones go).
  Future<List<UnsentEntry>> list(String machine);

  /// Drop everything kept for [machine].
  Future<void> forget(String machine);

  @protected
  void changed() => changes.value++;
}

/// In memory, for tests (share one to fake a relaunch).
class MemoryUnsentStore extends UnsentStore {
  MemoryUnsentStore({DateTime Function()? now}) : now = now ?? DateTime.now;

  DateTime Function() now;

  /// Entries per machine and id: the data, the file, and when written.
  final entries =
      <String, Map<String, (Map<String, Object?>, UnsentEntry, DateTime)>>{};

  /// Every entry's data, whatever its machine.
  Map<String, Map<String, Object?>> get values => {
    for (final m in entries.values)
      for (final e in m.entries) e.key: e.value.$1,
  };

  bool _old(DateTime at) => now().difference(at) > UnsentStore.maxAge;

  @override
  Future<Map<String, Object?>?> read(String machine, String id) async {
    final e = entries[machine]?[id];
    if (e == null) return null;
    if (_old(e.$3)) {
      await remove(machine, id);
      return null;
    }
    return e.$1;
  }

  @override
  Future<void> write(
    String machine,
    String id,
    String root,
    String path,
    Map<String, Object?> data,
  ) async {
    final m = entries.putIfAbsent(machine, () => {});
    final isNew = !m.containsKey(id);
    m[id] = (data, UnsentEntry(root, path), now());
    if (isNew) changed();
  }

  @override
  Future<void> remove(String machine, String id) async {
    final m = entries[machine];
    if (m?.remove(id) != null) changed();
    if (m != null && m.isEmpty) entries.remove(machine);
  }

  @override
  Future<List<UnsentEntry>> list(String machine) async {
    final m = entries[machine];
    if (m == null) return const [];
    for (final id in [...m.keys]) {
      if (_old(m[id]!.$3)) await remove(machine, id);
    }
    return [for (final e in m.values) e.$2];
  }

  @override
  Future<void> forget(String machine) async {
    if (entries.remove(machine) != null) changed();
  }
}

/// `<support dir>/unsent/<hash of machine>/<hash of id>.json`, with a
/// small `.meta` file beside it naming the file (for [list]).
class FileUnsentStore extends UnsentStore {
  FileUnsentStore(this._dir, {this.protect});

  final Future<String> Function() _dir;

  /// Keep the folder out of backups and locked away: false when that
  /// failed (tried again on the next write until it works).
  final Future<bool> Function(String dir)? protect;
  bool _protected = false;
  bool _protectLogged = false;

  /// The `base` last written per id and its JSON encoding.
  final _bases = <String, (String, String)>{};

  /// FNV-1a over [s]'s bytes: a short, stable file name.
  static String _hash(String s) {
    var h = 0xcbf29ce484222325;
    for (final b in utf8.encode(s)) {
      h = (h ^ b) * 0x100000001b3;
    }
    return h.toUnsigned(64).toRadixString(16).padLeft(16, '0');
  }

  Future<String> _root() async => '${await _dir()}/unsent';

  Future<String> _folder(String machine) async =>
      '${await _root()}/${_hash(machine)}';

  Future<String> _stem(String machine, String id) async =>
      '${await _folder(machine)}/${_hash(id)}';

  bool _old(FileStat s) =>
      DateTime.now().difference(s.modified) > UnsentStore.maxAge;

  @override
  Future<Map<String, Object?>?> read(String machine, String id) async {
    try {
      final f = File('${await _stem(machine, id)}.json');
      final stat = await f.stat();
      if (stat.type == FileSystemEntityType.notFound) return null;
      if (_old(stat)) {
        await remove(machine, id);
        return null;
      }
      final j = jsonDecode(await f.readAsString());
      // Two ids in one file name: not ours.
      return j is Map<String, Object?> && j['id'] == id ? j : null;
    } catch (e) {
      debugPrint('sai files: reading unsent edits: $e');
      return null;
    }
  }

  @override
  Future<void> write(
    String machine,
    String id,
    String root,
    String path,
    Map<String, Object?> data,
  ) async {
    try {
      final top = await _root();
      await Directory(top).create(recursive: true);
      if (protect case final p? when !_protected) {
        bool ok;
        try {
          ok = await p(top);
        } catch (e) {
          ok = false;
        }
        _protected = ok;
        if (!ok && !_protectLogged) {
          _protectLogged = true;
          debugPrint("sai files: couldn't protect unsent edits; retrying");
        }
      }
      final stem = await _stem(machine, id);
      final f = File('$stem.json');
      await f.parent.create(recursive: true);
      final meta = File('$stem.meta');
      final isNew = !await meta.exists();
      if (isNew) {
        await meta.writeAsString(jsonEncode({'root': root, 'path': path}));
      }
      final tmp = File('${f.path}.tmp');
      await tmp.writeAsString(_encode(id, data), flush: true);
      await tmp.rename(f.path);
      if (isNew) changed();
    } catch (e) {
      debugPrint('sai files: keeping unsent edits: $e');
    }
  }

  /// [data] as JSON, with the `base` encoding reused when it's the same
  /// string as last time.
  String _encode(String id, Map<String, Object?> data) {
    final base = data['base'];
    final rest = {
      for (final e in data.entries)
        if (e.key != 'base') e.key: e.value,
      'id': id,
    };
    if (base is! String) {
      _bases.remove(id);
      return jsonEncode(rest);
    }
    final cached = _bases[id];
    final String enc;
    if (cached != null && identical(cached.$1, base)) {
      enc = cached.$2;
    } else {
      enc = jsonEncode(base);
      _bases[id] = (base, enc);
    }
    // `rest` has `id`: never empty.
    return '{"base":$enc,${jsonEncode(rest).substring(1)}';
  }

  @override
  Future<void> remove(String machine, String id) async {
    _bases.remove(id);
    try {
      final stem = await _stem(machine, id);
      var gone = false;
      for (final f in [File('$stem.json'), File('$stem.meta')]) {
        if (await f.exists()) {
          await f.delete();
          gone = true;
        }
      }
      if (gone) changed();
    } catch (e) {
      debugPrint('sai files: dropping unsent edits: $e');
    }
  }

  @override
  Future<List<UnsentEntry>> list(String machine) async {
    final out = <UnsentEntry>[];
    try {
      final dir = Directory(await _folder(machine));
      if (!await dir.exists()) return out;
      await for (final e in dir.list()) {
        if (e is! File || !e.path.endsWith('.meta')) continue;
        final stem = e.path.substring(0, e.path.length - '.meta'.length);
        final data = File('$stem.json');
        final stat = await data.stat();
        if (stat.type == FileSystemEntityType.notFound || _old(stat)) {
          for (final f in [data, e]) {
            if (await f.exists()) await f.delete();
          }
          changed();
          continue;
        }
        final j = jsonDecode(await e.readAsString());
        if (j is Map && j['root'] is String && j['path'] is String) {
          out.add(UnsentEntry(j['root'] as String, j['path'] as String));
        }
      }
    } catch (e) {
      debugPrint('sai files: listing unsent edits: $e');
    }
    return out;
  }

  @override
  Future<void> forget(String machine) async {
    _bases.clear();
    try {
      final dir = Directory(await _folder(machine));
      if (await dir.exists()) {
        await dir.delete(recursive: true);
        changed();
      }
    } catch (e) {
      debugPrint('sai files: forgetting unsent edits: $e');
    }
  }
}

/// iOS: keep [dir] out of iCloud and device backups, its files encrypted
/// while the phone is locked. False when that failed; a build without the
/// channel (or not iOS) has nothing to do.
Future<bool> protectUnsentDir(String dir) async {
  if (kIsWeb || !Platform.isIOS) return true;
  try {
    return await const MethodChannel('sai/files')
            .invokeMethod<bool>('protect', {'path': dir}) ??
        false;
  } on MissingPluginException {
    // An older build without the channel.
    return true;
  } on PlatformException {
    return false;
  }
}

final unsentStoreProvider = Provider<UnsentStore>(
  (ref) => FileUnsentStore(
    ref.watch(pairingsDirProvider),
    protect: protectUnsentDir,
  ),
);

/// The files [machine] has unsent edits kept for: read again when they
/// come or go and when the computer's connection changes.
final unsentEntriesProvider = FutureProvider.autoDispose
    .family<List<UnsentEntry>, String>((ref, machine) {
      final store = ref.watch(unsentStoreProvider);
      void again() => ref.invalidateSelf();
      store.changes.addListener(again);
      ref.onDispose(() => store.changes.removeListener(again));
      ref.watch(connectionsProvider.select((c) => c.of(machine)?.state));
      return store.list(machine);
    });
