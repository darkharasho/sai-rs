import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:sai_rs/app.dart';
import 'package:sai_rs/files/unsent_store.dart' show UnsentStore;
import 'package:sai_rs/layout/sections.dart' show UiPrefs;

import 'fake_link_api.dart';
import 'link_harness.dart';

/// The whole app as main.dart builds it (connection manager, home gate,
/// shell), over [api].
Widget shellApp(
  FakeLinkApi api, {
  List<Override> overrides = const [],
  UiPrefs? prefs,
  UnsentStore? unsent,
}) => linkApp(
  const SaiHome(),
  api: api,
  overrides: overrides,
  prefs: prefs,
  unsent: unsent,
);

/// A chat as the `workspaces` topic lists it.
Map<String, Object?> chatJson(
  String id,
  String title, {
  String status = 'idle',
  int modified = 1766400000,
  String? origin,
}) => {
  'id': id,
  'title': title,
  'status': status,
  'modified': modified,
  'origin': ?origin,
};

/// A `Workspace`.
Map<String, Object?> wsJson(
  String root,
  List<Map<String, Object?>> chats, {
  String? name,
}) => {'root': root, 'name': name ?? root.split('/').last, 'chats': chats};

/// Desktops the fake serves: each paired, with a `workspaces` snapshot on
/// every link it hands out (`notify` sends its empty snapshot by itself).
class FakeDesktops {
  FakeDesktops(this.api) {
    api.setupLink = (id, link) {
      link.topic('workspaces').snapshotOnSubscribe(workspaces[id] ?? []);
      setup?.call(id, link);
    };
  }

  final FakeLinkApi api;
  final workspaces = <String, List<Object?>>{};
  void Function(String id, FakeLink link)? setup;

  /// Pair desktop [id] ([name]) serving [ws].
  void add(String id, String name, List<Object?> ws) {
    api.paired.add(FakeLinkApi.machine(id, name));
    workspaces[id] = ws;
  }
}
