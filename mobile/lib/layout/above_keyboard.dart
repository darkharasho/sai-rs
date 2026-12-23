import 'dart:math' as math;

import 'package:flutter/widgets.dart';

/// Pads its child up by however much of it the keyboard covers, so the
/// composer (or the editor's key row) stays above it whatever sits below
/// the slot (the compact bottom strip, safe areas).
class AboveKeyboard extends StatefulWidget {
  const AboveKeyboard({super.key, required this.child});

  final Widget child;

  @override
  State<AboveKeyboard> createState() => _AboveKeyboardState();
}

class _AboveKeyboardState extends State<AboveKeyboard> {
  double _pad = 0;

  void _measure() {
    if (!mounted) return;
    final box = context.findRenderObject();
    if (box is! RenderBox || !box.hasSize) return;
    final mq = MediaQuery.of(context);
    final bottom = box.localToGlobal(Offset(0, box.size.height)).dy;
    final pad = math.max(0.0, bottom - (mq.size.height - mq.viewInsets.bottom));
    if ((pad - _pad).abs() > 0.5) setState(() => _pad = pad);
  }

  @override
  Widget build(BuildContext context) {
    // Measured after layout: where this box ends on screen.
    MediaQuery.viewInsetsOf(context);
    WidgetsBinding.instance.addPostFrameCallback((_) => _measure());
    return Padding(
      padding: EdgeInsets.only(bottom: _pad),
      child: widget.child,
    );
  }
}
