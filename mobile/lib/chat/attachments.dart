/// Files and images attached to a message. The phone uploads each one
/// (`chat.upload`, docs/link-protocol.md "Attachments") and puts the
/// desktop path it gets back into the message as the desktop's own marker
/// line, so the message is exactly what the desktop's composer would send
/// (and the outbox matches its echo). [composeAttachments] and
/// [splitAttachments] are ports of `compose` and `split` in
/// crates/chat/src/attachments.rs, checked against its fixture.
library;

import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../link/connections.dart';
import '../link/link_api.dart';
import 'chat_data.dart' show errorText;
import 'image_prep.dart';

const _imageTag = '[Attached image: ';
const _fileTag = '[Attached file: ';

/// The link feature that says the computer takes attachments.
const attachmentsFeature = 'attachments';

/// Largest image the desktop takes before preparing it, and largest file.
const maxUploadImageBytes = 15000000;
const maxUploadFileBytes = 25000000;

enum AttachKind {
  image,
  file;

  static AttachKind fromWire(Object? s) => s == 'image' ? image : file;
}

/// An attachment as a message carries it: a desktop path and its kind.
@immutable
class AttachmentRef {
  const AttachmentRef(this.path, this.kind);

  final String path;
  final AttachKind kind;

  bool get isImage => kind == AttachKind.image;

  /// The file name (a desktop path: `/` or `\` between parts).
  String get name => path.split(RegExp(r'[/\\]')).last;

  @override
  bool operator ==(Object other) =>
      other is AttachmentRef && other.path == path && other.kind == kind;

  @override
  int get hashCode => Object.hash(path, kind);

  @override
  String toString() => 'AttachmentRef($path, ${kind.name})';
}

/// Rust's `str::trim_end`: whitespace off the end.
String _trimEnd(String s) => s.trimRight();

/// The message carrying [attachments] after [text] (`compose`).
String composeAttachments(String text, List<AttachmentRef> attachments) {
  final body = _trimEnd(text);
  if (attachments.isEmpty) return body;
  final out = StringBuffer(body);
  if (body.isNotEmpty) out.write('\n\n');
  out.write(
    attachments
        .map((a) => '${a.isImage ? _imageTag : _fileTag}${a.path}]')
        .join('\n'),
  );
  return out.toString();
}

/// An absolute desktop path: `/…`, `C:\…` / `C:/…`, or `\\server\…`.
bool _absolute(String p) =>
    p.startsWith('/') ||
    p.startsWith(r'\\') ||
    RegExp(r'^[A-Za-z]:[\\/]').hasMatch(p);

AttachmentRef? _parseLine(String line) {
  final AttachKind kind;
  final String rest;
  if (line.startsWith(_imageTag)) {
    kind = AttachKind.image;
    rest = line.substring(_imageTag.length);
  } else if (line.startsWith(_fileTag)) {
    kind = AttachKind.file;
    rest = line.substring(_fileTag.length);
  } else {
    return null;
  }
  if (!rest.endsWith(']')) return null;
  final path = rest.substring(0, rest.length - 1);
  return _absolute(path) ? AttachmentRef(path, kind) : null;
}

/// Rust's `str::lines`: split at `\n`, a `\r` before it dropped, no last
/// empty line for a final `\n`.
List<String> _lines(String text) {
  if (text.isEmpty) return const [];
  final parts = text.split('\n');
  if (parts.last.isEmpty) parts.removeLast();
  return [
    for (final p in parts) p.endsWith('\r') ? p.substring(0, p.length - 1) : p,
  ];
}

/// Undo [composeAttachments] (`split`): the text without its attachment
/// lines, and the attachments. Whole lines anywhere count (canvas updates
/// follow them), only with an absolute path.
(String, List<AttachmentRef>) splitAttachments(String text) {
  final atts = <AttachmentRef>[];
  final kept = <String>[];
  for (final line in _lines(text)) {
    final a = _parseLine(line);
    if (a != null) {
      atts.add(a);
    } else {
      kept.add(line);
    }
  }
  if (atts.isEmpty) return (text, atts);
  return (_trimEnd(kept.join('\n')), atts);
}

