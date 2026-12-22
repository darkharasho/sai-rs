import 'package:flutter/widgets.dart';

import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'kit.dart';

/// One list row: optional leading mark, a title that truncates, a faint
/// detail and an optional trailing widget. Selected rows get the
/// highlight fill and an amber left edge; rows are split by hairlines.
class SaiRow extends StatelessWidget {
  const SaiRow({
    super.key,
    required this.title,
    this.detail,
    this.leading,
    this.trailing,
    this.selected = false,
    this.divider = true,
    this.onTap,
  });

  final String title;
  final String? detail;
  final Widget? leading;
  final Widget? trailing;
  final bool selected;

  /// A hairline under the row.
  final bool divider;
  final VoidCallback? onTap;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    return SaiPressable(
      onTap: onTap,
      button: false,
      selected: selected,
      builder: (context, pressed) => DecoratedBox(
        decoration: BoxDecoration(
          color: selected || pressed ? c.highlight : null,
          border: Border(
            left: BorderSide(
              color: selected ? c.accent : const Color(0x00000000),
              width: 2,
            ),
            bottom: divider ? BorderSide(color: c.line) : BorderSide.none,
          ),
        ),
        child: ConstrainedBox(
          constraints: BoxConstraints(
            minHeight: t.type.row > SaiKit.minTouch
                ? t.type.row
                : SaiKit.minTouch,
          ),
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: SaiSpace.m),
            child: Row(
              children: [
                if (leading != null) ...[
                  leading!,
                  const SizedBox(width: SaiSpace.s),
                ],
                Expanded(
                  child: Text(
                    title,
                    maxLines: 1,
                    softWrap: false,
                    overflow: TextOverflow.ellipsis,
                    style: t.body.copyWith(color: selected ? c.fg : c.body),
                  ),
                ),
                if (detail != null) ...[
                  const SizedBox(width: SaiSpace.s),
                  Text(
                    detail!,
                    maxLines: 1,
                    softWrap: false,
                    style: t.caption.copyWith(color: c.faint),
                  ),
                ],
                if (trailing != null) ...[
                  const SizedBox(width: SaiSpace.s),
                  trailing!,
                ],
              ],
            ),
          ),
        ),
      ),
    );
  }
}
