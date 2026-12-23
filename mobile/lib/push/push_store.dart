import 'dart:convert';

import 'package:flutter/foundation.dart';

import '../link/secure_kv.dart';

/// What notifications know about one paired desktop.
@immutable
class MachinePush {
  const MachinePush({this.on = true, this.secretId, this.sendSecret, this.key});

  /// The user wants this desktop's notifications (the Machines toggle).
  final bool on;

  /// The relay's send secret for this desktop, while it has one.
  final String? secretId;
  final String? sendSecret;

  /// The AES-256 key the desktop seals with (standard base64).
  final String? key;

  bool get hasSecret => secretId != null && sendSecret != null && key != null;

  /// Without the secret and key (the relay forgot them, or the toggle went
  /// off).
  MachinePush cleared() => MachinePush(on: on);

  MachinePush copyWith({bool? on}) => MachinePush(
    on: on ?? this.on,
    secretId: secretId,
    sendSecret: sendSecret,
    key: key,
  );

  Map<String, Object?> toJson() => {
    'on': on,
    'secretId': ?secretId,
    'sendSecret': ?sendSecret,
    'key': ?key,
  };

  static MachinePush fromJson(Map<String, Object?> m) => MachinePush(
    on: m['on'] != false,
    secretId: m['secretId'] as String?,
    sendSecret: m['sendSecret'] as String?,
    key: m['key'] as String?,
  );

  @override
  bool operator ==(Object other) =>
      other is MachinePush &&
      other.on == on &&
      other.secretId == secretId &&
      other.sendSecret == sendSecret &&
      other.key == key;

  @override
  int get hashCode => Object.hash(on, secretId, sendSecret, key);
}

/// Everything notifications keep: the relay registration and each
/// desktop's secret and key.
@immutable
class PushData {
  const PushData({this.pushId, this.ownerToken, this.machines = const {}});

  final String? pushId;
  final String? ownerToken;

  /// By desktop id.
  final Map<String, MachinePush> machines;

  MachinePush machine(String id) => machines[id] ?? const MachinePush();

  PushData withMachine(String id, MachinePush? m) => PushData(
    pushId: pushId,
    ownerToken: ownerToken,
    machines: {
      for (final e in machines.entries)
        if (e.key != id) e.key: e.value,
      id: ?m,
    },
  );

  Map<String, Object?> toJson() => {
    'pushId': ?pushId,
    'ownerToken': ?ownerToken,
    'machines': {for (final e in machines.entries) e.key: e.value.toJson()},
  };

  static PushData fromJson(Map<String, Object?> m) {
    final ms = m['machines'];
    return PushData(
      pushId: m['pushId'] as String?,
      ownerToken: m['ownerToken'] as String?,
      machines: {
        if (ms is Map)
          for (final e in ms.entries)
            if (e.value is Map)
              '${e.key}': MachinePush.fromJson(
                (e.value as Map).cast<String, Object?>(),
              ),
      },
    );
  }
}

/// [PushData] in the keychain (one JSON value), beside the identity key.
class PushStore {
  PushStore(this.kv);

  static const key = 'sai.push';
  final SecureKv kv;

  Future<PushData> load() async {
    try {
      final s = await kv.read(key);
      if (s == null) return const PushData();
      return PushData.fromJson((jsonDecode(s) as Map).cast<String, Object?>());
    } catch (e) {
      // Damaged: start over (the phone registers again).
      debugPrint('sai push: stored settings unreadable: $e');
      return const PushData();
    }
  }

  Future<void> save(PushData d) => kv.write(key, jsonEncode(d.toJson()));
}