// ---------------------------------------------------------------------------
// Pending attachments (the composer's chips).

/// Something picked to attach: its name on the phone and its bytes.
@immutable
class PickedAttachment {
  const PickedAttachment({
    required this.name,
    required this.bytes,
    required this.kind,
    this.size,
  });

  final String name;

  /// Empty for a file left unread because it is too large ([size]).
  final Uint8List bytes;
  final AttachKind kind;

  /// Its size when known without reading it; else [bytes]' length.
  final int? size;

  int get length => size ?? bytes.length;
}

/// The most the desktop takes of [kind].
int maxUploadOf(AttachKind kind) =>
    kind == AttachKind.image ? maxUploadImageBytes : maxUploadFileBytes;

/// The most the phone reads of a picked image: it shrinks it before the
/// desktop's [maxUploadImageBytes] applies.
const maxReadImageBytes = 50000000;

/// The most the phone reads of [kind] as picked.
int maxReadOf(AttachKind kind) =>
    kind == AttachKind.image ? maxReadImageBytes : maxUploadFileBytes;

/// What a chip says about something over [max] bytes.
String tooLargeText(int max) => 'Too large (max ${max ~/ 1000000} MB)';

/// A picked file of [size] bytes (null: unknown), read with [read] only
/// when it isn't over the phone's read limit for [kind] ([maxReadOf]: a
/// 2 GB video never comes into memory).
Future<PickedAttachment> readPicked({
  required String name,
  required AttachKind kind,
  required int? size,
  required Future<Uint8List> Function() read,
}) async {
  if (size != null && size > maxReadOf(kind)) {
    return PickedAttachment(
      name: name,
      bytes: Uint8List(0),
      kind: kind,
      size: size,
    );
  }
  return PickedAttachment(name: name, bytes: await read(), kind: kind);
}

/// Above this, encoding and decoding go off the UI isolate.
const _isolateBytes = 256 * 1024;

String _uploadJson((Uint8List, String, String) a) =>
    jsonEncode({'name': a.$2, 'kind': a.$3, 'data': base64Encode(a.$1)});

Uint8List? _attachmentBytes(String json) {
  final r = jsonDecode(json);
  final data = r is Map ? r['data'] : null;
  return data is String ? base64Decode(data) : null;
}

/// Errors that won't go away by asking again.
bool _permanent(Object e) =>
    e is LinkError &&
    (e.message.startsWith('outside attachments') ||
        e.message.startsWith('no such attachment'));

/// Makes a picked image fit to send (`image_prep.dart`); tests swap it.
typedef UploadPrep = Future<PickedAttachment> Function(PickedAttachment p);

final uploadPrepProvider = Provider<UploadPrep>((ref) => prepareForUpload);

enum UploadState { preparing, uploading, done, failed }

/// A chip above the composer: what was picked, what is being sent, and
/// once uploaded the desktop's path.
@immutable
class PendingAttachment {
  const PendingAttachment({
    required this.id,
    required this.picked,
    this.prepared,
    this.state = UploadState.preparing,
    this.uploaded,
    this.error,
    this.canRetry = true,
  });

  final int id;
  final PickedAttachment picked;

  /// What goes to the desktop (an image scaled and re-encoded).
  final PickedAttachment? prepared;
  final UploadState state;

  /// Where the desktop keeps it.
  final AttachmentRef? uploaded;
  final String? error;

  /// A retry could help (not for a file that is too large).
  final bool canRetry;

  /// The bytes to show: the prepared image once there is one.
  Uint8List get bytes => (prepared ?? picked).bytes;
  AttachKind get kind => uploaded?.kind ?? (prepared ?? picked).kind;
  String get name => (prepared ?? picked).name;

  PendingAttachment copyWith({
    PickedAttachment? prepared,
    UploadState? state,
    AttachmentRef? uploaded,
    String? Function()? error,
    bool? canRetry,
  }) => PendingAttachment(
    id: id,
    picked: picked,
    prepared: prepared ?? this.prepared,
    state: state ?? this.state,
    uploaded: uploaded ?? this.uploaded,
    error: error != null ? error() : this.error,
    canRetry: canRetry ?? this.canRetry,
  );
}

