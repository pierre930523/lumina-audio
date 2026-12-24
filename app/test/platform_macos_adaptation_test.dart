import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/services/ffi_audio_service.dart';
import 'package:lumina_app/services/platform/platform_env.dart';
import 'package:lumina_app/services/streaming/local_browser_auth_service.dart';

void main() {
  group('PlatformEnv.appDataDir', () {
    test('resolves Windows LOCALAPPDATA and USERPROFILE fallback', () {
      expect(
        PlatformEnv.appDataDir(
          environmentOverride: const {'LOCALAPPDATA': r'C:\Users\Alice\AppData\Local'},
          isWindowsOverride: true,
          isMacOSOverride: false,
        ),
        r'C:\Users\Alice\AppData\Local\LuminaAudio',
      );
      expect(
        PlatformEnv.appDataDir(
          environmentOverride: const {'USERPROFILE': r'C:\Users\Bob'},
          isWindowsOverride: true,
          isMacOSOverride: false,
        ),
        r'C:\Users\Bob\AppData\Local\LuminaAudio',
      );
    });

    test('resolves macOS Application Support directory', () {
      expect(
        PlatformEnv.appDataDir(
          environmentOverride: const {'HOME': '/Users/pierre'},
          isWindowsOverride: false,
          isMacOSOverride: true,
        ),
        '/Users/pierre/Library/Application Support/LuminaAudio',
      );
      expect(
        PlatformEnv.appDataDir(
          environmentOverride: const {},
          isWindowsOverride: false,
          isMacOSOverride: true,
        ),
        isNull,
      );
    });

    test('resolves Linux XDG_DATA_HOME and HOME fallback', () {
      expect(
        PlatformEnv.appDataDir(
          environmentOverride: const {
            'XDG_DATA_HOME': '/home/dev/.data',
            'HOME': '/home/dev',
          },
          isWindowsOverride: false,
          isMacOSOverride: false,
        ),
        '/home/dev/.data/LuminaAudio',
      );
      expect(
        PlatformEnv.appDataDir(
          environmentOverride: const {'HOME': '/home/dev'},
          isWindowsOverride: false,
          isMacOSOverride: false,
        ),
        '/home/dev/.local/share/LuminaAudio',
      );
    });
  });

  group('resolveFfiLibraryCandidates', () {
    test('includes macOS Frameworks and ancestor Cargo target dirs', () {
      final candidates = resolveFfiLibraryCandidates(
        libName: 'libcore_ffi.dylib',
        resolvedExecutable:
            '/repo/lumina-audio/app/build/macos/Build/Products/Debug/lumina_app.app/Contents/MacOS/lumina_app',
        isMacOSOverride: true,
        pathSeparatorOverride: '/',
      );

      expect(
        candidates,
        contains(
          '/repo/lumina-audio/app/build/macos/Build/Products/Debug/lumina_app.app/Contents/Frameworks/libcore_ffi.dylib',
        ),
      );
      expect(
        candidates.any(
          (p) =>
              p.endsWith('lumina-audio/target/debug/libcore_ffi.dylib') ||
              p.endsWith(r'lumina-audio\target\debug\libcore_ffi.dylib'),
        ),
        isTrue,
      );
    });
  });

  group('macOS browser detection', () {
    test('prioritizes Chrome -> Brave -> Edge -> Arc -> Vivaldi -> Chromium', () {
      const env = <String, String>{'HOME': '/Users/pierre'};
      final paths = buildMacOsBrowserCandidatePaths(env);
      expect(paths.first, '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome');
      expect(paths, contains('/Users/pierre/Applications/Brave Browser.app/Contents/MacOS/Brave Browser'));

      final braveOnly = <String>{
        '/Users/pierre/Applications/Brave Browser.app/Contents/MacOS/Brave Browser',
        '/Applications/Arc.app/Contents/MacOS/Arc',
      };
      expect(
        detectLocalBrowserPath(
          environmentOverride: env,
          isWindowsOverride: false,
          isMacOSOverride: true,
          fileExistsOverride: braveOnly.contains,
        ),
        '/Users/pierre/Applications/Brave Browser.app/Contents/MacOS/Brave Browser',
      );

      expect(
        isChromiumBrowserExecutable('/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'),
        isTrue,
      );
      expect(
        friendlyBrowserName(executableName: 'Brave Browser'),
        'Brave',
      );
    });
  });
}
