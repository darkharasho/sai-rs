/// Collapsible list sections (the compact drawer's PROJECTS, CHATS and
/// FILES, the expanded sidebar's FILES): a header with a chevron that
/// folds its list away, remembered per section across launches.
library;

import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../kit/kit.dart';
import '../theme/sai_theme.dart';
import '../theme/tokens.g.dart';

/// Small UI settings that outlive a launch. Not secrets.
abstract interface class UiPrefs {
  Future<Map<String, bool>> bools(String prefix);
  Future<void> setBool(String key, bool value);
}

/// In memory, for tests (share one to fake a relaunch).
class MemoryUiPrefs implements UiPrefs {
  final values = <String, bool>{};

  @override
  Future<Map<String, bool>> bools(String prefix) async => {
    for (final e in values.entries)
      if (e.key.startsWith(prefix)) e.key: e.value,
  };

  @override
  Future<void> setBool(String key, bool value) async => values[key] = value;
}

/// shared_preferences (NSUserDefaults on iOS).
class SharedUiPrefs implements UiPrefs {
  SharedUiPrefs();

  final _p = SharedPreferencesAsync();

  @override
  Future<Map<String, bool>> bools(String prefix) async {
    final all = await _p.getAll();
    return {
      for (final e in all.entries)
        if (e.key.startsWith(prefix) && e.value is bool)
          e.key: e.value! as bool,
    };
  }

  @override
  Future<void> setBool(String key, bool value) => _p.setBool(key, value);
}

final uiPrefsProvider = Provider<UiPrefs>((ref) => SharedUiPrefs());

enum ListSection {
  projects,
  chats,
  files,

  /// The expanded sidebar's canvas list.
  canvases,

  /// The expanded sidebar's terminal list.
  terminals,

  /// The expanded sidebar's git status.
  git;

  String get prefKey => 'sections.collapsed.$name';
}

/// The saved choices, read before the first frame (main.dart) so the
/// drawer never shows the defaults and then flips. Null: read them
/// after start (tests, or if reading failed).
final sectionsSeedProvider = Provider<Map<String, bool>?>((ref) => null);

/// Read the saved choices for [sectionsSeedProvider]; null if they can't
/// be read quickly.
Future<Map<String, bool>?> loadSectionsSeed(UiPrefs prefs) async {
  try {
    return await prefs
        .bools('sections.')
        .timeout(const Duration(milliseconds: 150));
  } catch (e) {
    debugPrint('sai sections: $e');
    return null;
  }
}

Map<ListSection, bool> _fromSaved(Map<String, bool> saved) => {
  for (final s in ListSection.values) s: ?saved[s.prefKey],
};

/// Which sections the user folded or opened. A section never touched
/// follows its default: PROJECTS folded once a project is open, the rest
/// open.
class Sections extends Notifier<Map<ListSection, bool>> {
  @override
  Map<ListSection, bool> build() {
    final seed = ref.read(sectionsSeedProvider);
    if (seed != null) return _fromSaved(seed);
    unawaited(_load());
    return const {};
  }

  Future<void> _load() async {
    try {
      final saved = await ref.read(uiPrefsProvider).bools('sections.');
      if (!ref.mounted) return;
      // A tap before the load finished wins.
      state = {..._fromSaved(saved), ...state};
    } catch (e) {
      debugPrint('sai sections: $e');
    }
  }

  static bool collapsedIn(
    Map<ListSection, bool> chosen,
    ListSection s, {
    required bool projectOpen,
  }) => chosen[s] ?? (s == ListSection.projects && projectOpen);

  void toggle(ListSection s, {required bool projectOpen}) {
    final next = !collapsedIn(state, s, projectOpen: projectOpen);
    state = {...state, s: next};
    unawaited(
      ref.read(uiPrefsProvider).setBool(s.prefKey, next).catchError((Object e) {
        debugPrint('sai sections: $e');
      }),
    );
  }
}

final sectionsProvider = NotifierProvider<Sections, Map<ListSection, bool>>(
  Sections.new,
);

/// A section's header: chevron, label, and while folded how many rows it
/// hides (`PROJECTS 4`). Tap to fold or open.
class SectionHeader extends StatelessWidget {
  const SectionHeader({
    super.key,
    required this.label,
    required this.collapsed,
    required this.onToggle,
    this.count,
  });

  final String label;
  final bool collapsed;
  final VoidCallback onToggle;

  /// Shown while folded; null when unknown.
  final int? count;

  /// A header's height: a pane header's (PaneRow).
  static double heightOf(SaiThemeData t) =>
      math.max(t.type.row + SaiSpace.s, SaiKit.minTouch);

  @override
  Widget build(BuildContext context) {
    final t = SaiTheme.of(context);
    final c = t.colors;
    return SaiPressable(
      onTap: onToggle,
      selected: !collapsed,
      label: '$label, ${collapsed ? 'folded' : 'open'}',
      builder: (context, pressed) => DecoratedBox(
        decoration: BoxDecoration(
          color: pressed ? c.highlight : null,
          border: Border(bottom: BorderSide(color: c.line)),
        ),
        // As tall as a pane header (PaneRow).
        child: SizedBox(
          height: heightOf(t),
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: SaiSpace.m),
            child: Row(
              children: [
                Expanded(
                  child: Row(
                    children: [
                      Flexible(child: SaiLabel(label)),
                      if (collapsed && count != null) ...[
                        const SizedBox(width: SaiSpace.s),
                        SaiLabel('$count', color: c.faint),
                      ],
                    ],
                  ),
                ),
                SaiIcon(
                  collapsed ? SaiIcons.chevronRight : SaiIcons.chevronDown,
                  color: c.faint,
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}
