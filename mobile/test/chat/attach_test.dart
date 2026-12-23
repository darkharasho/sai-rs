import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:image/image.dart' as img;
import 'package:sai_rs/chat/attach_sources.dart';
import 'package:sai_rs/chat/attach_ui.dart' show AttachmentChips;
import 'package:sai_rs/chat/attachments.dart';
import 'package:sai_rs/chat/chat_data.dart';
import 'package:sai_rs/chat/chat_screen.dart';
import 'package:sai_rs/layout/shell_state.dart';
import 'package:sai_rs/link/link_api.dart';

import '../layout/rail_test.dart' show openDuoRight;
import '../support/fake_link_api.dart';
import 'chat_test.dart' show ChatDesk, batch, container, item, openChat, snap;
import 'short_chat_test.dart' show overlapping;

/// The attachment sources, faked: what each one hands back.
class FakeAttachSources implements AttachSources {
  List<PickedAttachment> nextPhotos = const [];
  List<PickedAttachment> nextFiles = const [];
  PickedAttachment? clipboard;
  final calls = <String>[];

  @override
  bool hasCamera = true;

  @override
  Future<List<PickedAttachment>> photos() async {
    calls.add('photos');
    return nextPhotos;
  }

  @override
  Future<List<PickedAttachment>> camera() async {
    calls.add('camera');
    return nextPhotos;
  }

  @override
  Future<List<PickedAttachment>> files() async {
    calls.add('files');
    return nextFiles;
  }

  @override
  Future<bool> clipboardHasImage() async => clipboard != null;

  @override
  Future<PickedAttachment?> clipboardImage() async {
    calls.add('paste');
    return clipboard;
  }
}

/// A tiny real PNG (thumbnails decode it).
Uint8List pngBytes([int w = 8, int h = 6]) =>
    img.encodePng(img.Image(width: w, height: h));

PickedAttachment photo(String name) =>
    PickedAttachment(name: name, bytes: pngBytes(), kind: AttachKind.image);

PickedAttachment doc(String name) => PickedAttachment(
  name: name,
  bytes: Uint8List.fromList(utf8.encode('notes')),
  kind: AttachKind.file,
);

const attDir = '/home/u/.local/share/sai-rs/attachments';

/// Overrides: [sources], and image prep that passes images through (no
/// isolates in widget tests).
List<Override> attachOverrides(FakeAttachSources sources) => [
  attachSourcesProvider.overrideWithValue(sources),
  uploadPrepProvider.overrideWithValue((p) async => p),
];

/// The desk answers `chat.upload` with a path in [attDir] (or runs
/// [upload] when given).
ChatDesk attachDesk(
  Map<String, Object?> first, {
  FutureOr<Object?> Function(Object? args)? upload,
  void Function(FakeLink)? setup,
}) => ChatDesk(
  first,
  setup: (link) {
    link.on(
      'chat.upload',
      upload ??
          (args) {
            final a = args! as Map;
            return {
              'path': '$attDir/${a['name']}',
              'kind': a['kind'],
              'name': a['name'],
            };
          },
    );
    setup?.call(link);
  },
);

Future<void> pickPhotos(WidgetTester tester) async {
  await tester.tap(find.byKey(ChatKeys.attach));
  await tester.pumpAndSettle();
  await tester.tap(find.byKey(ChatKeys.attachSource('photos')));
  await tester.pumpAndSettle();
}

