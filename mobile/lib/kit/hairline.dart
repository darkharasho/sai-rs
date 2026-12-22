import 'package:flutter/widgets.dart';

import '../theme/sai_theme.dart';

/// A 1 px rule in `line` (or `lineStrong`), across its parent's width, or
/// down its height when [vertical].
class Hairline extends StatelessWidget {
  const Hairline({super.key, this.vertical = false, this.strong = false});

  final bool vertical;
  final bool strong;

  @override
  Widget build(BuildContext context) {
    final c = SaiTheme.of(context).colors;
    return SizedBox(
      width: vertical ? 1 : double.infinity,
      height: vertical ? double.infinity : 1,
      child: ColoredBox(color: strong ? c.lineStrong : c.line),
    );
  }
}
