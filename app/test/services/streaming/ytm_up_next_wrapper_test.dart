import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/models/recommendation_models.dart';
import 'package:lumina_app/services/streaming/providers/youtube_music_provider.dart';
import 'package:lumina_app/services/streaming/secure_credential_store.dart';

Map<String, dynamic> _panelVideo(
  String videoId,
  String title, {
  String? musicVideoType,
}) {
  return <String, dynamic>{
    'playlistPanelVideoRenderer': <String, dynamic>{
      'videoId': videoId,
      'title': <String, dynamic>{'simpleText': title},
      'longBylineText': <String, dynamic>{
        'runs': <dynamic>[
          <String, dynamic>{'text': 'Test Artist • Test Album'},
        ],
      },
      'lengthText': <String, dynamic>{'simpleText': '3:30'},
      if (musicVideoType != null)
        'navigationEndpoint': <String, dynamic>{
          'watchEndpoint': <String, dynamic>{
            'videoId': videoId,
            'watchEndpointMusicSupportedConfigs': <String, dynamic>{
              'watchEndpointMusicConfig': <String, dynamic>{
                'musicVideoType': musicVideoType,
              },
            },
          },
        },
    },
  };
}

Map<String, dynamic> _panelWrapper(
  Map<String, dynamic> primary,
  List<Map<String, dynamic>> counterparts,
) {
  return <String, dynamic>{
    'playlistPanelVideoWrapperRenderer': <String, dynamic>{
      'primaryRenderer': primary,
      'counterpart': counterparts
          .map((c) => <String, dynamic>{'counterpartRenderer': c})
          .toList(growable: false),
    },
  };
}

Map<String, dynamic> _responsiveAliasItem(String videoId, String title) {
  return <String, dynamic>{
    'musicResponsiveListItemRenderer': <String, dynamic>{
      'playlistItemData': <String, dynamic>{'videoId': videoId},
      'flexColumns': <dynamic>[
        <String, dynamic>{
          'musicResponsiveListItemFlexColumnRenderer': <String, dynamic>{
            'text': <String, dynamic>{'simpleText': title},
          },
        },
        <String, dynamic>{
          'musicResponsiveListItemFlexColumnRenderer': <String, dynamic>{
            'text': <String, dynamic>{'simpleText': 'Test Artist • 3:30'},
          },
        },
      ],
    },
  };
}

