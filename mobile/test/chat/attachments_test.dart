import 'dart:convert';
import 'dart:io';
import 'dart:math' as math;
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:image/image.dart' as img;
import 'package:sai_rs/chat/attach_sources.dart';
import 'package:sai_rs/chat/attachments.dart';
import 'package:sai_rs/chat/chat_data.dart' show errorText;
import 'package:sai_rs/chat/image_prep.dart';
import 'package:sai_rs/link/link_api.dart';

/// Written by the desktop's own `compose` and `split`
/// (crates/chat/src/attachments.rs, `compose_split_fixture_is_current`).
final _fixture = File('../crates/chat/fixtures/attachments.json');

List<AttachmentRef> _refs(Object? list) => [
  for (final a in list! as List)
    AttachmentRef((a as Map)['path'] as String, AttachKind.fromWire(a['kind'])),
];

void main() {
  test('compose_split_match_rust_cases', () {
    final f = jsonDecode(_fixture.readAsStringSync()) as Map;
    final compose = f['compose'] as List;
    final split = f['split'] as List;
    expect(compose, isNotEmpty);
    expect(split, isNotEmpty);
    for (final c in compose.cast<Map>()) {
      expect(
        composeAttachments(c['text'] as String, _refs(c['attachments'])),
        c['out'],
        reason: jsonEncode(c),
      );
    }
    for (final c in split.cast<Map>()) {
      final (body, atts) = splitAttachments(c['text'] as String);
      expect(body, c['body'], reason: jsonEncode(c));
      expect(atts, _refs(c['attachments']), reason: jsonEncode(c));
    }
    // And composing what was split gives the message back.
    final msg = (compose.first as Map)['out'] as String;
    final (body, atts) = splitAttachments(msg);
    expect(composeAttachments(body, atts), msg);
  });

  test('split_takes_windows_paths', () {
    final (body, atts) = splitAttachments(
      'see\n\n[Attached image: C:\\Users\\u\\AppData\\sai-rs\\shot.png]\n'
      '[Attached file: \\\\nas\\share\\a.txt]',
    );
    expect(body, 'see');
    expect(atts.map((a) => a.name), ['shot.png', 'a.txt']);
    expect(atts.first.isImage, isTrue);
  });

  test('kinds_by_extension', () {
    expect(kindOfName('IMG_1.HEIC'), AttachKind.image);
    expect(kindOfName('shot.png'), AttachKind.image);
    expect(kindOfName('notes.md'), AttachKind.file);
    expect(kindOfName('Makefile'), AttachKind.file);
  });

  group('image_prep', () {
    Uint8List noisePng(int w, int h, {bool alpha = false}) {
      final r = math.Random(1);
      final i = img.Image(width: w, height: h, numChannels: alpha ? 4 : 3);
      for (final p in i) {
        p
          ..r = r.nextInt(256)
          ..g = r.nextInt(256)
          ..b = r.nextInt(256);
        if (alpha) p.a = 128;
      }
      return img.encodePng(i, level: 1);
    }

    test('small_png_goes_as_is', () {
      final png = img.encodePng(img.Image(width: 40, height: 20));
      final out = prepareImageSync(png, 'shot.png')!;
      expect(out.bytes, png);
      expect(out.name, 'shot.png');
      expect(out.kind, AttachKind.image);
    });

    test('big_image_is_scaled_and_under_the_limit', () {
      // Noise doesn't compress: as PNG it stays too big, so JPEG.
      final out = prepareImageSync(noisePng(3000, 1500), 'screen.png')!;
      expect(out.bytes.length, lessThanOrEqualTo(maxImageBytes));
      final back = img.decodeImage(out.bytes)!;
      expect(math.max(back.width, back.height), maxImageSide);
      expect(back.width, 2000);
      expect(back.height, 1000);
      expect(out.name, 'screen.jpg');
    });

    test('flat_screenshot_stays_png_scaled', () {
      final shot = img.Image(width: 1179, height: 2556);
      img.fill(shot, color: img.ColorRgb8(20, 20, 30));
      final out = prepareImageSync(img.encodePng(shot), 'IMG_2.png')!;
      expect(out.name, 'IMG_2.png');
      final back = img.decodePng(out.bytes)!;
      expect(back.height, 2000);
    });

    test('photos_are_reencoded_without_metadata', () {
      final photo = img.Image(width: 120, height: 80)
        ..exif.imageIfd['Make'] = img.IfdValueAscii('Phone');
      final jpg = img.encodeJpg(photo);
      final out = prepareImageSync(jpg, 'IMG_3.JPG')!;
      expect(out.name, 'IMG_3.jpg');
      expect(img.decodeJpgExif(out.bytes)?.imageIfd['Make'], isNull);
    });

    test('unknown_bytes_are_not_an_image_here', () {
      expect(
        prepareImageSync(Uint8List.fromList(utf8.encode('ftypheic')), 'a.heic'),
        isNull,
      );
    });
  });

  test('error_text_words_link_errors_for_people', () {
    expect(
      errorText(
        const LinkError(LinkErrorKind.failed, 'unknown op: chat.upload'),
      ),
      'Update sai-rs on the computer to do this from the phone.',
    );
    expect(
      errorText(const LinkError(LinkErrorKind.failed, 'unknown topic')),
      'Update sai-rs on the computer to do this from the phone.',
    );
    // The computer's own words stay.
    expect(
      errorText(
        const LinkError(LinkErrorKind.failed, 'too large: files up to 25 MB'),
      ),
      'too large: files up to 25 MB',
    );
    expect(
      errorText(const LinkError(LinkErrorKind.notPaired, 'not paired')),
      "This computer doesn't know this phone any more. Pair again.",
    );
    expect(
      errorText(const LinkError(LinkErrorKind.offline)),
      "Can't reach the computer right now.",
    );
    expect(
      errorText(const LinkError(LinkErrorKind.timeout, 'request timed out')),
      "The computer didn't answer in time.",
    );
    expect(
      errorText(const LinkError(LinkErrorKind.other, 'noise: decrypt failed')),
      'Something went wrong. Try again.',
    );
    expect(errorText(StateError('x')), 'Something went wrong. Try again.');
  });

  test('big_photos_go_to_the_platform_decoder', () {
    // Over 12 MP the image package would decode at full size: not here.
    final big = img.Image(width: 4000, height: 3001);
    expect(
      prepareImageSync(img.encodeJpg(big, quality: 10), 'IMG.jpg'),
      isNull,
    );
  });
}
