import 'dart:async';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../kit/kit.dart';
import '../layout/views.dart';
import '../link/connections.dart';
import '../pairing/pair_screen.dart';
import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'inbox_list.dart';

export 'inbox_list.dart' show connStateLook;

/// Push the machines screen.
Future<void> showMachines(BuildContext context) => Navigator.of(context).push(
  PageRouteBuilder<void>(
    pageBuilder: (context, _, _) => const MachinesScreen(),
  ),
);

/// Push pairing.
Future<void> showPairing(BuildContext context) => Navigator.of(context).push(
  PageRouteBuilder<void>(pageBuilder: (context, _, _) => const PairScreen()),
);

/// The paired computers: each with its connection state and path, and
/// Forget; plus pairing a new one.
class MachinesScreen extends ConsumerWidget {
  const MachinesScreen({super.key});

  Future<void> _forget(
    BuildContext context,
    WidgetRef ref,
    MachineConnection m,
  ) async {
    final ok = await showSaiSheet<bool>(
      context,
      (context) => SaiSheet(
        title: 'forget',
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          mainAxisSize: MainAxisSize.min,
          children: [
            Text(
              "Forget ${m.machine.name}? You'll need to pair again.",
              style: SaiTheme.of(context).body,
            ),
            const SizedBox(height: SaiSpace.m),
            Row(
              children: [
                Expanded(
                  child: SaiButton(
                    label: 'cancel',
                    tone: SaiTone.ghost,
                    expand: true,
                    onPressed: () => Navigator.of(context).pop(false),
                  ),
                ),
                const SizedBox(width: SaiSpace.s),
                Expanded(
                  child: SaiButton(
                    key: const ValueKey('confirm-forget'),
                    label: 'forget',
                    tone: SaiTone.danger,
                    expand: true,
                    onPressed: () => Navigator.of(context).pop(true),
                  ),
                ),
              ],
            ),
          ],
        ),
      ),
    );
    if (ok != true) return;
    try {
      await ref.read(connectionsProvider.notifier).forget(m.id);
    } catch (e) {
      debugPrint('sai link: forget failed: $e');
    }
  }

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final conns = ref.watch(connectionsProvider);
    final canClose = Navigator.of(context).canPop();
    return SafeArea(
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          PaneRow(
            children: [
              SaiLabel('01/', color: c.accent),
              const SizedBox(width: SaiSpace.xs),
              const Expanded(child: SaiLabel('machines')),
              if (canClose)
                SaiPressable(
                  label: 'Close',
                  onTap: () => Navigator.of(context).maybePop(),
                  builder: (context, pressed) =>
                      SaiLabel('close', color: pressed ? c.fg : c.muted),
                ),
            ],
          ),
          const Hairline(),
          Expanded(
            child: conns.machines.isEmpty
                ? Center(
                    child: Text(
                      !conns.loaded
                          ? ''
                          : conns.loadFailed
                          ? "Couldn't read paired computers."
                          : 'No paired computers yet.',
                      style: t.body.copyWith(color: c.muted),
                    ),
                  )
                : ListView(
                    children: [
                      for (final m in conns.machines)
                        SaiRow(
                          title: m.machine.name,
                          trailing: Row(
                            mainAxisSize: MainAxisSize.min,
                            children: [
                              ConnTag(m.state),
                              const SizedBox(width: SaiSpace.m),
                              SaiPressable(
                                key: ValueKey('forget-${m.id}'),
                                label: 'Forget ${m.machine.name}',
                                onTap: () =>
                                    unawaited(_forget(context, ref, m)),
                                builder: (context, pressed) => SaiLabel(
                                  'forget',
                                  color: pressed ? c.fg : c.red,
                                ),
                              ),
                            ],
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
              onPressed: () => unawaited(showPairing(context)),
            ),
          ),
        ],
      ),
    );
  }
}
