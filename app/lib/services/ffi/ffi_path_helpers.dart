part of '../ffi_audio_service.dart';

bool _ffiIsLoopbackUrl(String? url) {
  if (url == null || url.isEmpty) return false;
  final host = Uri.tryParse(url.trim())?.host.toLowerCase();
  return host == '127.0.0.1' || host == 'localhost' || host == '::1';
}

/// Returns ordered candidate filesystem paths for loading the native `core_ffi`
/// shared library across Windows, macOS (`.app/Contents/Frameworks` + dev tree),
/// and Linux.
@visibleForTesting
List<String> resolveFfiLibraryCandidates({
  required String libName,
  required String resolvedExecutable,
  bool? isMacOSOverride,
  String? pathSeparatorOverride,
}) {
  final sep = pathSeparatorOverride ?? Platform.pathSeparator;
  final isMac = isMacOSOverride ?? Platform.isMacOS;
  final exeDir = File(resolvedExecutable).parent;
  final candidates = <String>[
    '${exeDir.path}$sep$libName',
    if (isMac) '${exeDir.parent.path}${sep}Frameworks$sep$libName',
    libName,
    '../target/debug/$libName',
    '../target/release/$libName',
    'target/debug/$libName',
    'target/release/$libName',
  ];

  // Walk up from executable dir so `flutter run -d macos` finds
  // `<repo>/target/debug/libcore_ffi.dylib` from `Contents/MacOS/`.
  var dir = exeDir;
  for (var i = 0; i < 12; i++) {
    candidates.add('${dir.path}${sep}target${sep}debug$sep$libName');
    candidates.add('${dir.path}${sep}target${sep}release$sep$libName');
    final parent = dir.parent;
    if (parent.path == dir.path) break;
    dir = parent;
  }

  return candidates;
}

String _resolveFfiDatabasePath({
  String? databasePathOverride,
  String? localAppDataOverride,
  String? tempDirOverride,
  bool? isFlutterTestOverride,
}) {
  if (databasePathOverride != null && databasePathOverride.isNotEmpty) {
    return databasePathOverride;
  }
  final isTest =
      isFlutterTestOverride ?? Platform.environment.containsKey('FLUTTER_TEST');
  final tempRoot = tempDirOverride ?? Directory.systemTemp.path;
  final legacyPath =
      '$tempRoot${Platform.pathSeparator}lumina_desktop_library.db';
  if (isTest) {
    return legacyPath;
  }

  final appDirPath =
      PlatformEnv.appDataDir(localAppDataOverride: localAppDataOverride);
  if (appDirPath == null || appDirPath.isEmpty) {
    return legacyPath;
  }

  final targetPath =
      '$appDirPath${Platform.pathSeparator}lumina_desktop_library.db';
  try {
    final appDir = Directory(appDirPath);
    if (!appDir.existsSync()) {
      appDir.createSync(recursive: true);
    }
    final targetFile = File(targetPath);
    final legacyFile = File(legacyPath);
    if (!targetFile.existsSync() && legacyFile.existsSync()) {
      legacyFile.copySync(targetPath);
      for (final suffix in const ['-wal', '-shm']) {
        final legacySidecar = File('$legacyPath$suffix');
        final targetSidecar = File('$targetPath$suffix');
        if (legacySidecar.existsSync() && !targetSidecar.existsSync()) {
          try {
            legacySidecar.copySync(targetSidecar.path);
          } catch (_) {}
        }
      }
    }
  } catch (_) {
    return legacyPath;
  }
  return targetPath;
}

String _resolveFfiL2CacheRootDir({
  String? rootDirOverride,
  String? databasePathOverride,
  String? localAppDataOverride,
  String? tempDirOverride,
  bool? isFlutterTestOverride,
}) {
  if (rootDirOverride != null && rootDirOverride.isNotEmpty) {
    return rootDirOverride;
  }
  if (databasePathOverride != null && databasePathOverride.isNotEmpty) {
    return '${File(databasePathOverride).parent.path}${Platform.pathSeparator}l2_cache';
  }
  final isTest =
      isFlutterTestOverride ?? Platform.environment.containsKey('FLUTTER_TEST');
  final tempRoot = tempDirOverride ?? Directory.systemTemp.path;
  if (isTest) {
    return '$tempRoot${Platform.pathSeparator}lumina_l2_cache';
  }
  final appDirPath =
      PlatformEnv.appDataDir(localAppDataOverride: localAppDataOverride);
  if (appDirPath == null || appDirPath.isEmpty) {
    return '$tempRoot${Platform.pathSeparator}lumina_l2_cache';
  }
  return '$appDirPath${Platform.pathSeparator}l2_cache';
}
