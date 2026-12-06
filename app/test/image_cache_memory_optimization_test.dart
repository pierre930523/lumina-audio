import 'dart:async';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/main.dart';
import 'package:lumina_app/models/home_layout_preset.dart';
import 'package:lumina_app/models/nav_entry.dart';
import 'package:lumina_app/services/desktop_window_controller.dart';
import 'package:lumina_app/services/mock_audio_service.dart';
import 'package:lumina_app/services/playback_persistence_service.dart';
import 'package:lumina_app/services/ui_scale_controller.dart';
import 'package:lumina_app/ui/home_screen.dart';
import 'package:lumina_app/ui/theme/lumina_tokens.dart';
import 'package:material_ui/material_ui.dart';

final Uint8List _tinyPng = Uint8List.fromList(const <int>[
  0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D,
  0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
  0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00,
  0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
  0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
  0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
]);

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  group('Flutter ImageCache memory optimization', () {
    late int prevMaxSize;
    late int prevMaxSizeBytes;
    late Directory tempDir;
    late MockAudioService audioService;
    late UiScaleController scaleController;
    late PlaybackPersistenceService persistenceService;
    late NavHistoryController navController;
    late DesktopWindowController windowController;

    setUp(() async {
      final imageCache = PaintingBinding.instance.imageCache;
      prevMaxSize = imageCache.maximumSize;
      prevMaxSizeBytes = imageCache.maximumSizeBytes;
      imageCache.clear();
      imageCache.clearLiveImages();

      tempDir = await Directory.systemTemp.createTemp('image_cache_opt_test_');
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(
        const MethodChannel('lumina/window'),
        (MethodCall call) async {
          if (call.method == 'isMaximized') return false;
          if (call.method == 'isFullScreen') return false;
          return null;
        },
      );

      audioService = MockAudioService();
      scaleController = UiScaleController(
        initialHomeLayoutPreset: HomeLayoutPreset.classic,
        prefsFileOverride: File(
          '${tempDir.path}${Platform.pathSeparator}ui_prefs.json',
        ),
      );
      persistenceService = PlaybackPersistenceService(
        prefsFileOverride: File(
          '${tempDir.path}${Platform.pathSeparator}playback_session.json',
        ),
      );
      navController = NavHistoryController();
      windowController = DesktopWindowController(isSupportedOverride: true);
      DesktopWindowController.instance = windowController;
    });

    tearDown(() {
      final imageCache = PaintingBinding.instance.imageCache;
      imageCache.clear();
      imageCache.clearLiveImages();
      imageCache.maximumSize = prevMaxSize;
      imageCache.maximumSizeBytes = prevMaxSizeBytes;

      DesktopWindowController.instance = null;
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(const MethodChannel('lumina/window'), null);
      navController.dispose();
      persistenceService.dispose();
      scaleController.dispose();
      audioService.dispose();
      if (tempDir.existsSync()) {
        try {
          tempDir.deleteSync(recursive: true);
        } catch (_) {}
      }
    });

    Future<({ImageStream stream, ImageStreamListener listener, ImageInfo info})>
        resolveTinyPng(WidgetTester tester, double scale) async {
      final info = await tester.runAsync(() async {
        final provider = MemoryImage(_tinyPng, scale: scale);
        final completer = Completer<ImageInfo>();
        final stream = provider.resolve(ImageConfiguration.empty);
        late final ImageStreamListener listener;
        listener = ImageStreamListener(
          (ImageInfo decoded, bool _) {
            if (!completer.isCompleted) {
              completer.complete(decoded);
            } else {
              decoded.dispose();
            }
          },
          onError: (Object error, StackTrace? stackTrace) {
            if (!completer.isCompleted) {
              completer.completeError(error, stackTrace);
            }
          },
        );
        stream.addListener(listener);
        final decoded = await completer.future.timeout(
          const Duration(seconds: 5),
        );
        return (stream: stream, listener: listener, info: decoded);
      });
      return info!;
    }

    Future<void> populateCache(
      WidgetTester tester,
      List<({ImageStream stream, ImageStreamListener listener, ImageInfo info})>
          handles,
    ) async {
      // KeepAlive-only entry (listener removed after decode)
      final keepAlive = await resolveTinyPng(tester, 1.0);
      keepAlive.stream.removeListener(keepAlive.listener);
      keepAlive.info.dispose();

      // Live + KeepAlive entry (active listener retained)
      final live = await resolveTinyPng(tester, 2.0);
      handles.add(live);
    }

    void releaseHandles(
      List<({ImageStream stream, ImageStreamListener listener, ImageInfo info})>
          handles,
    ) {
      for (final handle in handles) {
        handle.stream.removeListener(handle.listener);
        handle.info.dispose();
      }
      handles.clear();
    }

    Future<void> pumpHomeScreen(WidgetTester tester) async {
      tester.view.physicalSize = const Size(1280, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(
        MaterialApp(
          theme: LuminaTokens.buildDarkTheme(),
          home: HomeScreen(
            audioService: audioService,
            uiScaleController: scaleController,
            playbackPersistenceService: persistenceService,
            navHistoryController: navController,
            windowController: windowController,
          ),
        ),
      );
      await tester.pumpAndSettle();
    }

    TickerMode rootHomeTickerMode(WidgetTester tester) {
      return tester.widget<TickerMode>(
        find
            .descendant(
              of: find.byType(HomeScreen),
              matching: find.byType(TickerMode),
            )
            .first,
      );
    }

    testWidgets('LuminaApp configures ImageCache limits to 180 items and 80 MiB', (
      WidgetTester tester,
    ) async {
      tester.view.physicalSize = const Size(1280, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(
        LuminaApp(
          audioService: audioService,
          uiScaleController: scaleController,
        ),
      );
      await tester.pumpAndSettle();

      final imageCache = PaintingBinding.instance.imageCache;
      expect(imageCache.maximumSize, equals(180));
      expect(imageCache.maximumSizeBytes, equals(80 << 20));
    });

    testWidgets(
      'clears ImageCache on taskbar minimize and re-decodes cleanly on restore',
      (WidgetTester tester) async {
        await pumpHomeScreen(tester);
        final handles =
            <({ImageStream stream, ImageStreamListener listener, ImageInfo info})>[];
        addTearDown(() => releaseHandles(handles));

        await populateCache(tester, handles);
        final imageCache = PaintingBinding.instance.imageCache;
        expect(imageCache.currentSize, greaterThan(0));
        expect(imageCache.liveImageCount, greaterThan(0));

        await windowController.handleIncomingCall(
          const MethodCall('onWindowMinimize'),
        );
        await tester.pumpAndSettle();

        expect(imageCache.currentSize, equals(0));
        expect(imageCache.currentSizeBytes, equals(0));
        expect(imageCache.liveImageCount, equals(0));
        expect(rootHomeTickerMode(tester).enabled, isTrue);

        releaseHandles(handles);

        await windowController.handleIncomingCall(
          const MethodCall('onWindowRestore'),
        );
        await tester.pumpAndSettle();

        final redecoded = await resolveTinyPng(tester, 1.0);
        expect(redecoded.info.image.width, equals(1));
        expect(redecoded.info.image.height, equals(1));
        expect(imageCache.currentSize, greaterThan(0));
        redecoded.stream.removeListener(redecoded.listener);
        redecoded.info.dispose();
      },
    );

    testWidgets(
      'clears ImageCache on close-to-tray and re-decodes cleanly on tray restore',
      (WidgetTester tester) async {
        await pumpHomeScreen(tester);
        final handles =
            <({ImageStream stream, ImageStreamListener listener, ImageInfo info})>[];
        addTearDown(() => releaseHandles(handles));

        await populateCache(tester, handles);
        final imageCache = PaintingBinding.instance.imageCache;
        expect(imageCache.currentSize, greaterThan(0));
        expect(imageCache.liveImageCount, greaterThan(0));

        await windowController.handleIncomingCall(
          const MethodCall('onWindowClose'),
        );
        await tester.pumpAndSettle();

        expect(rootHomeTickerMode(tester).enabled, isFalse);
        expect(imageCache.currentSize, equals(0));
        expect(imageCache.currentSizeBytes, equals(0));
        expect(imageCache.liveImageCount, equals(0));

        releaseHandles(handles);

        await windowController.handleIncomingCall(
          const MethodCall('onTrayClick'),
        );
        await tester.pumpAndSettle();

        expect(rootHomeTickerMode(tester).enabled, isTrue);
        final redecoded = await resolveTinyPng(tester, 1.0);
        expect(redecoded.info.image.width, equals(1));
        expect(redecoded.info.image.height, equals(1));
        expect(imageCache.currentSize, greaterThan(0));
        redecoded.stream.removeListener(redecoded.listener);
        redecoded.info.dispose();
      },
    );

    testWidgets(
      'trims ImageCache once per background cycle and resets guard on resume',
      (WidgetTester tester) async {
        await pumpHomeScreen(tester);
        final handles =
            <({ImageStream stream, ImageStreamListener listener, ImageInfo info})>[];
        addTearDown(() => releaseHandles(handles));

        await populateCache(tester, handles);
        final imageCache = PaintingBinding.instance.imageCache;
        expect(imageCache.currentSize, greaterThan(0));

        tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
        await tester.pumpAndSettle();

        expect(imageCache.currentSize, equals(0));
        expect(imageCache.liveImageCount, equals(0));
        releaseHandles(handles);

        // Re-populating while still backgrounded should not re-trim on paused/hidden.
        await populateCache(tester, handles);
        final populatedSize = imageCache.currentSize;
        expect(populatedSize, greaterThan(0));

        tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.paused);
        tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
        await tester.pumpAndSettle();
        expect(imageCache.currentSize, equals(populatedSize));

        // Returning to resumed resets the guard so the next background cycle trims.
        tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
        await tester.pumpAndSettle();

        tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
        await tester.pumpAndSettle();

        expect(imageCache.currentSize, equals(0));
        expect(imageCache.currentSizeBytes, equals(0));
        expect(imageCache.liveImageCount, equals(0));
        releaseHandles(handles);
      },
    );
  });
}
