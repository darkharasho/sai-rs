import 'package:flutter/widgets.dart';

import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'label.dart';
import 'pressable.dart';

/// A filter or segment chip. Active is inverted: an `fg` block with
/// page-coloured text, the sai-rs "on" state.
class SaiChip extends StatelessWidget {
  const SaiChip({
    super.key,
    required this.label,
    required this.active,
    this.onTap,
  });

  final String label;
  final bool active;
  final VoidCallback? onTap;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    return SaiPressable(
      onTap: onTap,
      button: false,
      selected: active,
      builder: (context, pressed) => DecoratedBox(
        decoration: BoxDecoration(
          color: active ? c.fg : (pressed ? c.highlight : null),
          border: Border.all(color: active ? c.fg : c.line),
          borderRadius: BorderRadius.circular(SaiSpace.radius),
        ),
        child: SizedBox(
          height: t.type.row,
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: SaiSpace.s),
            child: Center(
              widthFactor: 1,
              child: SaiLabel(label, color: active ? c.bg : c.muted),
            ),
          ),
        ),
      ),
    );
  }
}
