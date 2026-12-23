import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'inbox/inbox_data.dart';
import 'layout/sai_scaffold.dart';
import 'link/connections.dart';
import 'pairing/pair_screen.dart';
import 'push/push.dart';
import 'theme/sai_theme.dart';
import 'theme/tokens.g.dart';

/// The app root: a bare [WidgetsApp] (no Material or Cupertino app) in
/// sai-rs colours, dark or light with the system.
class SaiApp extends StatelessWidget {
  const SaiApp({
    super.key,
    required this.home,
    this.anchor = SaiType.defaultAnchor,
  });

  final Widget home;

  /// The type scale's anchor, in px (the desktop's `ui.font_size`).
  final double anchor;

  @override
  Widget build(BuildContext context) {
    return WidgetsApp(
      title: 'sai-rs',
      color: SaiColors.dark.accent,
      debugShowCheckedModeBanner: false,
      home: home,
      pageRouteBuilder: <T>(RouteSettings settings, WidgetBuilder builder) =>
          PageRouteBuilder<T>(
            settings: settings,
            pageBuilder: (context, _, _) => builder(context),
          ),
      builder: (context, child) {
        final dark =
            MediaQuery.platformBrightnessOf(context) == Brightness.dark;
        final data = SaiThemeData(
          colors: dark ? SaiColors.dark : SaiColors.light,
          type: SaiType.fromAnchor(anchor),
        );
        return SaiTheme(
          data: data,
          child: DefaultTextStyle(
            style: data.body,
            child: ColoredBox(
              color: data.colors.bg,
              child: child ?? const SizedBox.shrink(),
            ),
          ),
        );
      },
    );
  }
}

/// The app's home, as main.dart builds it: the connection manager and
/// notifications around the [HomeGate].
class SaiHome extends StatelessWidget {
  const SaiHome({super.key});

  @override
  Widget build(BuildContext context) =>
      const LinkLifecycle(child: PushLifecycle(child: HomeGate()));
}

/// Pairing on first run (no paired computers), else the shell. Pairing
/// stays up until its DONE, so the "Paired with ..." step shows.
class HomeGate extends ConsumerStatefulWidget {
  const HomeGate({super.key});

  @override
  ConsumerState<HomeGate> createState() => _HomeGateState();
}

class _HomeGateState extends ConsumerState<HomeGate> {
  var _pairing = false;

  @override
  Widget build(BuildContext context) {
    final conns = ref.watch(connectionsProvider);
    // Keep the inbox's subscriptions up whichever screen is in front.
    ref.watch(inboxProvider.select((_) => null));
    if (!conns.loaded) return const SizedBox.expand();
    // Sticky: set while building, cleared only by DONE.
    if (conns.machines.isEmpty && !conns.loadFailed) _pairing = true;
    if (_pairing) {
      return PairScreen(onDone: () => setState(() => _pairing = false));
    }
    return const SaiScaffold();
  }
}
