import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';

/// The relay's push routes (relay/README.md, "Push routes").
const pushRelayBase = 'https://sai-assist-relay.project96.workers.dev';

/// This phone's registration with the relay.
@immutable
class RelayRegistration {
  const RelayRegistration(this.pushId, this.ownerToken);

  final String pushId;
  final String ownerToken;
}

/// A send secret for one desktop.
@immutable
class RelaySecret {
  const RelaySecret(this.secretId, this.sendSecret);

  final String secretId;
  final String sendSecret;
}

/// The relay refused or couldn't be reached. [status] is the HTTP status
/// (0: no answer).
class RelayError implements Exception {
  const RelayError(this.status, [this.error = '']);

  final int status;

  /// The relay's `error` code, if it sent one.
  final String error;

  @override
  String toString() => 'RelayError($status $error)';
}

/// What the phone asks of the relay.
abstract interface class PushRelay {
  /// `POST /v1/register`: with [pushId] and [ownerToken] the registration
  /// is updated in place (and its 180 days start again); without, or if
  /// the relay no longer has it, a new one is made.
  Future<RelayRegistration> register({
    required String token,
    required String env,
    String? pushId,
    String? ownerToken,
  });

  /// `POST /v1/secrets`: a send secret for one desktop.
  Future<RelaySecret> createSecret(String pushId, String ownerToken);

  /// `DELETE /v1/secrets`: that desktop can't push any more.
  Future<void> deleteSecret(String pushId, String ownerToken, String secretId);
}

/// [PushRelay] over HTTPS.
class HttpPushRelay implements PushRelay {
  HttpPushRelay({this.base = pushRelayBase});

  final String base;
  static const timeout = Duration(seconds: 15);

  Future<Map<String, Object?>> _send(
    String method,
    String path,
    Map<String, Object?> body,
  ) async {
    final client = HttpClient()..connectionTimeout = timeout;
    try {
      return await () async {
        final req = await client.openUrl(method, Uri.parse('$base$path'));
        req.headers.contentType = ContentType.json;
        req.write(jsonEncode(body));
        final res = await req.close();
        final text = await res.transform(utf8.decoder).join();
        Object? json;
        try {
          json = jsonDecode(text);
        } on FormatException {
          json = null;
        }
        final m = json is Map
            ? json.cast<String, Object?>()
            : <String, Object?>{};
        if (res.statusCode < 200 || res.statusCode > 299) {
          throw RelayError(res.statusCode, '${m['error'] ?? ''}');
        }
        return m;
      }().timeout(timeout);
    } on RelayError {
      rethrow;
    } catch (_) {
      throw const RelayError(0, 'unreachable');
    } finally {
      client.close(force: true);
    }
  }

  static String _str(Map<String, Object?> m, String k) {
    final v = m[k];
    if (v is! String) throw RelayError(200, 'bad answer: $k');
    return v;
  }

  @override
  Future<RelayRegistration> register({
    required String token,
    required String env,
    String? pushId,
    String? ownerToken,
  }) async {
    final m = await _send('POST', '/v1/register', {
      'apnsToken': token,
      'env': env,
      'pushId': ?pushId,
      'ownerToken': ?ownerToken,
    });
    return RelayRegistration(_str(m, 'pushId'), _str(m, 'ownerToken'));
  }

  @override
  Future<RelaySecret> createSecret(String pushId, String ownerToken) async {
    final m = await _send('POST', '/v1/secrets', {
      'pushId': pushId,
      'ownerToken': ownerToken,
    });
    return RelaySecret(_str(m, 'secretId'), _str(m, 'sendSecret'));
  }

  @override
  Future<void> deleteSecret(
    String pushId,
    String ownerToken,
    String secretId,
  ) async {
    await _send('DELETE', '/v1/secrets', {
      'pushId': pushId,
      'ownerToken': ownerToken,
      'secretId': secretId,
    });
  }
}
