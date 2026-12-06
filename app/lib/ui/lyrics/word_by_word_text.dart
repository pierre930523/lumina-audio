import 'package:material_ui/material_ui.dart';
import '../../models/lyric.dart';
import '../theme/lumina_tokens.dart';

class WordByWordText extends StatelessWidget {
  final LyricLine line;
  final Duration currentPosition;
  final bool isActiveLine;
  final TextAlign textAlign;
  final double fontScale;

  const WordByWordText({
    super.key,
    required this.line,
    required this.currentPosition,
    required this.isActiveLine,
    this.textAlign = TextAlign.center,
    this.fontScale = 1.0,
  });

  @override
  Widget build(BuildContext context) {
    final Widget textWidget;
    if (!isActiveLine || line.words.isEmpty) {
      textWidget = Text(
        line.text,
        textAlign: textAlign,
        style: TextStyle(
          color: isActiveLine
              ? LuminaTokens.textPrimary
              : LuminaTokens.textSecondary,
          fontSize: 28.0 * fontScale,
          fontWeight: FontWeight.w800,
          height: 1.4,
        ),
      );
    } else {
      final inheritedFontFamily = DefaultTextStyle.of(context).style.fontFamily;
      textWidget = RichText(
        textAlign: textAlign,
        text: TextSpan(
          children: line.words.map((word) {
            final sung = word.isActiveAt(currentPosition);
            return TextSpan(
              text: word.text,
              style: TextStyle(
                fontFamily: inheritedFontFamily,
                color: sung ? LuminaTokens.textPrimary : LuminaTokens.textMuted,
                fontSize: 28.0 * fontScale,
                fontWeight: FontWeight.w800,
                height: 1.4,
              ),
            );
          }).toList(),
        ),
      );
    }

    return AnimatedScale(
      scale: isActiveLine ? 1.0 : (21.0 / 28.0),
      alignment:
          textAlign == TextAlign.center ? Alignment.center : Alignment.centerLeft,
      duration: const Duration(milliseconds: 320),
      curve: Curves.easeOutCubic,
      child: textWidget,
    );
  }
}
