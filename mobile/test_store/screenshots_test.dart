// App Store screenshots, rendered by the real app over a fake link (no
// Rust, no network) with the bundled fonts. Not part of `flutter test`
// (it lives outside test/); run tool/store-screenshots.sh. Writes
// store/screenshots/<device>-<n>-<name>.png at Apple's pixel sizes.
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data' show BytesBuilder;
import 'dart:ui' as ui;

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/chat/chat_data.dart' show ProjectKey;
import 'package:sai_rs/files/files_data.dart';
import 'package:sai_rs/layout/shell_state.dart';
import 'package:sai_rs/pairing/pair_screen.dart';

import '../test/support/fake_link_api.dart';
import '../test/support/link_harness.dart';
import '../test/support/shell_harness.dart';

/// A store device: its pixel size, scale and safe-area insets (points).
class Device {
  const Device(this.name, this.pixels, this.ratio, this.top, this.bottom);

  final String name;
  final Size pixels;
  final double ratio;
  final double top;
  final double bottom;

  Size get logical => pixels / ratio;
}

/// iPhone 6.9" (16 Pro Max class) and iPad 13" (M4) in portrait.
const devices = [
  Device('iphone-6.9', Size(1320, 2868), 3, 62, 34),
  Device('ipad-13', Size(2064, 2752), 2, 24, 20),
];

const root = '/home/dev/code/sai-rs';
const famchat = '/home/dev/code/famchat';
const filePath = 'crates/link/src/backoff.rs';
const relayPath = 'crates/link/src/relay.rs';

Future<void> _loadFonts() async {
  Future<ByteData> bytes(String path) async =>
      ByteData.sublistView(await File(path).readAsBytes());
  final lilex = FontLoader('Lilex')
    ..addFont(bytes('assets/fonts/lilex/Lilex-Regular.ttf'))
    ..addFont(bytes('assets/fonts/lilex/Lilex-Bold.ttf'))
    ..addFont(bytes('assets/fonts/lilex/Lilex-Italic.ttf'));
  final plex = FontLoader('IBM Plex Sans')
    ..addFont(bytes('assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf'))
    ..addFont(bytes('assets/fonts/ibm-plex-sans/IBMPlexSans-SemiBold.ttf'));
  await Future.wait([lilex.load(), plex.load()]);
}

// ---------------------------------------------------------------------------
// Fake content.

/// Files the fake computer serves, by path. Lines stay within 42
/// columns so nothing is cut off in the iPad's centre pane.
const _files = {
  filePath: r'''//! Reconnect backoff for the relay link.

use std::time::Duration;

use rand::{rng, Rng};

/// Waits between reconnect attempts:
/// doubles up to `max`, with jitter,
/// and starts over after a handshake.
#[derive(Debug, Clone)]
pub struct Backoff {
    base: Duration,
    max: Duration,
    attempt: u32,
}

impl Backoff {
    pub const fn new(
        base: Duration,
        max: Duration,
    ) -> Self {
        Self { base, max, attempt: 0 }
    }

    /// The wait before the next attempt.
    pub fn wait(&mut self) -> Duration {
        let n = self.attempt.min(6);
        self.attempt += 1;
        let exp = self.base * 2u32.pow(n);
        let capped = exp.min(self.max);
        let mut r = rng();
        let f = r.random_range(1.0..1.25);
        capped.mul_f64(f)
    }

    /// A handshake went through: the next
    /// drop starts from `base` again.
    pub fn reset(&mut self) {
        self.attempt = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_starts_over() {
        let s = Duration::from_secs;
        let mut b =
            Backoff::new(s(1), s(30));
        for _ in 0..5 {
            b.wait();
        }
        b.reset();
        assert!(b.wait() < s(2));
    }
}
''',
  relayPath: r'''//! The relay leg of a link: dial, serve,
//! and dial again when the relay drops.

use std::time::Duration;

use tokio::time::sleep;
use tracing::warn;

use crate::backoff::Backoff;
use crate::session::{serve, Dialer};

/// First retry after 250 ms.
const BASE: Duration =
    Duration::from_millis(250);
/// Never wait longer than this.
const MAX: Duration =
    Duration::from_secs(30);

pub async fn run(mut dialer: Dialer) {
    let mut b = Backoff::new(BASE, MAX);
    loop {
        match dialer.handshake().await {
            Ok(session) => {
                b.reset();
                serve(session).await;
            }
            Err(e) => {
                warn!("relay: {e}");
                let w = b.wait();
                sleep(w).await;
            }
        }
    }
}
''',
};

