import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'kit/kit.dart';
import 'link/connections.dart';
import 'pairing/pair_screen.dart';
import 'theme/sai_theme.dart';
import 'theme/tokens.g.dart';

/// The label and colour of a connection state.
(String, Color) connStateLook(ConnState s, SaiColors c) => switch (s) {
  ConnState.connecting => ('connecting', c.muted),
  ConnState.lan => ('lan', c.green),
  ConnState.relay => ('relay', c.accent),
  ConnState.offline => ('offline', c.faint),
  ConnState.notPaired => ('not paired', c.red),
};

/// Home until the inbox lands (Task 6): the paired computers with their
/// connection state, and pairing.
class StartScreen extends ConsumerWidget {
  const StartScreen({super.key});

  void _pair(BuildContext context) => Navigator.of(context).push(
    PageRouteBuilder<void>(pageBuilder: (context, _, _) => const PairScreen()),
  );

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final t = SaiTheme.of(context);
    final conns = ref.watch(connectionsProvider);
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
            child: !conns.loaded || conns.machines.isEmpty
                ? Center(
                    child: Text(
                      !conns.loaded
                          ? ''
                          : conns.loadFailed
                          ? "Couldn't read paired computers."
                          : 'No paired computers yet.',
                      style: t.body.copyWith(color: t.colors.muted),
                    ),
                  )
                : ListView(
                    children: [
                      for (final m in conns.machines)
                        SaiRow(
                          title: m.machine.name,
                          trailing: Builder(
                            builder: (context) {
                              final (label, color) = connStateLook(
                                m.state,
                                t.colors,
                              );
                              return SaiLabel(label, color: color);
                            },
                          ),
                        ),
                    ],
                  ),
          ),
          const Hairline(),
          Padding(
            padding: const EdgeInsets.all(SaiSpace.m),
            child: SaiButton(
              label: 'pair a computer',
              expand: true,
              onPressed: () => _pair(context),
            ),
          ),
        ],
      ),
    );
  }
}
