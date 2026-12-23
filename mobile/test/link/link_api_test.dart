import 'dart:async';
import 'dart:io';

import 'package:flutter_rust_bridge/flutter_rust_bridge.dart'
    show AnyhowException;
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/link/link_api.dart';
import 'package:sai_rs/src/rust/api.dart' as rust;

import '../support/rust_lib.dart';

/// A Rust `Link` stand-in that records unsubscribes and hands out streams
/// the test controls.
class _RecLink implements rust.Link {
  final unsubscribed = <String>[];
  final streams = <String, StreamController<rust.LinkEvent>>{};
  Object? requestError;

  @override
  Stream<rust.LinkEvent> subscribe({
    required String topic,
    required String argsJson,
  }) {
    final c = StreamController<rust.LinkEvent>();
    streams[topic] = c;
    return c.stream;
  }

  @override
  void unsubscribe({required String topic}) => unsubscribed.add(topic);

  @override
  Future<String> request({
    required String op,
    required String argsJson,
    required int timeoutMs,
  }) async {
    if (requestError case final e?) throw e;
    return '{"op":"$op","args":${argsJson.isEmpty ? 'null' : argsJson}}';
  }

  @override
  Future<void> close() async {}
  @override
  bool isConnected() => true;
  @override
  bool isRefused() => false;
  @override
  String path() => 'lan';
  @override
  rust.HostInfo hostInfo() =>
      const rust.HostInfo(name: 'w', appVersion: '1', features: ['chat']);
  @override
  void retry() {}
  bool disposed = false;

  @override
  void dispose() => disposed = true;
  @override
  bool get isDisposed => disposed;
}

void main() {
  test('errors_parse_their_kind', () {
    expect(
      LinkError.parse("[bad_code] That code didn't work"),
      const LinkError(LinkErrorKind.badCode, "That code didn't work"),
    );
    expect(
      LinkError.parse('[not_paired] not paired with x\n\nCaused by: ...'),
      const LinkError(LinkErrorKind.notPaired, 'not paired with x'),
    );
    expect(LinkError.parse('[offline] gone').kind, LinkErrorKind.offline);
    expect(LinkError.parse('[weird] x').kind, LinkErrorKind.other);
    expect(LinkError.parse('plain text').kind, LinkErrorKind.other);
    expect(LinkError.parse('plain text').message, 'plain text');
  });

  test('cancelling_a_stream_unsubscribes', () async {
    final raw = _RecLink();
    final link = FfiLinkHandle(raw);
    final got = <rust.LinkEvent>[];
    final sub = link.subscribe('chat/1').listen(got.add);
    raw.streams['chat/1']!.add(const rust.LinkEvent.snapshot('{}'));
    await pumpEventQueue();
    expect(got, [const rust.LinkEvent.snapshot('{}')]);
    await sub.cancel();
    expect(raw.unsubscribed, ['chat/1']);
  });

  test('a_replaced_stream_does_not_end_its_successor', () async {
    final raw = _RecLink();
    final link = FfiLinkHandle(raw);
    final old = link.subscribe('chat/1').listen((_) {});
    final fresh = link.subscribe('chat/1').listen((_) {});
    await pumpEventQueue();
    // The old one's owner moved on: cancelling it must not unsubscribe.
    await old.cancel();
    expect(raw.unsubscribed, isEmpty);
    await fresh.cancel();
    expect(raw.unsubscribed, ['chat/1']);
  });

  test('a_stream_that_ended_needs_no_unsubscribe', () async {
    final raw = _RecLink();
    final link = FfiLinkHandle(raw);
    final done = Completer<void>();
    final sub = link.subscribe('t').listen((_) {}, onDone: done.complete);
    raw.streams['t']!
      ..add(const rust.LinkEvent.lost())
      ..close();
    await done.future;
    await sub.cancel();
    expect(raw.unsubscribed, isEmpty);
  });

  test('rust_errors_become_link_errors', () async {
    final raw = _RecLink()
      ..requestError = AnyhowException('[failed] unknown op nope');
    final link = FfiLinkHandle(raw);
    await expectLater(
      link.request('nope'),
      throwsA(const LinkError(LinkErrorKind.failed, 'unknown op nope')),
    );
    raw.requestError = null;
    expect(await link.call('echo', {'x': 1}), {
      'op': 'echo',
      'args': {'x': 1},
    });
  });

  test('a_closed_handle_fails_with_link_errors', () async {
    final raw = _RecLink();
    final link = FfiLinkHandle(raw);
    final sub = link.subscribe('t').listen((_) {}, onError: (_) {});
    await pumpEventQueue();
    await link.close();
    expect(raw.disposed, isTrue);
    const closed = LinkError(LinkErrorKind.offline, 'link closed');
    await expectLater(link.request('echo'), throwsA(closed));
    expect(() => link.subscribe('t'), throwsA(closed));
    expect(link.retry, throwsA(closed));
    expect(link.isConnected, isFalse);
    expect(link.isRefused, isFalse);
    expect(link.path, 'lan');
    // Cancelling a stream from before the close is quiet and sends nothing
    // to the dropped Rust link.
    await sub.cancel();
    expect(raw.unsubscribed, isEmpty);
    // Closing twice is fine.
    await link.close();
  });

  test('a_stream_listened_after_close_errors', () async {
    final raw = _RecLink();
    final link = FfiLinkHandle(raw);
    final stream = link.subscribe('t');
    await link.close();
    await expectLater(stream, emitsError(isA<LinkError>()));
    expect(raw.streams, isEmpty);
  });

  group('real lib', () {
    setUpAll(initRustForTests);

    test('ffi_errors_have_kinds', () async {
      final dir = await Directory.systemTemp.createTemp('sai-link-test');
      addTearDown(() => dir.delete(recursive: true));
      const api = FfiLinkApi();
      final dev = rust.Device(
        private: api.newIdentity(),
        dir: dir.path,
        appVersion: '1.0.0',
      );
      expect(api.pairings(dev), isEmpty);
      await expectLater(
        api.connect(dev, 'nobody'),
        throwsA(
          isA<LinkError>().having(
            (e) => e.kind,
            'kind',
            LinkErrorKind.notPaired,
          ),
        ),
      );
      await expectLater(
        api.pairCode(device: dev, code: '12', name: 'p', kind: 'phone'),
        throwsA(
          isA<LinkError>().having((e) => e.kind, 'kind', LinkErrorKind.badCode),
        ),
      );
      await expectLater(
        api.pairCode(
          device: dev,
          code: '123456789',
          name: 'p',
          kind: 'phone',
          relay: 'ws://127.0.0.1:1',
        ),
        throwsA(
          isA<LinkError>().having((e) => e.kind, 'kind', LinkErrorKind.network),
        ),
      );
      // Forgetting an unknown computer is fine.
      api.forget(dev, 'nobody');
    });
  });
}