void main() {
  testWidgets('attach_sheet_offers_sources', (tester) async {
    final sources = FakeAttachSources();
    final desk = attachDesk(snap([]));
    await openChat(tester, desk, overrides: attachOverrides(sources));
    await tester.tap(find.byKey(ChatKeys.attach));
    await tester.pumpAndSettle();
    expect(find.byKey(ChatKeys.attachSheet), findsOneWidget);
    for (final s in ['photos', 'camera', 'files']) {
      expect(find.byKey(ChatKeys.attachSource(s)), findsOneWidget, reason: s);
    }
    // Nothing on the clipboard: no Paste.
    expect(find.byKey(ChatKeys.attachSource('paste')), findsNothing);
    // Closed, an image copied, opened again: Paste is there.
    await tester.tapAt(const Offset(10, 10));
    await tester.pumpAndSettle();
    sources.clipboard = photo('pasted.png');
    await tester.tap(find.byKey(ChatKeys.attach));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(ChatKeys.attachSource('paste')));
    await tester.pumpAndSettle();
    expect(sources.calls, ['paste']);
    expect(find.byKey(ChatKeys.attachSheet), findsNothing);
    expect(find.byKey(ChatKeys.attachChip(0)), findsOneWidget);
    // No camera (the Linux build): not offered.
    sources.hasCamera = false;
    await tester.tap(find.byKey(ChatKeys.attach));
    await tester.pumpAndSettle();
    expect(find.byKey(ChatKeys.attachSource('camera')), findsNothing);
  });

  testWidgets('chips_upload_then_send_with_markers', (tester) async {
    final sources = FakeAttachSources()
      ..nextPhotos = [photo('IMG_1.png')]
      ..nextFiles = [doc('notes.md')];
    final desk = attachDesk(snap([]));
    await openChat(tester, desk, overrides: attachOverrides(sources));
    await pickPhotos(tester);
    await tester.tap(find.byKey(ChatKeys.attach));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(ChatKeys.attachSource('files')));
    await tester.pumpAndSettle();
    // Both uploaded at once, with their names and kinds.
    final ups = desk.link.sent('chat.upload');
    expect(ups.map((r) => (r.args! as Map)['name']), ['IMG_1.png', 'notes.md']);
    expect(ups.map((r) => (r.args! as Map)['kind']), ['image', 'file']);
    expect(
      base64Decode((ups.last.args! as Map)['data'] as String),
      utf8.encode('notes'),
    );
    expect(find.byKey(ChatKeys.attachChip(0)), findsOneWidget);
    expect(find.byKey(ChatKeys.attachChip(1)), findsOneWidget);
    expect(find.text('notes.md'), findsOneWidget);
    // × takes one off before sending.
    await tester.tap(find.byKey(ChatKeys.attachRemove(1)));
    await tester.pumpAndSettle();
    expect(find.byKey(ChatKeys.attachChip(1)), findsNothing);
    await tester.enterText(find.byKey(ChatKeys.composer), 'look at this  ');
    await tester.tap(find.byKey(ChatKeys.send));
    await tester.pumpAndSettle();
    final sent = desk.link.sent('chat.send').single.args! as Map;
    expect(sent['text'], 'look at this\n\n[Attached image: $attDir/IMG_1.png]');
    // The chips are gone with the message.
    expect(find.byKey(ChatKeys.attachChip(0)), findsNothing);
    // Attachments alone are a message too.
    await pickPhotos(tester);
    await tester.tap(find.byKey(ChatKeys.send));
    await tester.pumpAndSettle();
    expect(
      (desk.link.sent('chat.send').last.args! as Map)['text'],
      '[Attached image: $attDir/IMG_1.png]',
    );
  });

  testWidgets('send_waits_for_uploads', (tester) async {
    final sources = FakeAttachSources()..nextPhotos = [photo('IMG_1.png')];
    final gate = Completer<Object?>();
    final desk = attachDesk(snap([]), upload: (_) => gate.future);
    await openChat(tester, desk, overrides: attachOverrides(sources));
    await tester.tap(find.byKey(ChatKeys.attach));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(ChatKeys.attachSource('photos')));
    await tester.pump();
    await tester.pump();
    await tester.enterText(find.byKey(ChatKeys.composer), 'see');
    await tester.pump();
    expect(find.byKey(ChatKeys.sendBusy), findsOneWidget);
    await tester.tap(find.byKey(ChatKeys.send), warnIfMissed: false);
    await tester.pump();
    expect(desk.link.sent('chat.send'), isEmpty);
    gate.complete({'path': '$attDir/IMG_1.png', 'kind': 'image'});
    await tester.pumpAndSettle();
    expect(find.byKey(ChatKeys.sendBusy), findsNothing);
    await tester.tap(find.byKey(ChatKeys.send));
    await tester.pumpAndSettle();
    expect(
      (desk.link.sent('chat.send').single.args! as Map)['text'],
      'see\n\n[Attached image: $attDir/IMG_1.png]',
    );
  });

  testWidgets('failed_upload_retry', (tester) async {
    final sources = FakeAttachSources()..nextPhotos = [photo('IMG_1.png')];
    var fail = true;
    final desk = attachDesk(
      snap([]),
      upload: (args) {
        if (fail) throw const LinkError(LinkErrorKind.failed, 'disk full');
        return {'path': '$attDir/IMG_1.png', 'kind': 'image'};
      },
    );
    await openChat(tester, desk, overrides: attachOverrides(sources));
    await pickPhotos(tester);
    expect(find.byKey(ChatKeys.attachRetry(0)), findsOneWidget);
    // The full reason under the chips, and why Send is off.
    final why = find.byKey(ChatKeys.attachError);
    expect(
      find.descendant(
        of: why,
        matching: find.text(
          'IMG_1.png: disk full. Retry or remove it to send.',
        ),
      ),
      findsOneWidget,
    );
    // Can't send with a failed one waiting.
    await tester.enterText(find.byKey(ChatKeys.composer), 'see');
    await tester.tap(find.byKey(ChatKeys.send), warnIfMissed: false);
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.send'), isEmpty);
    fail = false;
    await tester.tap(find.byKey(ChatKeys.attachRetry(0)));
    await tester.pumpAndSettle();
    expect(find.byKey(ChatKeys.attachRetry(0)), findsNothing);
    expect(find.byKey(ChatKeys.attachError), findsNothing);
    expect(desk.link.sent('chat.upload'), hasLength(2));
    await tester.tap(find.byKey(ChatKeys.send));
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.send'), hasLength(1));
  });

  testWidgets('too_large_file_fails_without_upload', (tester) async {
    final sources = FakeAttachSources()
      ..nextFiles = [
        PickedAttachment(
          name: 'big.bin',
          bytes: Uint8List(maxUploadFileBytes + 1),
          kind: AttachKind.file,
        ),
      ];
    final desk = attachDesk(snap([]));
    await openChat(tester, desk, overrides: attachOverrides(sources));
    await tester.tap(find.byKey(ChatKeys.attach));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(ChatKeys.attachSource('files')));
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.upload'), isEmpty);
    expect(
      find.text('big.bin: Too large (max 25 MB). Remove it to send.'),
      findsOneWidget,
    );
    expect(find.byKey(ChatKeys.attachRetry(0)), findsNothing);
  });

  test('too_large_picks_are_never_read', () async {
    var reads = 0;
    Future<Uint8List> read() async {
      reads++;
      return Uint8List(4);
    }

    final big = await readPicked(
      name: 'movie.mov',
      kind: AttachKind.file,
      size: maxUploadFileBytes + 1,
      read: read,
    );
    expect(reads, 0);
    expect(big.bytes, isEmpty);
    expect(big.length, maxUploadFileBytes + 1);
    // Images: the phone reads up to 50 MB (it shrinks them first).
    final photo = await readPicked(
      name: 'IMG.HEIC',
      kind: AttachKind.image,
      size: maxUploadImageBytes + 1,
      read: read,
    );
    expect(reads, 1);
    expect(photo.bytes, hasLength(4));
    final huge = await readPicked(
      name: 'PANO.HEIC',
      kind: AttachKind.image,
      size: maxReadImageBytes + 1,
      read: read,
    );
    expect(reads, 1);
    expect(huge.length, maxReadImageBytes + 1);
    final small = await readPicked(
      name: 'a.txt',
      kind: AttachKind.file,
      size: 4,
      read: read,
    );
    expect(reads, 2);
    expect(small.bytes, hasLength(4));
  });

  testWidgets('unread_too_large_file_fails_on_its_chip', (tester) async {
    final sources = FakeAttachSources()
      ..nextFiles = [
        PickedAttachment(
          name: 'movie.mov',
          bytes: Uint8List(0),
          kind: AttachKind.file,
          size: 2000000000,
        ),
      ];
    final desk = attachDesk(snap([]));
    await openChat(tester, desk, overrides: attachOverrides(sources));
    await tester.tap(find.byKey(ChatKeys.attach));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(ChatKeys.attachSource('files')));
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.upload'), isEmpty);
    expect(find.textContaining('Too large (max 25 MB)'), findsOneWidget);
  });

  testWidgets('failed_chip_scrolls_into_view', (tester) async {
    final sources = FakeAttachSources()
      ..nextPhotos = [for (var i = 0; i < 5; i++) photo('IMG_$i.png')];
    final desk = attachDesk(
      snap([item('user', 'hi')]),
      upload: (args) {
        final a = args! as Map;
        if (a['name'] == 'IMG_4.png') {
          throw const LinkError(LinkErrorKind.failed, 'disk full');
        }
        return {'path': '$attDir/${a['name']}', 'kind': 'image'};
      },
    );
    await openDuoRight(tester, desk: desk, overrides: attachOverrides(sources));
    await pickPhotos(tester);
    final row = tester.getRect(find.byKey(ChatKeys.attachChips));
    final chip = tester.getRect(find.byKey(ChatKeys.attachChip(4)));
    expect(chip.left, greaterThanOrEqualTo(row.left - 0.5));
    expect(chip.right, lessThanOrEqualTo(row.right + 0.5));
    expect(find.byKey(ChatKeys.attachRetry(4)), findsOneWidget);
    expect(
      find.text('IMG_4.png: disk full. Retry or remove it to send.'),
      findsOneWidget,
    );
    // Still one row of chips above the field.
    expect(row.height, AttachmentChips.height);
    expect(tester.takeException(), isNull);
  });

  testWidgets('thumbnail_retries_after_a_transient_failure', (tester) async {
    final old = '$attDir/old.png';
    var down = true;
    final desk = attachDesk(
      snap([item('user', '[Attached image: $old]')]),
      setup: (link) => link.on('chat.attachment', (args) {
        if (down) throw const LinkError(LinkErrorKind.timeout, 'slow');
        return {
          'name': 'old.png',
          'kind': 'image',
          'data': base64Encode(pngBytes(20, 10)),
        };
      }),
    );
    await openChat(
      tester,
      desk,
      overrides: attachOverrides(FakeAttachSources()),
    );
    Finder image() => find.descendant(
      of: find.byKey(ChatKeys.thumb(old)),
      matching: find.byType(Image),
    );
    expect(image(), findsNothing);
    expect(desk.link.sent('chat.attachment'), hasLength(1));
    // A tap on the placeholder asks again.
    await tester.tap(find.byKey(ChatKeys.thumb(old)));
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.attachment'), hasLength(2));
    expect(image(), findsNothing);
    // The computer drops off and comes back: asked again by itself.
    down = false;
    desk.link.connected = false;
    await tester.pump(const Duration(seconds: 3));
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.attachment'), hasLength(2));
    desk.link.connected = true;
    await tester.pump(const Duration(seconds: 3));
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.attachment'), hasLength(3));
    expect(image(), findsOneWidget);
  });

  testWidgets('thumbnail_outside_attachments_is_not_asked_again', (
    tester,
  ) async {
    final old = '$attDir/../secret.png';
    final desk = attachDesk(
      snap([item('user', '[Attached image: /etc/secret.png]')]),
      setup: (link) => link.on('chat.attachment', (args) {
        throw const LinkError(LinkErrorKind.failed, 'outside attachments');
      }),
    );
    await openChat(
      tester,
      desk,
      overrides: attachOverrides(FakeAttachSources()),
    );
    expect(old, isNotEmpty);
    await tester.tap(
      find.byKey(ChatKeys.thumb('/etc/secret.png')),
      warnIfMissed: false,
    );
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.attachment'), hasLength(1));
  });

  testWidgets('transcript_shows_attachment_thumbnails', (tester) async {
    final sources = FakeAttachSources()..nextPhotos = [photo('IMG_9.png')];
    final old = '$attDir/old.png';
    final desk = attachDesk(
      snap([
        item(
          'user',
          'earlier\n\n[Attached image: $old]\n[Attached file: $attDir/log.txt]',
        ),
        item('assistant', 'Seen.'),
      ]),
      setup: (link) => link.on('chat.attachment', (args) {
        return {
          'name': 'old.png',
          'kind': 'image',
          'data': base64Encode(pngBytes(20, 10)),
        };
      }),
    );
    await openChat(tester, desk, overrides: attachOverrides(sources));
    // An earlier message: the marker lines become a thumbnail and a chip,
    // the image fetched from the computer once.
    expect(find.textContaining('[Attached'), findsNothing);
    expect(find.text('earlier'), findsOneWidget);
    expect(find.byKey(ChatKeys.thumb(old)), findsOneWidget);
    expect(find.text('log.txt'), findsOneWidget);
    expect(
      desk.link.sent('chat.attachment').map((r) => (r.args! as Map)['path']),
      [old],
    );
    expect(
      find.descendant(
        of: find.byKey(ChatKeys.thumb(old)),
        matching: find.byType(Image),
      ),
      findsOneWidget,
    );
    // Sent from here: shown from the phone's own bytes, never fetched.
    await pickPhotos(tester);
    await tester.tap(find.byKey(ChatKeys.send));
    await tester.pumpAndSettle();
    final mine = '$attDir/IMG_9.png';
    expect(find.byKey(ChatKeys.thumb(mine)), findsOneWidget);
    desk.topic.event(
      batch([
        {'kind': 'user', 'text': '[Attached image: $mine]'},
      ]),
    );
    await tester.pumpAndSettle();
    expect(find.byKey(ChatKeys.thumb(mine)), findsOneWidget);
    expect(desk.link.sent('chat.attachment'), hasLength(1));
    // Tapping a thumbnail opens it full screen; × closes it.
    await tester.tap(find.byKey(ChatKeys.thumb(old)));
    await tester.pumpAndSettle();
    expect(find.byKey(ChatKeys.imageViewer), findsOneWidget);
    await tester.tap(find.byKey(ChatKeys.imageViewerClose));
    await tester.pumpAndSettle();
    expect(find.byKey(ChatKeys.imageViewer), findsNothing);
  });

  testWidgets('attach_hidden_without_feature', (tester) async {
    final desk = attachDesk(
      snap([]),
      setup: (link) => link.hostInfo = const HostInfo(
        name: 'studio',
        appVersion: '0.7.2',
        features: [
          'chat',
          'workspaces',
          'notify',
          'files',
          'buffer',
          'canvas',
          'chat_unqueue',
        ],
      ),
    );
    await openChat(
      tester,
      desk,
      overrides: attachOverrides(FakeAttachSources()),
    );
    expect(find.byKey(ChatKeys.composer), findsOneWidget);
    expect(find.byKey(ChatKeys.attach), findsNothing);
  });

  testWidgets('outbox_reconciles_with_attachments', (tester) async {
    final sources = FakeAttachSources()..nextPhotos = [photo('IMG_1.png')];
    final desk = attachDesk(snap([item('user', 'hi')]));
    await openChat(tester, desk, overrides: attachOverrides(sources));
    await pickPhotos(tester);
    await tester.enterText(find.byKey(ChatKeys.composer), 'fix this');
    await tester.tap(find.byKey(ChatKeys.send));
    await tester.pumpAndSettle();
    final ctl = container(tester).read(chatProvider(const ChatKey('d1', 'c1')));
    expect(ctl.outbox, hasLength(1));
    final text = ctl.outbox.single.text;
    expect(text, 'fix this\n\n[Attached image: $attDir/IMG_1.png]');
    // The computer's echo: the same text, with a canvas tick after the
    // marker lines (`with_canvas_ticks` appends after what was sent).
    desk.topic.event(
      batch([
        {'kind': 'user', 'text': '$text\n\n[Canvas update] plan: checked "a"'},
      ]),
    );
    await tester.pumpAndSettle();
    expect(
      container(tester).read(chatProvider(const ChatKey('d1', 'c1'))).outbox,
      isEmpty,
    );
    // Shown once: the thumbnail of the echoed message only.
    expect(find.byKey(ChatKeys.thumb('$attDir/IMG_1.png')), findsOneWidget);
    expect(find.text('fix this'), findsOneWidget);
  });

  testWidgets('short_layout_still_fits_with_attach_button', (tester) async {
    final sources = FakeAttachSources()
      ..nextPhotos = [photo('IMG_1.png'), photo('IMG_2.png')]
      ..nextFiles = [doc('a-very-long-file-name-for-the-chip.md')];
    await openDuoRight(
      tester,
      desk: attachDesk(snap([item('user', 'hi')], working: true)),
      overrides: attachOverrides(sources),
    );
    await pickPhotos(tester);
    await tester.tap(find.byKey(ChatKeys.attach));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(ChatKeys.attachSource('files')));
    await tester.pumpAndSettle();
    expect(tester.takeException(), isNull);
    final rail = tester.getRect(find.byKey(ShellKeys.rail));
    final attach = tester.getRect(find.byKey(ChatKeys.attach));
    final field = tester.getRect(find.byKey(ChatKeys.composer));
    final send = tester.getRect(find.byKey(ChatKeys.send));
    final stop = tester.getRect(find.byKey(ChatKeys.stop));
    // One row: attach, the field, stop, send, all left of the rail.
    expect(attach.right, lessThanOrEqualTo(field.left));
    expect(field.right, lessThanOrEqualTo(stop.left));
    expect(stop.right, lessThanOrEqualTo(send.left));
    expect(send.right, lessThanOrEqualTo(rail.left));
    expect(field.width, greaterThan(150));
    expect(attach.height, greaterThanOrEqualTo(44));
    // The chips sit in one row above the field, inside the content.
    final chips = tester.getRect(find.byKey(ChatKeys.attachChips));
    expect(chips.bottom, lessThanOrEqualTo(field.top));
    expect(chips.right, lessThanOrEqualTo(rail.left));
    expect(chips.height, lessThanOrEqualTo(48));
    // Nothing under the status bar column.
    expect(overlapping(tester, const Rect.fromLTWH(407, 0, 59, 230)), isEmpty);
    // The transcript keeps most of the screen.
    final transcript = tester.getRect(find.byKey(ChatKeys.transcript));
    expect(transcript.height, greaterThan(678 * 0.45));
  });

  testWidgets('images_are_checked_against_15_mb_once_prepared', (tester) async {
    // A 20 MB image is read (under 50 MB); prep that can't shrink it
    // leaves it over the desktop's 15 MB: refused on its chip.
    final sources = FakeAttachSources()
      ..nextFiles = [
        PickedAttachment(
          name: 'scan.png',
          bytes: Uint8List(20000000),
          kind: AttachKind.image,
        ),
      ];
    final desk = attachDesk(snap([]));
    await openChat(tester, desk, overrides: attachOverrides(sources));
    await tester.tap(find.byKey(ChatKeys.attach));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(ChatKeys.attachSource('files')));
    await tester.pumpAndSettle();
    expect(desk.link.sent('chat.upload'), isEmpty);
    expect(find.textContaining('Too large (max 15 MB)'), findsOneWidget);
  });
}
