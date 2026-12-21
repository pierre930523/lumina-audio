import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/services/mock_audio_service.dart';
import 'package:lumina_app/ui/settings/providers_and_remote_panel.dart';
import 'package:material_ui/material_ui.dart';

Future<void> _tapVisible(WidgetTester tester, Finder finder) async {
  await tester.ensureVisible(finder);
  await tester.pumpAndSettle();
  await tester.tap(finder);
  await tester.pumpAndSettle();
}

Future<void> _enterVisibleText(
  WidgetTester tester,
  Finder finder,
  String text,
) async {
  await tester.ensureVisible(finder);
  await tester.pumpAndSettle();
  await tester.enterText(finder, text);
  await tester.pumpAndSettle();
}

void main() {
  testWidgets(
    'ProvidersAndRemotePanel supports OpenSubsonic and Jellyfin test, connect, sync, and logout',
    (tester) async {
      final service = MockAudioService();
      var changedCount = 0;

      await tester.pumpWidget(
        MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: ProvidersAndRemotePanel(
              audioService: service,
              onProvidersChanged: () => changedCount++,
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();

      // OpenSubsonic / Navidrome workflow
      expect(
        find.byKey(const Key('provider_row_opensubsonic')),
        findsOneWidget,
      );
      await _tapVisible(
        tester,
        find.byKey(const Key('provider_row_opensubsonic')),
      );
      await _enterVisibleText(
        tester,
        find.byKey(const Key('input_opensubsonic_url')),
        'https://music.example.com',
      );
      await _enterVisibleText(
        tester,
        find.byKey(const Key('input_opensubsonic_username')),
        'alice',
      );
      await _enterVisibleText(
        tester,
        find.byKey(const Key('input_opensubsonic_password')),
        'pass123',
      );

      await _tapVisible(
        tester,
        find.byKey(const Key('btn_test_opensubsonic')),
      );
      expect(
        find.byKey(const Key('text_test_result_opensubsonic')),
        findsOneWidget,
      );
      expect(find.textContaining('Navidrome Mock'), findsOneWidget);

      await _tapVisible(
        tester,
        find.byKey(const Key('btn_save_opensubsonic')),
      );
      expect(find.byKey(const Key('btn_sync_opensubsonic')), findsOneWidget);
      expect(find.byKey(const Key('btn_logout_opensubsonic')), findsOneWidget);

      await _tapVisible(
        tester,
        find.byKey(const Key('btn_sync_opensubsonic')),
      );
      expect(
        find.textContaining('已完成 OpenSubsonic / Navidrome 曲庫同步'),
        findsOneWidget,
      );

      // Jellyfin workflow
      await _tapVisible(tester, find.byKey(const Key('provider_row_jellyfin')));
      await _enterVisibleText(
        tester,
        find.byKey(const Key('input_jellyfin_url')),
        'https://jf.example.com',
      );
      await _enterVisibleText(
        tester,
        find.byKey(const Key('input_jellyfin_api_key')),
        'jf_api_key_abc',
      );
      await _tapVisible(tester, find.byKey(const Key('btn_test_jellyfin')));
      expect(find.textContaining('Jellyfin Mock'), findsOneWidget);

      await _tapVisible(tester, find.byKey(const Key('btn_save_jellyfin')));
      expect(find.byKey(const Key('btn_sync_jellyfin')), findsOneWidget);
      await _tapVisible(tester, find.byKey(const Key('btn_sync_jellyfin')));
      expect(
        find.textContaining('已完成 Jellyfin 無損音樂庫 曲庫同步'),
        findsOneWidget,
      );

      await _tapVisible(
        tester,
        find.byKey(const Key('btn_logout_opensubsonic')),
      );
      await _tapVisible(tester, find.byKey(const Key('btn_logout_jellyfin')));
      expect(changedCount, greaterThanOrEqualTo(4));

      service.dispose();
    },
  );
}
