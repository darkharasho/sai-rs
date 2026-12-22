import 'package:flutter/widgets.dart';

import '../theme/sai_theme.dart';

/// Uppercase mono caption: the panel and section voice (`01/ CHATS`).
class SaiLabel extends StatelessWidget {
  const SaiLabel(this.text, {super.key, this.color, this.bold = false});

  final String text;

  /// Defaults to `muted`.
  final Color? color;
  final bool bold;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    return Text(
      text.toUpperCase(),
      maxLines: 1,
      softWrap: false,
      overflow: TextOverflow.ellipsis,
      style: t.caption.copyWith(
        color: color ?? t.colors.muted,
        fontWeight: bold ? FontWeight.bold : null,
      ),
    );
  }
}
