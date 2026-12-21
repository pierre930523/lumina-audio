export 'sponsorblock_models.dart';

enum ScrobbleServiceKind {
  lastfm('lastfm', 'Last.fm', 'https://ws.audioscrobbler.com/2.0/'),
  librefm('librefm', 'Libre.fm', 'https://libre.fm/2.0/'),
  listenbrainz('listenbrainz', 'ListenBrainz', 'https://api.listenbrainz.org'),
  maloja('maloja', 'Maloja (自架伺服器)', '');

  final String id;
  final String label;
  final String defaultBaseUrl;

  const ScrobbleServiceKind(this.id, this.label, this.defaultBaseUrl);

  bool get usesAudioScrobblerAuth =>
      this == ScrobbleServiceKind.lastfm || this == ScrobbleServiceKind.librefm;

  static ScrobbleServiceKind fromId(String? raw) {
    final norm = (raw ?? '').trim().toLowerCase();
    return switch (norm) {
      'lastfm' || 'last_fm' || 'last.fm' => ScrobbleServiceKind.lastfm,
      'librefm' || 'libre_fm' || 'libre.fm' => ScrobbleServiceKind.librefm,
      'listenbrainz' || 'listen_brainz' => ScrobbleServiceKind.listenbrainz,
      'maloja' => ScrobbleServiceKind.maloja,
      _ => ScrobbleServiceKind.lastfm,
    };
  }
}

class ScrobbleServiceStatus {
  final ScrobbleServiceKind service;
  final bool enabled;
  final bool configured;
  final String? baseUrl;
  final String? username;
  final int pendingCount;
  final int? lastScrobbleAt;
  final String? lastError;

  const ScrobbleServiceStatus({
    required this.service,
    this.enabled = false,
    this.configured = false,
    this.baseUrl,
    this.username,
    this.pendingCount = 0,
    this.lastScrobbleAt,
    this.lastError,
  });

  factory ScrobbleServiceStatus.fromJson(Map<String, dynamic> json) {
    return ScrobbleServiceStatus(
      service: ScrobbleServiceKind.fromId(json['service']?.toString()),
      enabled: json['enabled'] == true || json['enabled'] == 1,
      configured: json['configured'] == true || json['configured'] == 1,
      baseUrl: json['base_url']?.toString(),
      username: json['username']?.toString(),
      pendingCount: (json['pending_count'] as num?)?.toInt() ?? 0,
      lastScrobbleAt: (json['last_scrobble_at'] as num?)?.toInt(),
      lastError: json['last_error']?.toString(),
    );
  }

  ScrobbleServiceStatus copyWith({
    bool? enabled,
    bool? configured,
    String? baseUrl,
    bool clearBaseUrl = false,
    String? username,
    bool clearUsername = false,
    int? pendingCount,
    int? lastScrobbleAt,
    bool clearLastError = false,
    String? lastError,
  }) {
    return ScrobbleServiceStatus(
      service: service,
      enabled: enabled ?? this.enabled,
      configured: configured ?? this.configured,
      baseUrl: clearBaseUrl ? null : (baseUrl ?? this.baseUrl),
      username: clearUsername ? null : (username ?? this.username),
      pendingCount: pendingCount ?? this.pendingCount,
      lastScrobbleAt: lastScrobbleAt ?? this.lastScrobbleAt,
      lastError: clearLastError ? null : (lastError ?? this.lastError),
    );
  }
}

class ScrobbleStatusSnapshot {
  final int thresholdPercent;
  final int totalPending;
  final List<ScrobbleServiceStatus> services;

  const ScrobbleStatusSnapshot({
    this.thresholdPercent = 50,
    this.totalPending = 0,
    this.services = const <ScrobbleServiceStatus>[],
  });

  factory ScrobbleStatusSnapshot.empty() {
    return ScrobbleStatusSnapshot(
      thresholdPercent: 50,
      totalPending: 0,
      services: ScrobbleServiceKind.values
          .map((s) => ScrobbleServiceStatus(service: s))
          .toList(growable: false),
    );
  }

  factory ScrobbleStatusSnapshot.fromJson(Map<String, dynamic> json) {
    final rawServices = json['services'];
    final parsedServices = rawServices is List
        ? rawServices
            .whereType<Map>()
            .map((m) => ScrobbleServiceStatus.fromJson(Map<String, dynamic>.from(m)))
            .toList(growable: false)
        : ScrobbleStatusSnapshot.empty().services;
    return ScrobbleStatusSnapshot(
      thresholdPercent:
          ((json['threshold_percent'] as num?)?.toInt() ?? 50).clamp(50, 100),
      totalPending: (json['total_pending'] as num?)?.toInt() ?? 0,
      services: parsedServices,
    );
  }

