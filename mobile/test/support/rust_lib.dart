import 'dart:io';

import 'package:flutter_rust_bridge/flutter_rust_bridge_for_generated_io.dart';
import 'package:sai_rs/src/rust/frb_generated.dart';

/// Loads crates/link-mobile built for this host (`cargo build -p
/// sai-link-mobile`), from `$CARGO_TARGET_DIR` or the workspace's target/,
/// or the file named by `SAI_LINK_MOBILE_LIB`. `flutter test` runs from
/// mobile/.
Future<void> initRustForTests() async {
  final env = Platform.environment;
  final targets = [?env['CARGO_TARGET_DIR'], '../target'];
  final candidates = [
    ?env['SAI_LINK_MOBILE_LIB'],
    for (final t in targets) ...[
      '$t/debug/libsai_link_mobile.so',
      '$t/release/libsai_link_mobile.so',
    ],
  ];
  final path = candidates.firstWhere(
    (p) => File(p).existsSync(),
    orElse: () => throw StateError(
      'no libsai_link_mobile.so: run `cargo build -p sai-link-mobile` '
      'at the repo root (tried ${candidates.join(', ')})',
    ),
  );
  await RustLib.init(externalLibrary: ExternalLibrary.open(path));
}
