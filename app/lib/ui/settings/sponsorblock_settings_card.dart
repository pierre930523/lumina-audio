import 'package:material_ui/material_ui.dart';

import '../../models/sponsorblock_models.dart';
import '../../services/sponsorblock_settings_controller.dart';
import '../theme/lumina_tokens.dart';
import 'settings_widgets.dart';

class SponsorBlockSettingsCard extends StatelessWidget {
  final SponsorBlockSettingsController controller;

  const SponsorBlockSettingsCard({super.key, required this.controller});

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: controller,
      builder: (context, _) {
        final enabled = controller.enabled;
        final selected = controller.enabledCategories;

        return SettingsGroupCard(
          title: 'YouTube Music 智慧跳段 (SponsorBlock)',
          description:
              '採用 SHA-256 隱私前綴（僅傳送前 4 位十六進位雜湊）查詢社群標記，自動略過 MV 非音樂橋段與贊助廣告，不洩漏完整曲目 ID。',
          children: [
            SettingsSwitchRow(
              key: const Key('switch_ytm_sponsorblock_enabled'),
              title: 'YouTube Music 自動跳過非音樂／贊助片段 (SponsorBlock)',
              subtitle:
                  '播放進入已勾選分類的標記區間時，自動快轉至段落結束並顯示提示。',
              value: enabled,
              onChanged: controller.setEnabled,
            ),
            const Divider(color: LuminaTokens.glassCardDivider, height: 1),
            Padding(
              padding: const EdgeInsets.symmetric(
                horizontal: LuminaTokens.spaceMd + LuminaTokens.space2xs,
                vertical: LuminaTokens.spaceSm,
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    '啟用的跳過分類',
                    style: TextStyle(
                      color: enabled
                          ? LuminaTokens.textPrimary
                          : LuminaTokens.textDisabled,
                      fontSize: 13.5,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                  const SizedBox(height: 4),
                  Text(
                    '預設啟用「非音樂片段」、「置入廣告／贊助工商」與「自我推廣」，可依個人聆聽習慣自由增減。',
                    style: TextStyle(
                      color: enabled
                          ? LuminaTokens.textMuted
                          : LuminaTokens.textDisabled,
                      fontSize: 12,
                      height: 1.35,
                    ),
                  ),
                  const SizedBox(height: LuminaTokens.spaceSm),
                  Wrap(
                    spacing: 6,
                    runSpacing: 6,
                    children: [
                      for (final cat in SponsorBlockCategory.values)
                        Tooltip(
                          message: cat.description,
                          child: LuminaSettingsStyles.frostedSegmentChip(
                            key: Key('chip_sponsorblock_${cat.id}'),
                            label: cat.label,
                            selected: selected.contains(cat),
                            disabled: !enabled,
                            onSelected: enabled
                                ? (next) =>
                                      controller.setCategoryEnabled(cat, next)
                                : null,
                          ),
                        ),
                    ],
                  ),
                ],
              ),
            ),
          ],
        );
      },
    );
  }
}
