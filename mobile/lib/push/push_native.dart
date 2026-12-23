import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

/// This phone's APNs device token and which APNs it is for.
@immutable
class ApnsToken {
  const ApnsToken(this.token, this.env);

  /// The device token, lowercase hex.
  final String token;

  /// `sandbox` (debug builds) or `production` (TestFlight, App Store).
  final String env;
}

/// The iOS side of notifications: APNs registration, taps, and opening a
/// sealed note (AES-256-GCM, done natively with CryptoKit so no crypto
/// runs on the UI isolate).
abstract interface class PushNative {
  /// Ask to show notifications (iOS asks the user once) and register with
  /// APNs. Null when the user said no or the platform has no APNs; throws
  /// when APNs registration failed or took longer than [registerTimeout].
  Future<ApnsToken?> register();

  /// The notification the app was opened from, if it hasn't been handled
  /// yet (`userInfo`). Asking also makes later taps come as [taps].
  Future<Map<String, Object?>?> takeLaunchTap();

  /// Taps on notifications while the app runs (`userInfo`).
  Stream<Map<String, Object?>> get taps;

  /// Open [sealed] (standard base64 of nonce, ciphertext and tag) with
  /// [key]; null when it isn't sealed with that key.
  Future<Uint8List?> open(Uint8List key, String sealed);
}

/// How long [PushNative.register] waits for APNs.
const registerTimeout = Duration(seconds: 20);

/// APNs registration failed (not the user's choice).
class PushRegisterError implements Exception {
  const PushRegisterError(this.message);

  final String message;

  @override
  String toString() => 'PushRegisterError($message)';
}

/// No notifications (Linux builds and tests).
class NoPushNative implements PushNative {
  const NoPushNative();

  @override
  Future<ApnsToken?> register() async => null;

  @override
  Future<Map<String, Object?>?> takeLaunchTap() async => null;

  @override
  Stream<Map<String, Object?>> get taps => const Stream.empty();

  @override
  Future<Uint8List?> open(Uint8List key, String sealed) async => null;
}

/// `sai/push` in ios/Runner/AppDelegate.swift.
class ChannelPushNative implements PushNative {
  ChannelPushNative() {
    _channel.setMethodCallHandler((call) async {
      if (call.method == 'tap' && call.arguments is Map) {
        _taps.add(_map(call.arguments as Map));
      }
      return null;
    });
  }

  static const _channel = MethodChannel('sai/push');
  final _taps = StreamController<Map<String, Object?>>.broadcast();

  static Map<String, Object?> _map(Map m) => {
    for (final e in m.entries) '${e.key}': e.value,
  };

  /// Null only when the user declined; an APNs failure or no answer in
  /// [registerTimeout] throws [PushRegisterError] (and the waiting call is
  /// dropped on the iOS side). The timeout starts once notifications are
  /// allowed: the permission prompt waits on the user.
  @override
  Future<ApnsToken?> register() async {
    try {
      final allowed = await _channel.invokeMethod<bool>('authorize');
      if (allowed != true) return null;
    } on PlatformException catch (e) {
      throw PushRegisterError(e.message ?? e.code);
    } on MissingPluginException {
      return null;
    }
    final Map? r;
    try {
      r = await _channel.invokeMethod<Map>('register').timeout(registerTimeout);
    } on TimeoutException {
      unawaited(
        _channel.invokeMethod<void>('cancelRegister').catchError((_) {}),
      );
      throw const PushRegisterError('APNs did not answer');
    } on PlatformException catch (e) {
      throw PushRegisterError(e.message ?? e.code);
    } on MissingPluginException {
      return null;
    }
    if (r == null) return null;
    final token = r['token'], env = r['env'];
    if (token is! String || env is! String) {
      throw const PushRegisterError('bad answer');
    }
    return ApnsToken(token, env);
  }

  @override
  Future<Map<String, Object?>?> takeLaunchTap() async {
    try {
      final r = await _channel.invokeMethod<Map>('takeTap');
      return r == null ? null : _map(r);
    } on MissingPluginException {
      return null;
    }
  }

  @override
  Stream<Map<String, Object?>> get taps => _taps.stream;

  @override
  Future<Uint8List?> open(Uint8List key, String sealed) async {
    try {
      return await _channel.invokeMethod<Uint8List>('open', {
        'key': key,
        'sealed': sealed,
      });
    } on PlatformException {
      return null;
    } on MissingPluginException {
      return null;
    }
  }
}

/// The real one on iOS, none elsewhere.
PushNative platformPushNative() =>
    !kIsWeb && Platform.isIOS ? ChannelPushNative() : const NoPushNative();
