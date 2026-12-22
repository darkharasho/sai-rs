import 'package:flutter/widgets.dart';

import 'app.dart';
import 'src/rust/frb_generated.dart';
import 'start_screen.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  await RustLib.init();
  runApp(const SaiApp(home: StartScreen()));
}
