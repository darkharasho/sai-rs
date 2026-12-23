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
    this.button = true,
    this.minHeight = SaiKit.minTouch,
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

  /// Announced as a button even with no [onTap] (then as a disabled one).
  /// Rows and chips pass false: without a handler they're just content.
  final bool button;

  /// The hit area's least height. Keep [SaiKit.minTouch] unless rows are
  /// meant to be tight (the short layout's tool rows).
  final double minHeight;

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
    final isButton = widget.button || onTap != null;
    return Semantics(
      button: isButton,
      enabled: isButton ? onTap != null : null,
      selected: widget.selected,
      label: widget.label,
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        // Inside a scroll view the tap recognizer holds tap-down until the
        // finger has rested kPressTimeout (100 ms, as on iOS), and a scroll
        // that starts first cancels it, so rows don't flash. Outside one,
        // nothing competes and the press shows at once.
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
          constraints: BoxConstraints(minHeight: widget.minHeight),
          child: Align(
            widthFactor: 1,
            child: widget.builder(context, _pressed && onTap != null),
          ),
        ),
      ),
    );
  }
}
