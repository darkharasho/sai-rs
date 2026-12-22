import 'package:flutter/widgets.dart';

import 'kit/kit.dart';
import 'theme/sai_theme.dart';
import 'theme/tokens.g.dart';

/// What the app shows until pairing and the inbox land: the header and an
/// empty state.
class StartScreen extends StatelessWidget {
  const StartScreen({super.key});

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    return SafeArea(
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          SizedBox(
            height: t.type.row + SaiSpace.s,
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: SaiSpace.m),
              child: Row(
                children: [
                  SaiLabel('01/', color: t.colors.accent),
                  const SizedBox(width: SaiSpace.xs),
                  const SaiLabel('machines'),
                ],
              ),
            ),
          ),
          const Hairline(),
          Expanded(
            child: Center(
              child: Text(
                'No paired desktops yet.',
                style: t.body.copyWith(color: t.colors.muted),
              ),
            ),
          ),
        ],
      ),
    );
  }
}