const _keywords = {
  'use', 'pub', 'struct', 'impl', 'fn', 'let', 'mut', 'const', 'for', //
  'in', 'mod', 'self', 'Self', 'super', 'as', 'return', 'if', 'else',
  'match', 'crate', 'u32', 'u64', 'loop', 'async', 'await',
};

/// Rough Rust highlighting, in the desktop's span shape
/// (`[start, end, category]`, char columns).
List<List<Object>> _spansOf(String line) {
  final out = <List<Object>>[];
  final re = RegExp(
    r'(?<comment>//.*$)|(?<attr>#\[[^\]]*\])|(?<str>"(?:[^"\\]|\\.)*")'
    r'|(?<num>\b\d+\b)|(?<id>[A-Za-z_][A-Za-z0-9_]*!?)'
    r'|(?<op>->|=>|::|[+\-*/<>=&|]+)|(?<punct>[{}()\[\];,.])',
  );
  for (final m in re.allMatches(line)) {
    String? kind;
    if (m.namedGroup('comment') != null) {
      kind = 'comment';
    } else if (m.namedGroup('attr') != null) {
      kind = 'attribute';
    } else if (m.namedGroup('str') != null) {
      kind = 'string';
    } else if (m.namedGroup('num') != null) {
      kind = 'number';
    } else if (m.namedGroup('id') case final id?) {
      final next = m.end < line.length ? line[m.end] : '';
      if (_keywords.contains(id)) {
        kind = 'keyword';
      } else if (id.endsWith('!') || next == '(') {
        kind = 'function';
      } else if (id[0].toUpperCase() == id[0] && id[0] != '_') {
        kind = 'type';
      } else if (m.start > 0 && line[m.start - 1] == '.') {
        kind = 'property';
      }
    } else if (m.namedGroup('op') != null) {
      kind = 'operator';
    } else if (m.namedGroup('punct') != null) {
      kind = 'punctuation';
    }
    if (kind != null) out.add([m.start, m.end, kind]);
  }
  return out;
}

const _canvas = '''# Relay reconnect

The phone drops off the relay after the laptop sleeps and never comes back. Plan for the fix, ticked off as it lands.

## Find it
- [x] reproduce with the lid closed
- [x] log every reconnect attempt
- [x] backoff never resets after a handshake

## Fix
- [x] reset the backoff on a good handshake
- [x] cap the wait at 30 s, with jitter
- [ ] resubscribe topics after a reconnect
- [ ] keep queued sends across the drop

## Check
- [x] unit test: reset starts over
- [ ] test on LAN and on the relay
- [ ] leave the phone paired overnight

## Ship
- [ ] note it in the changelog
- [ ] tag v0.7.1
''';

const _releaseNotes = '''# Release notes: v0.7.1

Phone and desktop ship together from one tag.

## Phone
- [x] fuzzy file search in the files view
- [x] the relay reconnects after the computer sleeps
- [ ] queued messages survive a dropped link
- [ ] canvas ticks show who ticked them

## Desktop
- [x] fs.search for the phone
- [x] faster startup on Windows
- [ ] theme tokens tidied

## Before tagging
- [x] cargo clippy --all-targets
- [x] flutter test
- [ ] App Store screenshots
- [ ] changelog
''';

Map<String, Object?> _tool(
  String id,
  String name,
  Map<String, Object?> input,
  String output, {
  String status = 'done',
}) => {
  'kind': 'tool',
  'value': {
    'id': id,
    'name': name,
    'input': input,
    'output': output,
    'status': status,
  },
};