Future<HttpServer> _startNextServer(Map<String, dynamic> payload) async {
  final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
  server.listen((req) async {
    await utf8.decoder.bind(req).join();
    req.response.statusCode = HttpStatus.ok;
    req.response.headers.contentType = ContentType.json;
    req.response.write(jsonEncode(payload));
    await req.response.close();
  });
  return server;
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test(
    'getTrackRadio unwraps OMV/ATV wrappers, prefers ATV, skips seed aliases, and blocks alias leaks',
    () async {
      final prevOverrides = HttpOverrides.current;
      HttpOverrides.global = null;
      addTearDown(() => HttpOverrides.global = prevOverrides);

      final server = await _startNextServer(<String, dynamic>{
        'contents': <String, dynamic>{
          'playlistPanelRenderer': <String, dynamic>{
            'contents': <dynamic>[
              // Seed MV in primary + ATV counterpart -> entire wrapper skipped.
              _panelWrapper(
                _panelVideo(
                  'seedMV00001',
                  'Seed MV',
                  musicVideoType: 'MUSIC_VIDEO_TYPE_OMV',
                ),
                <Map<String, dynamic>>[
                  _panelVideo(
                    'seedATV0001',
                    'Seed ATV',
                    musicVideoType: 'MUSIC_VIDEO_TYPE_ATV',
                  ),
                ],
              ),
              // ATV primary + seed MV counterpart -> entire wrapper skipped.
              _panelWrapper(
                _panelVideo(
                  'seedATV0002',
                  'Seed ATV Alt',
                  musicVideoType: 'MUSIC_VIDEO_TYPE_ATV',
                ),
                <Map<String, dynamic>>[
                  _panelVideo(
                    'seedMV00001',
                    'Seed MV Again',
                    musicVideoType: 'MUSIC_VIDEO_TYPE_OMV',
                  ),
                ],
              ),
              // OMV primary + ATV counterpart -> prefer ATV.
              _panelWrapper(
                _panelVideo(
                  'omvFirst001',
                  'Song 1 MV',
                  musicVideoType: 'MUSIC_VIDEO_TYPE_OMV',
                ),
                <Map<String, dynamic>>[
                  _panelVideo(
                    'atvSecond01',
                    'Song 1 ATV',
                    musicVideoType: 'MUSIC_VIDEO_TYPE_ATV',
                  ),
                ],
              ),
              // ATV primary + OMV counterpart -> prefer ATV.
              _panelWrapper(
                _panelVideo(
                  'atvFirst002',
                  'Song 2 ATV',
                  musicVideoType: 'MUSIC_VIDEO_TYPE_ATV',
                ),
                <Map<String, dynamic>>[
                  _panelVideo(
                    'omvSecond02',
                    'Song 2 MV',
                    musicVideoType: 'MUSIC_VIDEO_TYPE_OMV',
                  ),
                ],
              ),
              // No ATV (UGC primary + OMV counterpart) -> keep primary.
              _panelWrapper(
                _panelVideo(
                  'ugcFirst003',
                  'Song 3 UGC',
                  musicVideoType: 'MUSIC_VIDEO_TYPE_UGC',
                ),
                <Map<String, dynamic>>[
                  _panelVideo(
                    'omvSecond03',
                    'Song 3 MV',
                    musicVideoType: 'MUSIC_VIDEO_TYPE_OMV',
                  ),
                ],
              ),
              // Flat unwrapped renderer -> still parsed normally.
              _panelVideo(
                'flatVid0004',
                'Flat Track',
                musicVideoType: 'MUSIC_VIDEO_TYPE_ATV',
              ),
            ],
          },
          // Discarded counterparts / seed aliases appearing later must stay blocked.
          'extraShelf': <String, dynamic>{
            'contents': <dynamic>[
              _responsiveAliasItem('omvFirst001', 'Song 1 MV Leak'),
              _responsiveAliasItem('omvSecond02', 'Song 2 MV Leak'),
              _responsiveAliasItem('omvSecond03', 'Song 3 MV Leak'),
              _responsiveAliasItem('seedATV0001', 'Seed ATV Leak'),
              _responsiveAliasItem('seedATV0002', 'Seed ATV Alt Leak'),
            ],
          },
        },
      });
      addTearDown(() => server.close(force: true));

      final provider = YouTubeMusicProvider(
        credentialStore: MemorySecureCredentialStore(),
        baseUrl: 'http://127.0.0.1:${server.port}',
      );
      addTearDown(provider.dispose);

      final radio = await provider.getTrackRadio(
        const TrackMetadata(
          providerId: 'youtube_music',
          trackId: 'ytm:seedMV00001',
          title: 'Seed MV',
          artist: 'Test Artist',
        ),
        limit: 20,
      );

      expect(
        radio.tracks.map((t) => t.trackId).toList(),
        <String>[
          'atvSecond01',
          'atvFirst002',
          'flatVid0004',
          'ugcFirst003',
        ],
      );
    },
  );

  test(
    'getTrackRadio fallback handles standalone flat playlistPanelVideoRenderer without playlistPanelRenderer',
    () async {
      final prevOverrides = HttpOverrides.current;
      HttpOverrides.global = null;
      addTearDown(() => HttpOverrides.global = prevOverrides);

      final server = await _startNextServer(<String, dynamic>{
        'contents': <String, dynamic>{
          'panelTrack': _panelVideo(
            'flatOnly001',
            'Standalone Flat Track',
            musicVideoType: 'MUSIC_VIDEO_TYPE_ATV',
          ),
        },
      });
      addTearDown(() => server.close(force: true));

      final provider = YouTubeMusicProvider(
        credentialStore: MemorySecureCredentialStore(),
        baseUrl: 'http://127.0.0.1:${server.port}',
      );
      addTearDown(provider.dispose);

      final radio = await provider.getTrackRadio(
        const TrackMetadata(
          providerId: 'youtube_music',
          trackId: 'ytm:seedMV00001',
          title: 'Seed MV',
          artist: 'Test Artist',
        ),
        limit: 10,
      );

      expect(radio.tracks, hasLength(1));
      expect(radio.tracks.single.trackId, 'flatOnly001');
      expect(radio.tracks.single.title, 'Standalone Flat Track');
    },
  );
}
