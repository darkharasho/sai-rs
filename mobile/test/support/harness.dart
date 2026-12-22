import 'package:flutter/widgets.dart';
import 'package:sai_rs/theme/sai_theme.dart';
import 'package:sai_rs/theme/tokens.g.dart';

/// [child] under the dark sai-rs theme, with the text direction and media
/// query a widget test needs (no app shell).
Widget wrap(Widget child, {SaiColors colors = SaiColors.dark}) {
  return MediaQuery(
    data: const MediaQueryData(size: Size(400, 800)),
    child: Directionality(
      textDirection: TextDirection.ltr,
      child: SaiTheme(
        data: SaiThemeData(colors: colors, type: SaiType.fromAnchor(13)),
        child: Overlay(
          initialEntries: [OverlayEntry(builder: (_) => Center(child: child))],
        ),
      ),
    ),
  );
}
