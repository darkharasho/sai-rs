import 'package:flutter/widgets.dart';

import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';

/// A boxed shortcut hint, e.g. `⌘K`, for hardware-keyboard overlays.
class KeycapHint extends StatelessWidget {
  const KeycapHint(this.keys, {super.key});

  final String keys;

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    return DecoratedBox(
      decoration: BoxDecoration(
        border: Border.all(color: t.colors.lineStrong),
        borderRadius: BorderRadius.circular(SaiSpace.radius),
      ),
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: SaiSpace.xs),
        child: Text(
          keys,
          maxLines: 1,
          softWrap: false,
          style: t.caption.copyWith(color: t.colors.muted),
        ),
      ),
    );
  }
}
