import 'dart:convert';
import 'dart:io';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/layout/screen.dart';
import 'package:sai_rs/layout/shell_state.dart';
import 'package:sai_rs/link/link_api.dart';

import 'fake_link_api.dart';
import 'link_harness.dart';
import 'shell_harness.dart';

const root = '/home/u/code/app';

final fixtures = Directory('../crates/link/fixtures/v1');

Map<String, Object?> fixture(String name) =>
    jsonDecode(File('${fixtures.path}/$name.json').readAsStringSync())
        as Map<String, Object?>;

/// A fixture's `data` (events and answers) or `args` (requests).
Object? fixtureData(String name) {
  final f = fixture(name);
  return f['data'] ?? f['args'];
}

/// Desktop `d1` (named `studio`) serving project [root] with git and
/// search.
class GitDesk {
  GitDesk({
    this.features = const [...FakeLink.allFeatures, 'term', 'git', 'search'],
    Object? status,
    void Function(FakeLink)? setup,
  }) {
    desks = FakeDesktops(api)
      ..add('d1', 'studio', [
        wsJson(root, [chatJson('c1', 'fix the build')]),
      ])
      ..setup = (id, link) {
        link.hostInfo = HostInfo(
          name: 'studio',
          appVersion: '0.9.0',
          features: features,
        );
        link.reply('fs.list', {'entries': <Object?>[]});
        link.reply('canvas.list', {'canvases': <Object?>[]});
        link.reply('term.list', <Object?>[]);
        link.reply('buffer.spans', {'version': 1, 'lines': <Object?>[]});
        link.reply('git.stage', <String, Object?>{});
        link.reply('git.unstage', <String, Object?>{});
        link.reply('git.branches', fixtureData('res_git_branches'));
        link.reply('git.switch', <String, Object?>{});
        link.reply('git.diff', fixtureData('res_git_diff'));
        link.reply('git.commit', fixtureData('res_git_commit'));
        link.reply('git.pull', {'output': 'Already up to date.'});
        link.reply('git.push', {'output': 'Pushed'});
        link
            .topic('git/$root')
            .snapshotOnSubscribe(status ?? fixtureData('ev_git_snapshot'));
        setup?.call(link);
      };
  }

  final api = FakeLinkApi();
  late final FakeDesktops desks;
  final List<String> features;

  FakeLink get link => api.link('d1');
}

ProviderContainer container(WidgetTester tester) =>
    ProviderScope.containerOf(tester.element(find.byKey(ShellKeys.root)));

Future<void> openApp(
  WidgetTester tester,
  GitDesk desk, {
  List<Override> overrides = const [],
}) async {
  await tester.pumpWidget(shellApp(desk.api, overrides: overrides));
  await tester.pumpAndSettle();
  container(tester).read(shellProvider.notifier).openProject('d1', root);
  await tester.pumpAndSettle();
}

class _DuoScreen extends NativeScreenNotifier {
  @override
  NativeScreen build() => const NativeScreen(
    statusBar: Rect.fromLTWH(407, 0, 59, 230),
    safeArea: EdgeInsets.fromLTRB(0, 0, 59, 21),
  );
}

/// The Duo cover's screen (status bar and controls down the right edge).
final duoScreen = nativeScreenProvider.overrideWith(_DuoScreen.new);

/// The Duo's cover screen with its trailing rail.
void useDuo(WidgetTester tester) {
  useScreen(tester, const Size(466, 678));
  const pad = FakeViewPadding(right: 59 * 3, bottom: 21 * 3);
  tester.view.padding = pad;
  tester.view.viewPadding = pad;
  addTearDown(tester.view.resetPadding);
  addTearDown(tester.view.resetViewPadding);
  addTearDown(tester.view.resetViewInsets);
}
