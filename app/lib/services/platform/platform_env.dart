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
