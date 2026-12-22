import 'package:flutter/widgets.dart';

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
