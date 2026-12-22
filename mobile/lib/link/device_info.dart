import 'dart:io';

import 'package:device_info_plus/device_info_plus.dart';
import 'package:flutter/widgets.dart';

/// `tablet` when the shortest side is at least 600 dp, else `phone`.
String deviceKindFor(Size size) =>
    size.shortestSide >= 600 ? 'tablet' : 'phone';

/// [deviceKindFor] the display this context is on (not the window, which
/// may be a split-screen slice of an iPad).
String deviceKindOf(BuildContext context) {
  final display = View.maybeOf(context)?.display;
  if (display != null && display.size != Size.zero) {
    return deviceKindFor(display.size / display.devicePixelRatio);
  }
  return deviceKindFor(MediaQuery.sizeOf(context));
}

/// The device's name as its owner set it ("Ana's iPhone"); the host name
/// elsewhere.
Future<String> localDeviceName() async {
  try {
    if (Platform.isIOS) {
      final name = (await DeviceInfoPlugin().iosInfo).name.trim();
      if (name.isNotEmpty) return name;
    }
    final host = Platform.localHostname.trim();
    if (host.isNotEmpty) return host;
  } catch (_) {
    // Fall through to a generic name.
  }
  return Platform.isIOS ? 'iPhone' : 'sai-rs device';
}
