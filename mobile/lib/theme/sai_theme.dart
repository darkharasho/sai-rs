import 'package:flutter/widgets.dart';

import 'tokens.g.dart';

/// The palette and type scale in use. Colours, spacing and sizes come only
/// from `tokens.g.dart` (generated from the desktop's sai-theme).
@immutable
class SaiThemeData {
  const SaiThemeData({
    required this.colors,
    this.type = const SaiType.fromAnchor(SaiType.defaultAnchor),
  });

  final SaiColors colors;
  final SaiType type;

  /// Lilex at `xs`: labels, keycaps, status, metadata.
  TextStyle get caption =>
      _mono(type.xs, (type.xs * SaiFonts.monoLineEm).roundToDouble());

  /// Lilex at `sm`: lists, chat text, inputs, buttons.
  TextStyle get body => _mono(type.sm, type.bodyLine);

  /// Plex Sans at `base`, for long explanatory text only.
  TextStyle get prose => TextStyle(
    fontFamily: SaiFonts.sans,
    fontSize: type.base,
    height: (type.base * 1.5).roundToDouble() / type.base,
    color: colors.body,
    decoration: TextDecoration.none,
  );

  /// Bold Lilex at `lg`: the one heading per screen or sheet.
  TextStyle get title => _mono(
    type.lg,
    (type.lg * SaiFonts.monoLineEm).roundToDouble(),
  ).copyWith(fontWeight: FontWeight.bold);

  TextStyle _mono(double size, double line) => TextStyle(
    fontFamily: SaiFonts.mono,
    fontSize: size,
    height: line / size,
    color: colors.fg,
    decoration: TextDecoration.none,
  );

  @override
  bool operator ==(Object other) =>
      other is SaiThemeData && other.colors == colors && other.type == type;

  @override
  int get hashCode => Object.hash(colors, type);
}

/// Hands [SaiThemeData] down the tree; read it with [SaiTheme.of].
class SaiTheme extends InheritedWidget {
  const SaiTheme({super.key, required this.data, required super.child});

  final SaiThemeData data;

  static SaiThemeData of(BuildContext context) {
    final theme = context.dependOnInheritedWidgetOfExactType<SaiTheme>();
    assert(theme != null, 'no SaiTheme above this widget');
    return theme!.data;
  }

  @override
  bool updateShouldNotify(SaiTheme oldWidget) => oldWidget.data != data;
}
