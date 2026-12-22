import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:path_provider/path_provider.dart';

import 'device_info.dart';
import 'lan_browser.dart';
import 'link_api.dart';
import 'machine_store.dart';
import 'secure_kv.dart';

/// sai link itself (tests override it with a fake).
final linkApiProvider = Provider<LinkApi>((ref) => const FfiLinkApi());

/// On the Linux development build, `SAI_MOBILE_DATA` moves everything the
/// app keeps (key file and pairings) to a scratch directory.
String? get _linuxDataDir {
  if (kIsWeb || !Platform.isLinux) return null;
  final d = Platform.environment['SAI_MOBILE_DATA'];
  return d == null || d.isEmpty ? null : d;
}

Future<String> _supportDir() async =>
    _linuxDataDir ?? (await getApplicationSupportDirectory()).path;

/// Where the identity key lives: the Keychain on iOS; a private file on the
/// Linux development build (a headless session has no keyring).
final secureKvProvider = Provider<SecureKv>((ref) {
  if (!kIsWeb && Platform.isLinux) {
    return FileKv(() async => '${await _supportDir()}/identity.json');
  }
  return const KeychainKv();
});

/// The directory for `pairings.json`.
final pairingsDirProvider = Provider<Future<String> Function()>(
  (ref) => _supportDir,
);

/// This device's name, as the computer shows it.
final deviceNameProvider = Provider<Future<String> Function()>(
  (ref) => localDeviceName,
);

/// Bonjour browsing for LAN hints.
final lanBrowserProvider = Provider<LanBrowser>((ref) {
  final b = BonsoirLanBrowser();
  ref.onDispose(b.dispose);
  return b;
});

final machineStoreProvider = Provider<MachineStore>(
  (ref) => MachineStore(
    api: ref.watch(linkApiProvider),
    kv: ref.watch(secureKvProvider),
    dir: ref.watch(pairingsDirProvider),
    name: ref.watch(deviceNameProvider),
  ),
);