/// A composer's attachments: one computer, one draft.
@immutable
class AttachmentsKey {
  const AttachmentsKey(this.machineId, this.draftKey);

  final String machineId;
  final String draftKey;

  @override
  bool operator ==(Object other) =>
      other is AttachmentsKey &&
      other.machineId == machineId &&
      other.draftKey == draftKey;

  @override
  int get hashCode => Object.hash(machineId, draftKey);
}

/// How long an upload may take (a 25 MB file over the relay).
const uploadTimeout = Duration(minutes: 3);

/// The attachments waiting in a composer. Each one uploads as soon as it
/// is added; [refs] are the uploaded ones, in order, for the message.
/// Kept across layout changes, like the draft.
class PendingAttachments extends Notifier<List<PendingAttachment>> {
  PendingAttachments(this.key);

  final AttachmentsKey key;
  int _next = 0;

  @override
  List<PendingAttachment> build() => const [];

  /// Some are still on their way: Send waits.
  bool get busy => state.any(
    (a) => a.state == UploadState.preparing || a.state == UploadState.uploading,
  );

  /// All uploaded (and at least one).
  bool get ready =>
      state.isNotEmpty && state.every((a) => a.state == UploadState.done);

  List<AttachmentRef> get refs => [for (final a in state) ?a.uploaded];

  void add(List<PickedAttachment> picked) {
    for (final p in picked) {
      final a = PendingAttachment(id: _next++, picked: p);
      state = [...state, a];
      unawaited(_send(a.id));
    }
  }

  void remove(int id) => state = [
    for (final a in state)
      if (a.id != id) a,
  ];

  void clear() => state = const [];

  void retry(int id) {
    final a = _of(id);
    if (a == null || a.state != UploadState.failed || !a.canRetry) return;
    _set(
      id,
      (a) => a.copyWith(state: UploadState.preparing, error: () => null),
    );
    unawaited(_send(id));
  }

  PendingAttachment? _of(int id) {
    for (final a in state) {
      if (a.id == id) return a;
    }
    return null;
  }

  void _set(int id, PendingAttachment Function(PendingAttachment) f) =>
      state = [for (final a in state) a.id == id ? f(a) : a];

  void _fail(int id, String error, {bool canRetry = true}) => _set(
    id,
    (a) => a.copyWith(
      state: UploadState.failed,
      error: () => error,
      canRetry: canRetry,
    ),
  );

  Future<void> _send(int id) async {
    var a = _of(id);
    if (a == null) return;
    // Over what the phone reads (a file left unread): no upload, no
    // retry. Images are checked again once shrunk.
    final readMax = maxReadOf(a.picked.kind);
    if (a.picked.length > readMax) {
      _fail(id, tooLargeText(readMax), canRetry: false);
      return;
    }
    var prepared = a.prepared;
    if (prepared == null) {
      if (a.picked.kind == AttachKind.image) {
        try {
          prepared = await ref.read(uploadPrepProvider)(a.picked);
        } catch (e) {
          if (!ref.mounted || _of(id) == null) return;
          _fail(id, "Couldn't read this image.");
          return;
        }
      } else {
        prepared = a.picked;
      }
      if (!ref.mounted || _of(id) == null) return;
    }
    if (prepared.bytes.length > maxUploadOf(prepared.kind)) {
      _set(id, (a) => a.copyWith(prepared: prepared));
      _fail(id, tooLargeText(maxUploadOf(prepared.kind)), canRetry: false);
      return;
    }
    _set(
      id,
      (a) => a.copyWith(prepared: prepared, state: UploadState.uploading),
    );
    final link = ref.read(connectionsProvider).of(key.machineId)?.link;
    try {
      if (link == null) {
        throw const LinkError(LinkErrorKind.offline, 'not connected');
      }
      final bytes = prepared.bytes;
      final args = (bytes, prepared.name, prepared.kind.name);
      // A big file's base64 and JSON off the UI isolate.
      final json = bytes.length > _isolateBytes
          ? await compute(_uploadJson, args)
          : _uploadJson(args);
      final r = jsonDecode(
        await link.request(
          'chat.upload',
          argsJson: json,
          timeout: uploadTimeout,
        ),
      );
      final m = r is Map ? r : const {};
      final path = m['path'];
      if (path is! String) {
        throw const LinkError(LinkErrorKind.failed, 'no path');
      }
      final kind = AttachKind.fromWire(m['kind']);
      if (!ref.mounted) return;
      // Shown from here in the transcript, never fetched back (only
      // images are ever shown).
      if (kind == AttachKind.image) {
        ref.read(attachmentCacheProvider).put(key.machineId, path, bytes);
      }
      if (_of(id) == null) return;
      _set(
        id,
        (a) => a.copyWith(
          state: UploadState.done,
          uploaded: AttachmentRef(path, kind),
        ),
      );
    } catch (e) {
      if (!ref.mounted || _of(id) == null) return;
      _fail(id, errorText(e));
    }
  }
}

