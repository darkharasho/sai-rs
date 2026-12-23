import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

import 'app.dart';
import 'src/rust/frb_generated.dart';

Future<void> main() async {
  // Lets the release build's icon tree shaker subset every Lucide weight
  // the package bundles, not just the one used (does nothing at runtime).
  LucideIcons.forceCompileTimeTreeShaking();
  WidgetsFlutterBinding.ensureInitialized();
  await RustLib.init();
  runApp(const ProviderScope(child: SaiApp(home: SaiHome())));
}
