import 'package:flutter/widgets.dart';

import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'label.dart';
import 'pressable.dart';

enum SaiTone {
  /// The main action of a screen or sheet: filled amber.
  primary,

  /// Secondary actions: a hairline box.
  ghost,

  /// Destructive actions (forget, delete): red text and border.
  danger,
}

/// A control-height button with an uppercase mono label, square-ish
/// corners and no shadow. A null [onPressed] draws it faint and disabled.
class SaiButton extends StatelessWidget {
  const SaiButton({
    super.key,
    required this.label,
    required this.onPressed,
    this.tone = SaiTone.primary,
    this.haptic = false,
    this.expand = false,
  });

  final String label;
  final VoidCallback? onPressed;
  final SaiTone tone;

  /// A haptic tick on press (approve, send).
  final bool haptic;

  /// Fill the available width (sheet and form actions).
  final bool expand;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final enabled = onPressed != null;
    final (Color? fill, Color border, Color ink) = !enabled
        ? (null, c.line, c.faint)
        : switch (tone) {
            SaiTone.primary => (c.accent, c.accent, c.accentInk),
            SaiTone.ghost => (null, c.line, c.muted),
            SaiTone.danger => (null, c.red, c.red),
          };
    return SaiPressable(
      onTap: onPressed,
      haptic: haptic,
      builder: (context, pressed) => SizedBox(
        width: expand ? double.infinity : null,
        child: DecoratedBox(
          decoration: BoxDecoration(
            color: pressed
                ? (fill == null ? c.highlight : Color.lerp(fill, c.fg, 0.15))
                : fill,
            border: Border.all(color: border),
            borderRadius: BorderRadius.circular(SaiSpace.radius),
          ),
          child: SizedBox(
            height: t.type.control,
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: SaiSpace.m),
              child: Center(
                widthFactor: 1,
                child: SaiLabel(
                  label,
                  color: ink,
                  bold: tone == SaiTone.primary,
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}