/// The open chat, mid-turn: tools ran, the reply came in and an edit
/// waits for approval while the turn keeps working.
final _chat = {
  'header': {
    'chat_id': 'c1',
    'provider': 'claude',
    'project': root,
    'created': 1766400000,
  },
  'items': [
    {
      'kind': 'user',
      'value':
          'the phone drops off the relay after the laptop sleeps and '
          'never reconnects. find out why',
    },
    {
      'kind': 'thinking',
      'value': 'Look at how the link retries.\nCheck Backoff in the relay.',
    },
    _tool('t1', 'Read', {'file_path': filePath}, 'pub struct Backoff {'),
    _tool('t2', 'Read', {'file_path': relayPath}, 'pub async fn run('),
    _tool(
      't3',
      'Bash',
      {'command': 'cargo test -p link reconnect'},
      'test relay::reconnect_after_sleep ... FAILED',
      status: 'failed',
    ),
    {
      'kind': 'assistant',
      'value':
          'Found it. `Backoff::reset` is never called after a handshake, '
          'so after a long sleep every retry waits the **full 30 s cap** '
          'and the relay drops the idle session first.\n\n'
          '```\nOk(session) => {\n    b.reset();\n```\n\n'
          '- reset the backoff on a good handshake\n'
          '- resubscribe the open topics',
    },
    {
      'kind': 'approval',
      'value': {
        'id': 'a1',
        'title': 'Edit relay.rs',
        'detail':
            'crates/link/src/relay.rs: call b.reset() after the '
            'handshake',
        'state': 'pending',
      },
    },
  ],
  'first_index': 0,
  'working': true,
  'queued': ['then run clippy'],
};

/// Chat c2, waiting on a command approval.
final _chat2 = {
  'header': {
    'chat_id': 'c2',
    'provider': 'claude',
    'project': root,
    'created': 1766400000,
  },
  'items': [
    {
      'kind': 'user',
      'value':
          'add fuzzy file search to the files view on the phone. keep it '
          'fast on big repos',
    },
    _tool('t0', 'Glob', {'pattern': 'mobile/lib/files/*.dart'}, '4 files'),
    _tool('t1', 'Read', {
      'file_path': 'mobile/lib/files/files_data.dart',
    }, 'class FileTree'),
    _tool('t2', 'Read', {'file_path': 'crates/link/src/fs.rs'}, 'pub fn list('),
    {
      'kind': 'assistant',
      'value':
          'The tree lists one folder at a time, so the phone can\'t search '
          'files it hasn\'t opened. Plan:\n\n'
          '- add an `fs.search` op on the computer that walks the project '
          'once and keeps the paths\n'
          '- score them with **nucleo-matcher** (the matcher Helix uses)\n'
          '- send the top 50 back; the phone shows them as you type\n\n'
          'First the dependency:',
    },
    {
      'kind': 'approval',
      'value': {
        'id': 'a2',
        'title': 'Run cargo add',
        'detail': 'cargo add nucleo-matcher -p link',
        'state': 'pending',
      },
    },
  ],
  'first_index': 0,
  'working': false,
  'queued': <String>[],
};