final pendingAttachmentsProvider =
    NotifierProvider.family<
      PendingAttachments,
      List<PendingAttachment>,
      AttachmentsKey
    >(PendingAttachments.new);

// ---------------------------------------------------------------------------
// Attachment bytes for the transcript.

/// Attachment bytes by computer and path: what this phone uploaded, and
/// what it fetched back (`chat.attachment`) for earlier messages. In
/// memory only, the least recently used dropped past [maxBytes].
class AttachmentCache {
  AttachmentCache(this._link, {this.maxBytes = 48 * 1000 * 1000});

  final LinkHandle? Function(String machineId) _link;
  final int maxBytes;

  /// Insertion-ordered: the first key is the least recently used.
  final _bytes = <String, Uint8List>{};
  final _loading = <String, Future<Uint8List?>>{};

  /// Paths the computer won't give (outside its attachments, gone): not
  /// asked again this session. Other failures (offline, a timeout) are
  /// asked again when the caller retries.
  final _failed = <String>{};
  int _total = 0;

  static String _key(String machineId, String path) => '$machineId|$path';

  Uint8List? peek(String machineId, String path) {
    final k = _key(machineId, path);
    final b = _bytes.remove(k);
    if (b != null) _bytes[k] = b;
    return b;
  }

  /// The computer said it won't give this one.
  bool failedForGood(String machineId, String path) =>
      _failed.contains(_key(machineId, path));

  void put(String machineId, String path, Uint8List bytes) {
    final k = _key(machineId, path);
    _failed.remove(k);
    final old = _bytes.remove(k);
    if (old != null) _total -= old.length;
    _bytes[k] = bytes;
    _total += bytes.length;
    while (_total > maxBytes && _bytes.length > 1) {
      final first = _bytes.keys.first;
      _total -= _bytes.remove(first)!.length;
    }
  }

  /// The bytes, fetched from the computer if not here yet; null if it
  /// can't give them.
  Future<Uint8List?> load(String machineId, String path) {
    final have = peek(machineId, path);
    if (have != null) return SynchronousFuture(have);
    final k = _key(machineId, path);
    return _loading[k] ??= () async {
      try {
        final link = _link(machineId);
        if (link == null) return null;
        final json = await link.request(
          'chat.attachment',
          argsJson: jsonEncode({'path': path}),
          timeout: uploadTimeout,
        );
        final bytes = json.length > _isolateBytes
            ? await compute(_attachmentBytes, json)
            : _attachmentBytes(json);
        if (bytes == null) return null;
        put(machineId, path, bytes);
        return bytes;
      } catch (e) {
        debugPrint('sai attachments: $path: $e');
        if (_permanent(e)) _failed.add(k);
        return null;
      } finally {
        unawaited(Future(() => _loading.remove(k)));
      }
    }();
  }
}

final attachmentCacheProvider = Provider<AttachmentCache>(
  (ref) => AttachmentCache((id) => ref.read(connectionsProvider).of(id)?.link),
);
