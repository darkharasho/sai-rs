import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';

import '../kit/kit.dart';
import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';
import 'shell_state.dart';
import 'views.dart';

/// One hardware-keyboard shortcut, for the ⌘-hold overlay.
@immutable
class ShortcutHint {
  const ShortcutHint(this.keys, this.label);

  final String keys;
  final String label;
}

/// The shell's shortcuts, as sai-rs has them.
const shellShortcuts = [
  ShortcutHint('⌘N', 'new chat'),
  ShortcutHint('⌘K', 'switch project'),
  ShortcutHint('⌘1', 'chat'),
  ShortcutHint('⌘2', 'files'),
  ShortcutHint('⌘3', 'canvas'),
];

/// Hardware-keyboard shortcuts for the shell: ⌘N new chat, ⌘K switch
/// project, ⌘1–3 views. Holding ⌘ alone for [holdDelay] shows the list
/// until it is let go.
///
/// It listens on [HardwareKeyboard] rather than through focus, so the
/// shortcuts work whatever has focus (a composer, or nothing after a
/// screen change), but only while the shell's route is the top one.
class ShellShortcuts extends StatefulWidget {
  const ShellShortcuts({
    super.key,
    required this.child,
    required this.onNewChat,
    required this.onSwitch,
    required this.onView,
  });

  static const holdDelay = Duration(milliseconds: 500);

  final Widget child;
  final VoidCallback onNewChat;
  final VoidCallback onSwitch;
  final ValueChanged<SaiView> onView;

  @override
  State<ShellShortcuts> createState() => _ShellShortcutsState();
}

class _ShellShortcutsState extends State<ShellShortcuts> {
  Timer? _hold;
  var _showing = false;

  static final _metaKeys = {
    PhysicalKeyboardKey.metaLeft,
    PhysicalKeyboardKey.metaRight,
  };

  /// On Linux (GTK) the ⌘/Windows key reports as Super on the physical
  /// Meta keys; elsewhere ⌘ is Meta and Super is something else.
  static bool get _linux => defaultTargetPlatform == TargetPlatform.linux;

  static bool _isMeta(KeyEvent e) =>
      e.logicalKey == LogicalKeyboardKey.metaLeft ||
      e.logicalKey == LogicalKeyboardKey.metaRight ||
      e.logicalKey == LogicalKeyboardKey.meta ||
      (_linux &&
          (_metaKeys.contains(e.physicalKey) ||
              e.logicalKey == LogicalKeyboardKey.superKey));

  static bool get _metaDown {
    final kb = HardwareKeyboard.instance;
    return kb.isMetaPressed ||
        (_linux && kb.physicalKeysPressed.any(_metaKeys.contains));
  }

  /// The app went away (or came back) mid-hold: the key-up may never come.
  late final AppLifecycleListener _lifecycle;

  void _hide() {
    _hold?.cancel();
    _hold = null;
    if (_showing && mounted) setState(() => _showing = false);
  }

  @override
  void initState() {
    super.initState();
    HardwareKeyboard.instance.addHandler(_onKey);
    _lifecycle = AppLifecycleListener(onStateChange: (_) => _hide());
  }

  bool _onKey(KeyEvent e) {
    if (!mounted || !(ModalRoute.of(context)?.isCurrent ?? true)) {
      _hide();
      return false;
    }
    final k = e.logicalKey;
    if (_isMeta(e)) {
      if (e is KeyDownEvent) {
        _hold?.cancel();
        _hold = Timer(ShellShortcuts.holdDelay, () {
          if (mounted) setState(() => _showing = true);
        });
      } else if (e is KeyUpEvent) {
        _hide();
      }
      return false;
    }
    if (!_metaDown) {
      // ⌘ was let go somewhere we didn't hear it.
      _hide();
      return false;
    }
    if (e is! KeyDownEvent) return false;
    _hide();
    final digit = {
      LogicalKeyboardKey.digit1: 0,
      LogicalKeyboardKey.digit2: 1,
      LogicalKeyboardKey.digit3: 2,
    }[k];
    if (digit != null) {
      widget.onView(SaiView.numbered[digit]);
    } else if (k == LogicalKeyboardKey.keyN) {
      widget.onNewChat();
    } else if (k == LogicalKeyboardKey.keyK) {
      widget.onSwitch();
    } else {
      return false;
    }
    return true;
  }

  @override
  void dispose() {
    HardwareKeyboard.instance.removeHandler(_onKey);
    _lifecycle.dispose();
    _hold?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return Stack(
      children: [
        Positioned.fill(child: widget.child),
        if (_showing)
          const Positioned.fill(
            child: IgnorePointer(child: Center(child: ShortcutsPanel())),
          ),
      ],
    );
  }
}

/// The ⌘-hold list: keycaps and what they do.
class ShortcutsPanel extends StatelessWidget {
  const ShortcutsPanel({super.key});

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    return DecoratedBox(
      key: ShellKeys.shortcuts,
      decoration: BoxDecoration(
        color: c.raised,
        border: Border.all(color: c.lineStrong),
        borderRadius: BorderRadius.circular(SaiSpace.radius),
      ),
      child: Padding(
        padding: const EdgeInsets.all(SaiSpace.m),
        child: IntrinsicWidth(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              const SaiLabel('shortcuts'),
              const SizedBox(height: SaiSpace.s),
              for (final s in shellShortcuts)
                Padding(
                  padding: const EdgeInsets.symmetric(vertical: SaiSpace.xxs),
                  child: Row(
                    children: [
                      SizedBox(
                        width: 40,
                        child: Align(
                          alignment: Alignment.centerLeft,
                          child: KeycapHint(s.keys),
                        ),
                      ),
                      const SizedBox(width: SaiSpace.s),
                      SaiLabel(s.label, color: c.body),
                    ],
                  ),
                ),
            ],
          ),
        ),
      ),
    );
  }
}