/// One computer on the LAN ("studio") with two projects, and one
/// reached through the relay ("workstation").
FakeLinkApi _desk() {
  final api = FakeLinkApi();
  FakeDesktops(api)
    ..add('d1', 'studio', [
      wsJson(root, [
        chatJson(
          'c1',
          'fix the relay reconnect',
          status: 'working',
          modified: 500,
        ),
        chatJson(
          'c2',
          'add file search to the phone',
          status: 'waiting',
          modified: 400,
        ),
        chatJson('c3', 'tidy the theme tokens', modified: 300),
        chatJson(
          'c4',
          'faster startup on Windows',
          status: 'background',
          modified: 250,
        ),
      ]),
      wsJson(famchat, [
        chatJson(
          'f1',
          'push notifications for replies',
          modified: 200,
          origin: 'Phone',
        ),
        chatJson('f2', 'flaky login test on CI', modified: 100),
        chatJson('f3', 'dark mode for the settings page', modified: 50),
      ]),
    ])
    ..add('d2', 'workstation', [
      wsJson('/home/dev/code/site', [
        chatJson('w1', 'docs for the pairing flow', modified: 40),
        chatJson('w2', 'compress the screenshots', modified: 30),
      ]),
    ])
    ..setup = (id, l) {
      if (id == 'd2') l.path = 'relay';
      l.topic('chat/c1').snapshotOnSubscribe(_chat);
      l.topic('chat/c2').snapshotOnSubscribe(_chat2);
      l.on('fs.list', (args) {
        final path = (args! as Map)['path'] as String? ?? '';
        List<Object?> entries(List<(String, String)> e) => [
          for (final (name, kind) in e)
            {'name': name, 'kind': kind, 'size': 0, 'modified': 0},
        ];
        return {
          'entries': switch (path) {
            '' => entries([
              ('crates', 'dir'),
              ('docs', 'dir'),
              ('mobile', 'dir'),
              ('Cargo.toml', 'file'),
              ('README.md', 'file'),
            ]),
            'crates' => entries([
              ('app', 'dir'),
              ('link', 'dir'),
              ('theme', 'dir'),
            ]),
            'crates/link' => entries([
              ('fixtures', 'dir'),
              ('src', 'dir'),
              ('Cargo.toml', 'file'),
            ]),
            'crates/link/src' => entries([
              ('backoff.rs', 'file'),
              ('fs.rs', 'file'),
              ('lib.rs', 'file'),
              ('relay.rs', 'file'),
              ('session.rs', 'file'),
            ]),
            _ => <Object?>[],
          },
        };
      });
      for (final MapEntry(key: path, value: text) in _files.entries) {
        final lines = text.split('\n');
        l.topic('buffer/$root/$path').snapshotOnSubscribe({
          'path': '$root/$path',
          'version': 1,
          'lines': lines.length,
          'language': 'Rust',
          'text': text,
        });
      }
      l.on('buffer.spans', (args) {
        final a = args! as Map;
        final lines = _files[a['path']]!.split('\n');
        final from = a['from'] as int;
        final to = (a['to'] as int).clamp(from, lines.length);
        return {
          'version': 1,
          'lines': [for (var i = from; i < to; i++) _spansOf(lines[i])],
        };
      });
      l.reply('canvas.list', {
        'canvases': [
          {'name': 'relay-reconnect', 'modified': 1766400000},
          {'name': 'release-notes', 'modified': 1766300000},
        ],
      });
      l.topic('canvas/$root/relay-reconnect').snapshotOnSubscribe({
        'text': _canvas,
      });
      l.topic('canvas/$root/release-notes').snapshotOnSubscribe({
        'text': _releaseNotes,
      });
    };
  return api;
}

// ---------------------------------------------------------------------------
// Rendering.

void _useDevice(WidgetTester tester, Device d) {
  tester.platformDispatcher.platformBrightnessTestValue = Brightness.dark;
  addTearDown(tester.platformDispatcher.clearPlatformBrightnessTestValue);
  useScreen(tester, d.logical, ratio: d.ratio);
  final pad = FakeViewPadding(top: d.top * d.ratio, bottom: d.bottom * d.ratio);
  tester.view.padding = pad;
  tester.view.viewPadding = pad;
}

Future<void> _shot(WidgetTester tester, Device d, int n, String name) async {
  await tester.pump(const Duration(milliseconds: 300));
  await tester.pumpAndSettle();
  final element = find.byType(WidgetsApp).evaluate().single;
  await tester.runAsync(() async {
    final image = await captureImage(element);
    expect(image.width, d.pixels.width.toInt());
    expect(image.height, d.pixels.height.toInt());
    final rgba = await image.toByteData(format: ui.ImageByteFormat.rawRgba);
    final png = _opaquePng(
      rgba!.buffer.asUint8List(),
      image.width,
      image.height,
    );
    image.dispose();
    final out = File('store/screenshots/${d.name}-$n-$name.png');
    out.parent.createSync(recursive: true);
    out.writeAsBytesSync(png);
  });
}