  bool get hasActiveService => services.any((s) => s.enabled && s.configured);

  ScrobbleServiceStatus? statusFor(ScrobbleServiceKind kind) {
    for (final s in services) {
      if (s.service == kind) return s;
    }
    return null;
  }
}

class ScrobbleFlushReport {
  final int submitted;
  final int droppedPermanent;
  final int deferredRetry;
  final int remainingPending;
  final List<String> errors;

  const ScrobbleFlushReport({
    this.submitted = 0,
    this.droppedPermanent = 0,
    this.deferredRetry = 0,
    this.remainingPending = 0,
    this.errors = const <String>[],
  });

  factory ScrobbleFlushReport.fromJson(Map<String, dynamic> json) {
    final rawErrors = json['errors'];
    return ScrobbleFlushReport(
      submitted: (json['submitted'] as num?)?.toInt() ?? 0,
      droppedPermanent: (json['dropped_permanent'] as num?)?.toInt() ?? 0,
      deferredRetry: (json['deferred_retry'] as num?)?.toInt() ?? 0,
      remainingPending: (json['remaining_pending'] as num?)?.toInt() ?? 0,
      errors: rawErrors is List
          ? rawErrors.map((e) => e.toString()).toList(growable: false)
          : const <String>[],
    );
  }
}

class ScrobbleTrackSubmission {
  final String artist;
  final String track;
  final String? album;
  final String? albumArtist;
  final int durationSecs;
  final int? trackNumber;
  final int timestamp;
  final String? mbid;
  final String? isrc;
  final String? sourceTrackId;

  const ScrobbleTrackSubmission({
    required this.artist,
    required this.track,
    this.album,
    this.albumArtist,
    required this.durationSecs,
    this.trackNumber,
    required this.timestamp,
    this.mbid,
    this.isrc,
    this.sourceTrackId,
  });

  Map<String, dynamic> toJson() => <String, dynamic>{
        'artist': artist,
        'track': track,
        if (album != null && album!.trim().isNotEmpty) 'album': album!.trim(),
        if (albumArtist != null && albumArtist!.trim().isNotEmpty)
          'album_artist': albumArtist!.trim(),
        'duration_secs': durationSecs,
        if (trackNumber != null && trackNumber! > 0) 'track_number': trackNumber,
        'timestamp': timestamp,
        if (mbid != null && mbid!.trim().isNotEmpty) 'mbid': mbid!.trim(),
        if (isrc != null && isrc!.trim().isNotEmpty) 'isrc': isrc!.trim(),
        if (sourceTrackId != null && sourceTrackId!.trim().isNotEmpty)
          'source_track_id': sourceTrackId!.trim(),
      };
}

class ScrobbleServiceConfigurePayload {
  final ScrobbleServiceKind service;
  final bool? enabled;
  final String? baseUrl;
  final String? username;
  final String? apiKey;
  final String? apiSecret;
  final String? sessionKey;
  final String? password;
  final String? token;
  final bool? clearCredentials;

  const ScrobbleServiceConfigurePayload({
    required this.service,
    this.enabled,
    this.baseUrl,
    this.username,
    this.apiKey,
    this.apiSecret,
    this.sessionKey,
    this.password,
    this.token,
    this.clearCredentials,
  });

  Map<String, dynamic> toJson() => <String, dynamic>{
        'service': service.id,
        if (enabled != null) 'enabled': enabled,
        if (baseUrl != null) 'base_url': baseUrl,
        if (username != null) 'username': username,
        if (apiKey != null) 'api_key': apiKey,
        if (apiSecret != null) 'api_secret': apiSecret,
        if (sessionKey != null) 'session_key': sessionKey,
        if (password != null) 'password': password,
        if (token != null) 'token': token,
        if (clearCredentials != null) 'clear_credentials': clearCredentials,
      };
}

class ScrobbleConfigResult {
  final ScrobbleServiceStatus? status;
  final String? errorMessage;

  const ScrobbleConfigResult({this.status, this.errorMessage});

  bool get ok => status != null && errorMessage == null;
}
