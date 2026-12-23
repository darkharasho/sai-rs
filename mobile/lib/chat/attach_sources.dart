/// Where attachments come from: the photo library, the camera, the
/// clipboard and the Files app. A provider, so tests swap in a fake.
library;

import 'package:file_picker/file_picker.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:image_picker/image_picker.dart';

import 'attachments.dart';
import 'image_prep.dart' show maxImageSide;

/// At most this many photos per pick.
const maxPhotosPerPick = 10;

abstract interface class AttachSources {
  /// The camera can be offered (a phone).
  bool get hasCamera;

  /// Photos from the library (several). Empty if the user cancelled.
  Future<List<PickedAttachment>> photos();

  /// A photo taken now; empty if cancelled.
  Future<List<PickedAttachment>> camera();

  /// Any files from the Files app.
  Future<List<PickedAttachment>> files();

  /// The clipboard holds an image. Asks without reading it, so iOS shows
  /// no paste prompt.
  Future<bool> clipboardHasImage();

  /// The clipboard's image (iOS asks the user first), or null.
  Future<PickedAttachment?> clipboardImage();
}

/// File extensions sent as images (they go through `image_prep.dart`).
const _imageExts = {
  'png',
  'jpg',
  'jpeg',
  'gif',
  'webp',
  'heic',
  'heif',
  'bmp',
  'tif',
  'tiff',
};

AttachKind kindOfName(String name) {
  final dot = name.lastIndexOf('.');
  final ext = dot < 0 ? '' : name.substring(dot + 1).toLowerCase();
  return _imageExts.contains(ext) ? AttachKind.image : AttachKind.file;
}

/// image_picker for photos and the camera (iOS's own picker: no access to
/// the whole library needed), file_picker for the Files app, and the
/// runner's `sai/clipboard` channel (ios/Runner/AppDelegate.swift) for
/// pasting.
class PlatformAttachSources implements AttachSources {
  const PlatformAttachSources();

  static const _clipboard = MethodChannel('sai/clipboard');
  static const _side = maxImageSide * 1.0;

  @override
  bool get hasCamera =>
      !kIsWeb &&
      (defaultTargetPlatform == TargetPlatform.iOS ||
          defaultTargetPlatform == TargetPlatform.android);

  Future<List<PickedAttachment>> _read(List<XFile> files) async => [
    for (final f in files)
      PickedAttachment(
        name: f.name,
        bytes: await f.readAsBytes(),
        kind: AttachKind.image,
      ),
  ];

  @override
  Future<List<PickedAttachment>> photos() async => _read(
    await ImagePicker().pickMultiImage(
      // Scaled on the phone's side already: a 48 MP photo never reaches
      // Dart whole.
      maxWidth: _side,
      maxHeight: _side,
      limit: maxPhotosPerPick,
      requestFullMetadata: false,
    ),
  );

  @override
  Future<List<PickedAttachment>> camera() async {
    final f = await ImagePicker().pickImage(
      source: ImageSource.camera,
      maxWidth: _side,
      maxHeight: _side,
      requestFullMetadata: false,
    );
    return f == null ? const [] : _read([f]);
  }

  @override
  Future<List<PickedAttachment>> files() async {
    final picked = await FilePicker.pickFiles();
    return [
      for (final f in picked)
        await readPicked(
          name: f.name,
          kind: kindOfName(f.name),
          // Known without reading it: too large stays unread.
          size: f.lengthSync() ?? await f.length(),
          read: f.readAsBytes,
        ),
    ];
  }

  @override
  Future<bool> clipboardHasImage() async {
    try {
      return await _clipboard.invokeMethod<bool>('hasImage') ?? false;
    } on MissingPluginException {
      return false;
    } on PlatformException {
      return false;
    }
  }

  @override
  Future<PickedAttachment?> clipboardImage() async {
    try {
      final r = await _clipboard.invokeMapMethod<String, Object?>('image');
      final data = r?['data'];
      if (data is! Uint8List || data.isEmpty) return null;
      final ext = r?['ext'] is String ? r!['ext']! as String : 'png';
      return PickedAttachment(
        name: 'pasted.$ext',
        bytes: data,
        kind: AttachKind.image,
      );
    } on MissingPluginException {
      return null;
    } on PlatformException {
      return null;
    }
  }
}

final attachSourcesProvider = Provider<AttachSources>(
  (ref) => const PlatformAttachSources(),
);
