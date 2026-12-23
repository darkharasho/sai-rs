import 'dart:io';

import 'package:flutter/services.dart';

/// Load the app's bundled fonts (Lilex, IBM Plex Sans) and the Lucide
/// icon font, so goldens and screenshots render real text and icons
/// (flutter_test draws boxes for fonts it wasn't given). Run from
/// `mobile/`.
Future<void> loadAppFonts() async {
  Future<ByteData> bytes(String path) async =>
      ByteData.sublistView(await File(path).readAsBytes());
  final lilex = FontLoader('Lilex')
    ..addFont(bytes('assets/fonts/lilex/Lilex-Regular.ttf'))
    ..addFont(bytes('assets/fonts/lilex/Lilex-Bold.ttf'))
    ..addFont(bytes('assets/fonts/lilex/Lilex-Italic.ttf'));
  final plex = FontLoader('IBM Plex Sans')
    ..addFont(bytes('assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf'))
    ..addFont(bytes('assets/fonts/ibm-plex-sans/IBMPlexSans-SemiBold.ttf'));
  // A package's font goes by `packages/<package>/<family>`; the test
  // bundle carries its file.
  final lucide = FontLoader('packages/lucide_icons_flutter/Lucide')
    ..addFont(
      rootBundle.load('packages/lucide_icons_flutter/assets/lucide.ttf'),
    );
  await Future.wait([lilex.load(), plex.load(), lucide.load()]);
}
