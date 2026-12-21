import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';

import '../models/sponsorblock_models.dart';

/// Persists YouTube Music SponsorBlock auto-skip preferences.
class SponsorBlockSettingsController extends ChangeNotifier {
  final File? prefsFileOverride;

  bool _enabled = true;
  Set<SponsorBlockCategory> _enabledCategories = Set<SponsorBlockCategory>.from(
    SponsorBlockCategory.defaultCategories,
  );
  bool _disposed = false;

  SponsorBlockSettingsController({this.prefsFileOverride});

  bool get enabled => _enabled;
  Set<SponsorBlockCategory> get enabledCategories =>
      Set<SponsorBlockCategory>.unmodifiable(_enabledCategories);

  List<SponsorBlockCategory> get sortedCategories {
    return SponsorBlockCategory.values
        .where(_enabledCategories.contains)
        .toList(growable: false);
  }

  File? _prefsFile() {
    if (prefsFileOverride != null) return prefsFileOverride;
    if (Platform.environment.containsKey('FLUTTER_TEST')) return null;
    final localAppData = Platform.environment['LOCALAPPDATA'];
    if (localAppData != null && localAppData.trim().isNotEmpty) {
      return File(
        '${localAppData.trim()}${Platform.pathSeparator}LuminaAudio${Platform.pathSeparator}sponsorblock_prefs.json',
      );
    }
    return File(
      '${Directory.systemTemp.path}${Platform.pathSeparator}lumina_sponsorblock_prefs.json',
    );
  }

  Future<void> load() async {
    final file = _prefsFile();
    if (file == null) return;
    try {
      final exists = prefsFileOverride != null
          ? file.existsSync()
          : await file.exists();
      if (_disposed || !exists) return;
      final raw = prefsFileOverride != null
          ? file.readAsStringSync()
          : await file.readAsString();
      if (_disposed || raw.trim().isEmpty) return;
      final decoded = jsonDecode(raw);
      if (decoded is! Map) return;
      final map = Map<String, dynamic>.from(decoded);
      var changed = false;

      if (map.containsKey('enabled') && map['enabled'] is bool) {
        final nextEnabled = map['enabled'] as bool;
        if (nextEnabled != _enabled) {
          _enabled = nextEnabled;
          changed = true;
        }
      }
      if (map['categories'] is List) {
        final parsed = (map['categories'] as List)
            .map((e) => SponsorBlockCategory.tryFromId(e?.toString()))
            .whereType<SponsorBlockCategory>()
            .toSet();
        if (!setEquals(parsed, _enabledCategories)) {
          _enabledCategories = parsed;
          changed = true;
        }
      }

      if (changed && !_disposed) {
        await Future<void>.value();
        if (!_disposed) {
          notifyListeners();
        }
      }
    } catch (_) {
      // Keep defaults gracefully if file is unreadable.
    }
  }

  Future<void> _save() async {
    final file = _prefsFile();
    if (file == null) return;
    try {
      final payload = jsonEncode(<String, dynamic>{
        'enabled': _enabled,
        'categories': sortedCategories.map((c) => c.id).toList(growable: false),
      });
      if (prefsFileOverride != null) {
        file.parent.createSync(recursive: true);
        file.writeAsStringSync(payload);
        return;
      }
      await file.parent.create(recursive: true);
      await file.writeAsString(payload);
    } catch (_) {}
  }

  void setEnabled(bool value) {
    if (_enabled == value) return;
    _enabled = value;
    notifyListeners();
    _save();
  }

  void setCategoryEnabled(SponsorBlockCategory category, bool enabled) {
    final next = Set<SponsorBlockCategory>.from(_enabledCategories);
    final changed = enabled ? next.add(category) : next.remove(category);
    if (!changed) return;
    _enabledCategories = next;
    notifyListeners();
    _save();
  }

  void setCategories(Set<SponsorBlockCategory> categories) {
    if (setEquals(_enabledCategories, categories)) return;
    _enabledCategories = Set<SponsorBlockCategory>.from(categories);
    notifyListeners();
    _save();
  }

  @override
  void dispose() {
    _disposed = true;
    super.dispose();
  }
}
