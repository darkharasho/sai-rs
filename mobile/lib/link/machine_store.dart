import 'dart:convert';

import 'link_api.dart';
import 'secure_kv.dart';

/// This device's identity and its paired computers.
///
/// The identity key is made once and kept in [kv] under [identityKey];
/// Rust gets it with every call and never writes it to a file. The
/// pairings live in `pairings.json` in [dir] (no secrets there).
class MachineStore {
  MachineStore({
    required this.api,
    required this.kv,
    required this.dir,
    required this.name,
  });

  static const identityKey = 'sai.identity';

  final LinkApi api;
  final SecureKv kv;

  /// The app support directory for `pairings.json`.
  final Future<String> Function() dir;

  /// This device's name, as the computer will show it.
  final Future<String> Function() name;

  Future<Device>? _device;

  /// The key and pairings dir, made on first use.
  Future<Device> device() => _device ??= _load().catchError((Object e) {
    _device = null;
    throw e;
  });

  Future<Device> _load() async {
    final saved = await kv.read(identityKey);
    if (saved != null) {
      // A damaged key must never be replaced quietly: that would orphan
      // every pairing. Fail loudly instead.
      final key = base64Decode(saved);
      if (key.length != 32) {
        throw StateError('stored identity key is ${key.length} bytes, not 32');
      }
      return Device(private: key, dir: await dir());
    }
    final fresh = api.newIdentity();
    await kv.write(identityKey, base64Encode(fresh));
    return Device(private: fresh, dir: await dir());
  }

  /// The paired computers.
  Future<List<PairingInfo>> list() async => api.pairings(await device());

  /// Forget [desktopId] here (the computer keeps its entry until its
  /// owner removes it).
  Future<void> forget(String desktopId) async =>
      api.forget(await device(), desktopId);
}
