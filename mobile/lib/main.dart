import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

import 'app.dart';
import 'kit/icons.dart';
import 'layout/sections.dart';
import 'src/rust/frb_generated.dart';

Future<void> main() async {
  // Lets the release build's icon tree shaker subset every Lucide weight
  // the package bundles, not just the one used (does nothing at runtime).
  LucideIcons.forceCompileTimeTreeShaking();
  WidgetsFlutterBinding.ensureInitialized();
  registerLucideLicense();
  await RustLib.init();
  // The drawer's folded sections, before the first frame.
  final prefs = SharedUiPrefs();
  final seed = await loadSectionsSeed(prefs);
  runApp(
    ProviderScope(
      overrides: [
        uiPrefsProvider.overrideWithValue(prefs),
        sectionsSeedProvider.overrideWithValue(seed),
      ],
      child: const SaiApp(home: SaiHome()),
    ),
  );
}
