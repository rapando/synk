import 'package:material_ui/material_ui.dart';

import 'tokens.dart';

/// What a coloured piece of text or an icon means. Colour is state: cyan is
/// motion or the primary action, emerald is done, amber is waiting, rose is
/// failed; everything else is neutral.
enum SynkTone {
  high,
  muted,
  motion,
  done,
  waiting,
  failed;

  Color get color => switch (this) {
    SynkTone.high => SynkColors.textHigh,
    SynkTone.muted => SynkColors.textMuted,
    SynkTone.motion => SynkColors.cyan,
    SynkTone.done => SynkColors.emerald,
    SynkTone.waiting => SynkColors.amber,
    SynkTone.failed => SynkColors.rose,
  };
}
