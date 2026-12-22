import 'dart:convert';
import 'dart:io';

import 'package:flutter_secure_storage/flutter_secure_storage.dart';

/// Small secrets by key: the identity key lives here.
abstract interface class SecureKv {
  Future<String?> read(String key);
  Future<void> write(String key, String value);
  Future<void> delete(String key);
}

/// In memory, for tests.
class MemorySecureKv implements SecureKv {
  final values = <String, String>{};

  @override
  Future<String?> read(String key) async => values[key];

  @override
  Future<void> write(String key, String value) async => values[key] = value;

  @override
  Future<void> delete(String key) async => values.remove(key);
}

/// The iOS Keychain. `first_unlock_this_device`: readable after the first
/// unlock (so a reconnect in the background works) and never in a backup
/// or on another device.
class KeychainKv implements SecureKv {
  const KeychainKv();

  static const _s = FlutterSecureStorage(
    iOptions: IOSOptions(
      accessibility: KeychainAccessibility.first_unlock_this_device,
    ),
  );

  @override
  Future<String?> read(String key) => _s.read(key: key);

  @override
  Future<void> write(String key, String value) =>
      _s.write(key: key, value: value);

  @override
  Future<void> delete(String key) => _s.delete(key: key);
}

/// A JSON file readable only by this user. Only for the Linux build, which
/// is for development and tests: a headless session has no keyring.
class FileKv implements SecureKv {
  FileKv(this.path);

  final Future<String> Function() path;

  Future<Map<String, dynamic>> _load() async {
    final f = File(await path());
    if (!await f.exists()) return {};
    return jsonDecode(await f.readAsString()) as Map<String, dynamic>;
  }

  Future<void> _save(Map<String, dynamic> m) async {
    final p = await path();
    await File(p).parent.create(recursive: true);
    final tmp = File('$p.tmp');
    // Private before the key goes in.
    await tmp.writeAsString('');
    await Process.run('chmod', ['600', tmp.path]);
    await tmp.writeAsString(jsonEncode(m), flush: true);
    await tmp.rename(p);
  }

  @override
  Future<String?> read(String key) async => (await _load())[key] as String?;

  @override
  Future<void> write(String key, String value) async =>
      _save({...await _load(), key: value});

  @override
  Future<void> delete(String key) async =>
      _save({...await _load()}..remove(key));
}