/// [rgba] as an 8-bit RGB PNG: the App Store turns down screenshots
/// with an alpha channel.
Uint8List _opaquePng(Uint8List rgba, int width, int height) {
  final raw = Uint8List(height * (1 + width * 3));
  var o = 0;
  for (var y = 0; y < height; y++) {
    raw[o++] = 0; // filter: none
    var i = y * width * 4;
    for (var x = 0; x < width; x++, i += 4) {
      raw[o++] = rgba[i];
      raw[o++] = rgba[i + 1];
      raw[o++] = rgba[i + 2];
    }
  }
  final out = BytesBuilder();
  void chunk(String type, List<int> data) {
    final body = [...ascii.encode(type), ...data];
    out
      ..add(_u32(data.length))
      ..add(body)
      ..add(_u32(_crc32(body)));
  }

  out.add(const [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
  chunk('IHDR', [..._u32(width), ..._u32(height), 8, 2, 0, 0, 0]);
  chunk('IDAT', ZLibCodec(level: 9).encode(raw));
  chunk('IEND', const []);
  return out.toBytes();
}

List<int> _u32(int v) => [
  v >> 24 & 0xff,
  v >> 16 & 0xff,
  v >> 8 & 0xff,
  v & 0xff,
];

final _crcTable = List<int>.generate(256, (n) {
  var c = n;
  for (var k = 0; k < 8; k++) {
    c = c & 1 != 0 ? 0xEDB88320 ^ (c >> 1) : c >> 1;
  }
  return c;
});

int _crc32(List<int> bytes) {
  var c = 0xFFFFFFFF;
  for (final b in bytes) {
    c = _crcTable[(c ^ b) & 0xff] ^ (c >> 8);
  }
  return c ^ 0xFFFFFFFF;
}

ProviderContainer _container(WidgetTester tester) =>
    ProviderScope.containerOf(tester.element(find.byKey(ShellKeys.root)));

Shell _shell(WidgetTester tester) =>
    _container(tester).read(shellProvider.notifier);

/// The app with both computers connected and c2's approval notified.
Future<FakeLinkApi> _app(WidgetTester tester, Device d) async {
  _useDevice(tester, d);
  final api = _desk();
  await tester.pumpWidget(shellApp(api));
  await tester.pumpAndSettle();
  api.link('d1').topic('notify').event({
    'kind': 'approval',
    'project': root,
    'chat_id': 'c2',
    'title': 'add file search to the phone',
    'message': 'Run: cargo add nucleo-matcher',
  });
  await tester.pumpAndSettle();
  return api;
}

/// Open chat [chatId] (on the iPad it sits beside the centre pane).
Future<void> _openChat(WidgetTester tester, String chatId) async {
  _shell(tester).openChat('d1', root, chatId);
  await tester.pumpAndSettle();
}

/// Open the tree down to crates/link/src (the iPad's sidebar shows it).
Future<void> _expandTree(WidgetTester tester) async {
  final tree = _container(tester)
      .read(fileTreeProvider(const ProjectKey('d1', root)).notifier);
  for (final p in ['crates', 'crates/link', 'crates/link/src']) {
    tree.toggle(p);
    await tester.pumpAndSettle();
  }
}

void main() {
  setUpAll(_loadFonts);

  test('sources_fit_the_ipad_centre_pane', () {
    for (final text in _files.values) {
      for (final line in text.split('\n')) {
        expect(line.length, lessThanOrEqualTo(42), reason: line);
      }
    }
  });

  for (final d in devices) {
    final tablet = d.name.startsWith('ipad');

    testWidgets('${d.name} inbox', (tester) async {
      await _app(tester, d);
      if (tablet) {
        await _openChat(tester, 'c2');
        _shell(tester).openCanvas('release-notes');
      }
      await _shot(tester, d, 1, 'inbox');
    });

    testWidgets('${d.name} chat', (tester) async {
      await _app(tester, d);
      await _openChat(tester, 'c1');
      if (tablet) {
        _shell(tester).openFile(relayPath);
        await tester.pumpAndSettle();
      }
      await _shot(tester, d, 2, 'chat');
    });

    testWidgets('${d.name} editor', (tester) async {
      await _app(tester, d);
      await _openChat(tester, 'c1');
      if (tablet) await _expandTree(tester);
      _shell(tester).openFile(filePath);
      await _shot(tester, d, 3, 'editor');
    });

    testWidgets('${d.name} canvas', (tester) async {
      await _app(tester, d);
      await _openChat(tester, 'c1');
      _shell(tester).openCanvas('relay-reconnect');
      await _shot(tester, d, 4, 'canvas');
    });

    testWidgets('${d.name} pairing', (tester) async {
      _useDevice(tester, d);
      final api = FakeLinkApi()..nextAttempt = FakePairAttempt(sas: 'K7Q2MX');
      await tester.pumpWidget(linkApp(const PairScreen(), api: api));
      await tester.pumpAndSettle();
      await tester.tap(find.text('TYPE THE CODE'));
      await tester.pumpAndSettle();
      await tester.enterText(find.byType(EditableText), '482913557');
      await tester.pump();
      await tester.tap(find.text('CONTINUE'));
      await _shot(tester, d, 5, 'pairing');
    });
  }
}
