/// Picked images made fit to send before upload: at most [maxImageSide] px
/// on the longest side and under [maxImageBytes], as the desktop wants
/// them (`MAX_IMAGE_SIDE`, `MAX_IMAGE_BYTES` in
/// crates/chat/src/attachments.rs). Photos go as JPEG (quality 85, EXIF
/// orientation applied, metadata such as location dropped); PNGs
/// (screenshots) stay PNG while they fit. Decoding runs off the UI
/// isolate; HEIC, which the `image` package can't read, goes through the
/// platform's decoder.
library;

import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/foundation.dart';
import 'package:image/image.dart' as img;

import 'attachments.dart';

const maxImageSide = 2000;
const maxImageBytes = 3750000;

/// Refuse images bigger than this many pixels before decoding.
const _maxSourcePixels = 80 * 1000 * 1000;

/// Above this many pixels the `image` package (which decodes at full size)
/// hands over to the platform's decoder, which decodes straight to the
/// target size: a 48 MP photo would take ~190 MB as RGBA otherwise.
const maxPackageDecodePixels = 12 * 1000 * 1000;

const _jpegQuality = 85;

/// [p] ready to upload. An image no decoder here can read is sent as a
/// file (the desktop keeps it as is).
Future<PickedAttachment> prepareForUpload(PickedAttachment p) async {
  if (p.kind != AttachKind.image) return p;
  final out = await compute(_prepareArgs, (p.bytes, p.name));
  if (out != null) return out;
  final viaPlatform = await _viaPlatformCodec(p);
  return viaPlatform ??
      PickedAttachment(name: p.name, bytes: p.bytes, kind: AttachKind.file);
}

PickedAttachment? _prepareArgs((Uint8List, String) a) =>
    prepareImageSync(a.$1, a.$2);

/// An encoded image's pixel size from its header, or null.
(int, int)? imageSizeOf(Uint8List bytes) {
  try {
    final info = img.findDecoderForData(bytes)?.startDecode(bytes);
    if (info == null || info.width <= 0 || info.height <= 0) return null;
    return (info.width, info.height);
  } catch (_) {
    return null;
  }
}

/// [size] scaled down to fit in [maxW]×[maxH], keeping its aspect (never
/// up): thumbnails need an exact size before the image decodes, or the
/// row jumps when it does (`fit_within` on the desktop).
ui.Size fitWithin((int, int) size, double maxW, double maxH) {
  final (w, h) = (size.$1.toDouble(), size.$2.toDouble());
  final scale = math.min(1.0, math.min(maxW / w, maxH / h));
  return ui.Size(w * scale, h * scale);
}

/// The stem of [name] with [ext] in place of its extension.
String renamed(String name, String ext) {
  final dot = name.lastIndexOf('.');
  final stem = dot > 0 ? name.substring(0, dot) : name;
  return '${stem.isEmpty ? 'image' : stem}.$ext';
}

/// The work of [prepareForUpload] for what the `image` package decodes;
/// null for anything else. Synchronous: run it in an isolate.
PickedAttachment? prepareImageSync(Uint8List bytes, String name) {
  final decoder = img.findDecoderForData(bytes);
  if (decoder == null) return null;
  final info = decoder.startDecode(bytes);
  if (info == null) return null;
  if (info.width * info.height > maxPackageDecodePixels) return null;
  final png = decoder is img.PngDecoder;
  final keep = png || decoder is img.GifDecoder || decoder is img.WebPDecoder;
  // Already fine, in a format the providers take and with no camera
  // metadata to drop: as it is.
  if (keep &&
      math.max(info.width, info.height) <= maxImageSide &&
      bytes.length <= maxImageBytes) {
    return PickedAttachment(name: name, bytes: bytes, kind: AttachKind.image);
  }
  img.Image? decoded;
  try {
    decoded = decoder.decode(bytes, frame: 0);
  } catch (_) {
    return null;
  }
  if (decoded == null) return null;
  var image = img.bakeOrientation(decoded);
  image = _fit(image, maxImageSide);
  image
    ..exif = img.ExifData()
    ..iccProfile = null
    ..textData = null;
  if (png) {
    final out = img.encodePng(image, level: 6);
    if (out.length <= maxImageBytes) {
      return PickedAttachment(
        name: renamed(name, 'png'),
        bytes: out,
        kind: AttachKind.image,
      );
    }
  }
  return PickedAttachment(
    name: renamed(name, 'jpg'),
    bytes: _jpegUnder(image),
    kind: AttachKind.image,
  );
}

/// [image] scaled down so its longest side is at most [side].
img.Image _fit(img.Image image, int side) {
  final long = math.max(image.width, image.height);
  if (long <= side) return image;
  final scale = side / long;
  return img.copyResize(
    image,
    width: math.max(1, (image.width * scale).round()),
    height: math.max(1, (image.height * scale).round()),
    interpolation: img.Interpolation.average,
  );
}

/// JPEG under [maxImageBytes]: lower quality, then smaller, until it fits.
Uint8List _jpegUnder(img.Image image) {
  var src = image;
  if (src.numChannels == 4 ||
      src.hasPalette ||
      src.format != img.Format.uint8) {
    // JPEG has no alpha: on white, as a pasted image is shown.
    final rgb = img.Image(width: src.width, height: src.height);
    img.fill(rgb, color: img.ColorRgb8(255, 255, 255));
    img.compositeImage(rgb, src);
    src = rgb;
  }
  var quality = _jpegQuality;
  while (true) {
    final out = img.encodeJpg(src, quality: quality);
    if (out.length <= maxImageBytes) return out;
    if (quality > 55) {
      quality -= 15;
    } else {
      src = _fit(src, (math.max(src.width, src.height) * 0.8).round());
    }
  }
}

/// HEIC and anything else the platform decodes: at the target size,
/// then encoded like the rest. Null if it can't.
Future<PickedAttachment?> _viaPlatformCodec(PickedAttachment p) async {
  ui.ImmutableBuffer? buffer;
  ui.ImageDescriptor? desc;
  try {
    buffer = await ui.ImmutableBuffer.fromUint8List(p.bytes);
    desc = await ui.ImageDescriptor.encoded(buffer);
    if (desc.width * desc.height > _maxSourcePixels) return null;
    final long = math.max(desc.width, desc.height);
    final scale = long > maxImageSide ? maxImageSide / long : 1.0;
    final codec = await desc.instantiateCodec(
      targetWidth: math.max(1, (desc.width * scale).round()),
      targetHeight: math.max(1, (desc.height * scale).round()),
    );
    final frame = await codec.getNextFrame();
    final w = frame.image.width;
    final h = frame.image.height;
    final data = await frame.image.toByteData(
      format: ui.ImageByteFormat.rawRgba,
    );
    frame.image.dispose();
    codec.dispose();
    if (data == null) return null;
    final jpg = await compute(_encodeRgba, (data.buffer.asUint8List(), w, h));
    return PickedAttachment(
      name: renamed(p.name, 'jpg'),
      bytes: jpg,
      kind: AttachKind.image,
    );
  } catch (e) {
    debugPrint('sai attachments: no decoder for ${p.name}: $e');
    return null;
  } finally {
    desc?.dispose();
    buffer?.dispose();
  }
}

Uint8List _encodeRgba((Uint8List, int, int) a) => _jpegUnder(
  img.Image.fromBytes(
    width: a.$2,
    height: a.$3,
    bytes: a.$1.buffer,
    numChannels: 4,
    order: img.ChannelOrder.rgba,
  ),
);
