/// Edits the phone made to a computer's file that hadn't reached it yet,
/// kept on the phone so they outlive the app being killed: one small JSON
/// file per file edited, in the app's support directory.
library;

import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../link/providers.dart';

abstract interface class UnsentStore {
  Future<Map<String, Object?>?> read(String id);
  Future<void> write(String id, Map<String, Object?> data);
  Future<void> remove(String id);
}

/// In memory, for tests (share one to fake a relaunch).
class MemoryUnsentStore implements UnsentStore {
  final values = <String, Map<String, Object?>>{};

  @override
  Future<Map<String, Object?>?> read(String id) async => values[id];

  @override
  Future<void> write(String id, Map<String, Object?> data) async =>
      values[id] = data;

  @override
  Future<void> remove(String id) async => values.remove(id);
}

/// `<support dir>/unsent/<hash of id>.json`.
class FileUnsentStore implements UnsentStore {
  FileUnsentStore(this._dir);

  final Future<String> Function() _dir;

  Future<File> _file(String id) async {
    // FNV-1a over the id's bytes: a short, stable file name.
    var h = 0xcbf29ce484222325;
    for (final b in utf8.encode(id)) {
      h = (h ^ b) * 0x100000001b3;
    }
    final name = h.toUnsigned(64).toRadixString(16).padLeft(16, '0');
    return File('${await _dir()}/unsent/$name.json');
  }

  @override
  Future<Map<String, Object?>?> read(String id) async {
    try {
      final f = await _file(id);
      if (!await f.exists()) return null;
      final j = jsonDecode(await f.readAsString());
      // Two ids in one file name: not ours.
      return j is Map<String, Object?> && j['id'] == id ? j : null;
    } catch (e) {
      debugPrint('sai files: reading unsent edits: $e');
      return null;
    }
  }

  @override
  Future<void> write(String id, Map<String, Object?> data) async {
    try {
      final f = await _file(id);
      await f.parent.create(recursive: true);
      final tmp = File('${f.path}.tmp');
      await tmp.writeAsString(jsonEncode({...data, 'id': id}), flush: true);
      await tmp.rename(f.path);
    } catch (e) {
      debugPrint('sai files: keeping unsent edits: $e');
    }
  }

  @override
  Future<void> remove(String id) async {
    try {
      final f = await _file(id);
      if (await f.exists()) await f.delete();
    } catch (e) {
      debugPrint('sai files: dropping unsent edits: $e');
    }
  }
}

final unsentStoreProvider = Provider<UnsentStore>(
  (ref) => FileUnsentStore(ref.watch(pairingsDirProvider)),
);
