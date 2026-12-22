import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:sai_rs/app.dart';
import 'package:sai_rs/theme/sai_theme.dart';
import 'package:sai_rs/theme/tokens.g.dart';

void main() {
  testWidgets('root_is_widgets_app_with_sai_colours', (tester) async {
    tester.platformDispatcher.platformBrightnessTestValue = Brightness.dark;
    addTearDown(tester.platformDispatcher.clearPlatformBrightnessTestValue);
    await tester.pumpWidget(const SaiApp(home: Text('home')));
    expect(find.byType(WidgetsApp), findsOneWidget);
    expect(find.text('home'), findsOneWidget);
    final ctx = tester.element(find.text('home'));
    expect(SaiTheme.of(ctx).colors.accent, SaiColors.dark.accent);
  });

  testWidgets('light_when_the_platform_is_light', (tester) async {
    tester.platformDispatcher.platformBrightnessTestValue = Brightness.light;
    addTearDown(tester.platformDispatcher.clearPlatformBrightnessTestValue);
    await tester.pumpWidget(const SaiApp(home: Text('home')));
    final ctx = tester.element(find.text('home'));
    expect(SaiTheme.of(ctx).colors.isDark, isFalse);
  });
}
