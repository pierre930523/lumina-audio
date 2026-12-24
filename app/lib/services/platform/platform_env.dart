import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:material_ui/material_ui.dart';

/// Platform capability and test-environment queries kept outside `app/lib/ui/**`.
abstract final class PlatformEnv {
  static bool get isFlutterTest =>
      !kIsWeb && Platform.environment.containsKey('FLUTTER_TEST');

  static bool get isWindows => !kIsWeb && Platform.isWindows;

  static bool get isMacOS => !kIsWeb && Platform.isMacOS;

  static bool get isLinux => !kIsWeb && Platform.isLinux;

  static bool get isDesktop =>
      !kIsWeb && (Platform.isWindows || Platform.isMacOS || Platform.isLinux);

  static bool get showWindowsWindowCaption =>
      !kIsWeb && (Platform.isWindows || isFlutterTest);

  static bool get showMacOsTrafficLightsInset => !kIsWeb && Platform.isMacOS;

  /// Resolves the OS-appropriate persistent application data directory for
  /// Lumina Audio (Windows `%LOCALAPPDATA%\LuminaAudio`, macOS
  /// `~/Library/Application Support/LuminaAudio`, Linux
  /// `$XDG_DATA_HOME/LuminaAudio` or `~/.local/share/LuminaAudio`).
  static String? appDataDir({
    String? localAppDataOverride,
    Map<String, String>? environmentOverride,
    bool? isWindowsOverride,
    bool? isMacOSOverride,
  }) {
    final sep = (isWindowsOverride ?? (!kIsWeb && Platform.isWindows))
        ? r'\'
        : Platform.pathSeparator;
    final override = localAppDataOverride?.trim();
    if (override != null && override.isNotEmpty) {
      final clean = override.endsWith(r'\') || override.endsWith('/')
          ? override.substring(0, override.length - 1)
          : override;
      return '$clean${sep}LuminaAudio';
    }
    if (kIsWeb && environmentOverride == null) return null;
    final env = environmentOverride ?? Platform.environment;
    final isWin = isWindowsOverride ?? (!kIsWeb && Platform.isWindows);
    final isMac = isMacOSOverride ?? (!kIsWeb && Platform.isMacOS);

    if (isWin) {
      final localAppData = env['LOCALAPPDATA']?.trim();
      if (localAppData != null && localAppData.isNotEmpty) {
        return '$localAppData${sep}LuminaAudio';
      }
      final userProfile = env['USERPROFILE']?.trim();
      if (userProfile != null && userProfile.isNotEmpty) {
        return '$userProfile${sep}AppData${sep}Local${sep}LuminaAudio';
      }
      return null;
    }

    if (isMac) {
      final home = env['HOME']?.trim();
      if (home != null && home.isNotEmpty) {
        return '$home/Library/Application Support/LuminaAudio';
      }
      return null;
    }

    final xdg = env['XDG_DATA_HOME']?.trim();
    if (xdg != null && xdg.isNotEmpty) {
      return '$xdg/LuminaAudio';
    }
    final home = env['HOME']?.trim();
    if (home != null && home.isNotEmpty) {
      return '$home/.local/share/LuminaAudio';
    }
    return null;
  }

  static File? appDataFile(
    String filename, {
    String? localAppDataOverride,
  }) {
    final dir = appDataDir(localAppDataOverride: localAppDataOverride);
    if (dir == null || dir.isEmpty) return null;
    return File('$dir${Platform.pathSeparator}$filename');
  }

  static String basenameWithoutExtension(String path) {
    final segments = path
        .split(RegExp(r'[/\\]'))
        .where((s) => s.isNotEmpty)
        .toList();
    if (segments.isEmpty) return '';
    return segments.last.replaceFirst(RegExp(r'\.[^.]+$'), '');
  }
}

/// Safe local filesystem and image-provider adapters kept outside `app/lib/ui/**`.
abstract final class PlatformFileAccess {
  static bool existsSync(String path) {
    if (kIsWeb || path.isEmpty) return false;
    try {
      return File(path).existsSync();
    } catch (_) {
      return false;
    }
  }

  static Future<Uint8List?> readBytesIfExists(String path) async {
    if (kIsWeb || path.isEmpty) return null;
    try {
      final file = File(path);
      if (!await file.exists()) return null;
      final bytes = await file.readAsBytes();
      return bytes.isEmpty ? null : bytes;
    } catch (_) {
      return null;
    }
  }

  static ImageProvider<Object> localImageProvider(
    String path, {
    int? cacheWidth,
    int? cacheHeight,
  }) {
    return ResizeImage.resizeIfNeeded(
      cacheWidth,
      cacheHeight,
      FileImage(File(path)),
    );
  }
}
