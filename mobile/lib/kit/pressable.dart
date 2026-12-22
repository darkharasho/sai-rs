import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';

import 'kit.dart';

/// Tap handling shared by the kit's controls: a hit area at least
/// [SaiKit.minTouch] tall around the drawn box, the pressed state for the
/// builder, an optional haptic tick, and button semantics.
class SaiPressable extends StatefulWidget {
  const SaiPressable({
    super.key,
    required this.onTap,
    required this.builder,
    this.haptic = false,
    this.selected,
    this.label,
  });

  /// Null disables the control.
  final VoidCallback? onTap;

  /// Builds the drawn box; `pressed` is true while a finger is down.
  final Widget Function(BuildContext context, bool pressed) builder;

  /// A light impact on tap (approvals, sends).
  final bool haptic;

  /// For toggles: announced as selected or not.
  final bool? selected;

  /// Semantics label, when the box's text isn't enough.
  final String? label;

  @override
  State<SaiPressable> createState() => _SaiPressableState();
}

class _SaiPressableState extends State<SaiPressable> {
  var _pressed = false;

  void _set(bool v) {
    if (_pressed != v && mounted) setState(() => _pressed = v);
  }

  @override
  Widget build(BuildContext context) {
    final onTap = widget.onTap;
    return Semantics(
      button: true,
      enabled: onTap != null,
      selected: widget.selected,
      label: widget.label,
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTapDown: onTap == null ? null : (_) => _set(true),
        onTapCancel: () => _set(false),
        onTapUp: (_) => _set(false),
        onTap: onTap == null
            ? null
            : () {
                if (widget.haptic) HapticFeedback.lightImpact();
                onTap();
              },
        child: ConstrainedBox(
          constraints: const BoxConstraints(minHeight: SaiKit.minTouch),
          child: Align(
            widthFactor: 1,
            child: widget.builder(context, _pressed && onTap != null),
          ),
        ),
      ),
    );
  }
}
