import 'dart:async';

import 'package:cupertino_ui/cupertino_ui.dart'
    show cupertinoTextSelectionHandleControls;
import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../kit/kit.dart';
import '../layout/screen.dart';
import '../layout/views.dart';
import '../link/connections.dart';
import '../pairing/pair_screen.dart';
import '../push/push.dart';
import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'inbox_list.dart';

export 'inbox_list.dart' show connStateLook;

abstract final class MachinesKeys {
  static const screenInfo = ValueKey('machines-screen-info');
  static ValueKey<String> notifications(String id) =>
      ValueKey('machines-notifications-$id');
}

/// The screen as the app sees it, on one line, so real numbers can be
/// read off a device: window size, padding, view padding (left, top,
/// right, bottom, in points) and iOS's status bar frame.
String screenInfo(MediaQueryData mq, NativeScreen native) {
  String n(double v) =>
      v == v.roundToDouble() ? v.toInt().toString() : v.toStringAsFixed(1);
  String ins(EdgeInsets e) =>
      'L${n(e.left)} T${n(e.top)} R${n(e.right)} B${n(e.bottom)}';
  final bar = native.statusBar;
  return [
    '${n(mq.size.width)}×${n(mq.size.height)}',
    'padding ${ins(mq.padding)}',
    'view ${ins(mq.viewPadding)}',
    if (native.safeArea case final s?) 'ios safe ${ins(s)}',
    bar == null
        ? 'status bar ?'
        : 'status bar ${n(bar.left)},${n(bar.top)} '
              '${n(bar.width)}×${n(bar.height)}',
  ].join(' · ');
}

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

/// Whether [m] gets a Notifications toggle: it serves `push`, or (while
/// there is no link to ask) it has notification settings already.
bool _showsPush(MachineConnection m, PushState push) {
  final f = m.features;
  if (f != null) return f.contains(pushFeature);
  return push.data.machines.containsKey(m.id);
}

/// "Notifications" for one computer: a checkbox row under its name.
class _NotificationsRow extends ConsumerWidget {
  const _NotificationsRow({required this.machine, required this.push});

  final MachineConnection machine;
  final PushState push;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    final on = push.isOn(machine.id);
    final note = switch (push.status) {
      PushStatus.denied => 'off in iOS settings',
      PushStatus.failed => "relay didn't answer",
      _ => null,
    };
    return Semantics(
      toggled: on,
      label: 'Notifications from ${machine.machine.name}',
      child: SaiRow(
        key: MachinesKeys.notifications(machine.id),
        title: 'Notifications',
        detail: note,
        leading: SaiIcon(
          on ? SaiIcons.boxChecked : SaiIcons.box,
          color: on ? c.accent : c.muted,
        ),
        onTap: () => unawaited(
          ref.read(pushProvider.notifier).setEnabled(machine.id, !on),
        ),
      ),
    );
  }
}

/// The paired computers: each with its connection state and path, its
/// Notifications toggle, and Forget; plus pairing a new one.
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
    final push = ref.watch(pushProvider);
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
                      for (final m in conns.machines) ...[
                        SaiRow(
                          divider: !_showsPush(m, push),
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
                        if (_showsPush(m, push))
                          _NotificationsRow(machine: m, push: push),
                      ],
                    ],
                  ),
          ),
          const Hairline(),
          // Screen info: faint, selectable, for reading a device's insets.
          Padding(
            key: MachinesKeys.screenInfo,
            padding: const EdgeInsets.fromLTRB(
              SaiSpace.m,
              SaiSpace.s,
              SaiSpace.m,
              0,
            ),
            child: SelectableRegion(
              selectionControls: switch (defaultTargetPlatform) {
                TargetPlatform.iOS ||
                TargetPlatform.android => cupertinoTextSelectionHandleControls,
                _ => emptyTextSelectionControls,
              },
              contextMenuBuilder: (context, state) =>
                  SaiSelectionMenu.of(state),
              child: Text(
                'Screen info: '
                '${screenInfo(MediaQuery.of(context), ref.watch(nativeScreenProvider))}',
                style: t.caption.copyWith(color: c.faint),
              ),
            ),
          ),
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
