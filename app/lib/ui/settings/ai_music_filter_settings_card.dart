import 'package:material_ui/material_ui.dart';

import '../../services/ai_music_filter_service.dart';
import '../../services/recommendation_settings_controller.dart';
import '../theme/lumina_tokens.dart';
import 'settings_widgets.dart';

class AiMusicFilterSettingsCard extends StatelessWidget {
  final RecommendationSettingsController recommendationSettings;
  final AiMusicFilterService? aiFilterService;

  const AiMusicFilterSettingsCard({
    super.key,
    required this.recommendationSettings,
    this.aiFilterService,
  });

  @override
  Widget build(BuildContext context) {
    final listenable = aiFilterService != null
        ? Listenable.merge([recommendationSettings, aiFilterService!])
        : recommendationSettings;

    return ListenableBuilder(
      listenable: listenable,
      builder: (context, _) {
        final filterOn = recommendationSettings.filterAiMusicEnabled;
        final badgeOn = recommendationSettings.showAiMusicBadge;
        final svc = aiFilterService;
        final entryCount = svc?.entryCount ?? 0;
        final refreshing = svc?.isRefreshing ?? false;
        final err = svc?.lastError;

        return SettingsGroupCard(
          title: 'AI 生成音樂過濾',
          description:
              '非同步拉取並快取 Soul Over AI 與 AiSList 社群公開清單（單次上限 8 MB），略過自動接播與首頁推薦中的疑似 AI 曲目。',
          children: [
            SettingsSwitchRow(
              key: const Key('switch_filter_ai_music'),
              title: '過濾疑似 AI 音樂',
              subtitle: '開啟後將於 Autoplay 自動接播與首頁推薦區塊自動略過命中清單之藝人與曲目。',
              value: filterOn,
              onChanged: recommendationSettings.setFilterAiMusicEnabled,
            ),
            const Divider(color: LuminaTokens.glassCardDivider, height: 1),
            SettingsSwitchRow(
              key: const Key('switch_show_ai_music_badge'),
              title: '在曲目列顯示疑似 AI 標記',
              subtitle: '於曲庫、串流清單與近期播放列顯示低調「疑似 AI」標籤提示（不影響手動點擊播放）。',
              value: badgeOn,
              onChanged: recommendationSettings.setShowAiMusicBadge,
            ),
            if (svc != null) ...[
              const Divider(color: LuminaTokens.glassCardDivider, height: 1),
              Padding(
                padding: const EdgeInsets.symmetric(
                  horizontal: LuminaTokens.spaceMd + LuminaTokens.space2xs,
                  vertical: LuminaTokens.spaceSm,
                ),
                child: Row(
                  children: [
                    Expanded(
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          Text(
                            entryCount > 0
                                ? '目前已快取 $entryCount 筆社群特徵規則'
                                : '尚未載入社群黑名單快取',
                            style: const TextStyle(
                              color: LuminaTokens.textSecondary,
                              fontSize: 12.5,
                              fontWeight: FontWeight.w500,
                            ),
                          ),
                          if (err != null && err.trim().isNotEmpty) ...[
                            const SizedBox(height: 2),
                            Text(
                              err,
                              maxLines: 2,
                              overflow: TextOverflow.ellipsis,
                              style: const TextStyle(
                                color: LuminaTokens.statusWarning,
                                fontSize: 11.5,
                              ),
                            ),
                          ],
                        ],
                      ),
                    ),
                    const SizedBox(width: LuminaTokens.spaceSm),
                    OutlinedButton.icon(
                      key: const Key('btn_refresh_ai_blocklist'),
                      style: LuminaSettingsStyles.outlinedButtonStyle(),
                      onPressed: refreshing ? null : () => svc.refreshNow(),
                      icon: refreshing
                          ? const SizedBox(
                              width: 13,
                              height: 13,
                              child: CircularProgressIndicator(strokeWidth: 2),
                            )
                          : const Icon(Icons.sync_rounded, size: 15),
                      label: Text(
                        refreshing ? '更新中…' : '立即更新清單',
                        style: const TextStyle(fontSize: 12),
                      ),
                    ),
                  ],
                ),
              ),
            ],
          ],
        );
      },
    );
  }
}
