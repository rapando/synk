import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../l10n/app_localizations.dart';
import '../theme/glyphs.dart';
import '../theme/tokens.dart';
import '../theme/tone.dart';
import '../theme/typography.dart';

/// Sample content for the component gallery and golden tests. File names,
/// usernames, and sizes are fixture data; all interface words come from
/// localisation.
abstract final class GallerySamples {
  static const String elena = '@elena.lens';
  static const String amina = '@amina.k';
  static const String chen = '@chen';
  static const String samMac = '@sam.mac';
  static const String myUsername = '@sam.pixel';
  static const String macBook = 'MacBook Pro';
  static const String iPhone = 'iPhone';
  static const String pixel = 'Pixel 9';
  static const String nia = '@nia';
  static const String juma = '@juma.w';
  static const String note = 'Raw frames from day 2, as promised.';

  static const int _mb = 1000 * 1000;

  static const FileItem saved = FileItem(
    name: 'Cinematic_Roll_04.mov',
    direction: FileDirection.incoming,
    state: FileState.saved,
    totalBytes: 1400 * _mb,
  );
  static const FileItem delivered = FileItem(
    name: 'Iceland_RAWs.tar.gz',
    direction: FileDirection.outgoing,
    state: FileState.delivered,
    totalBytes: 420 * _mb,
    note: note,
  );
  static const FileItem receiving = FileItem(
    name: 'Design_System_v3.fig',
    direction: FileDirection.incoming,
    state: FileState.receiving,
    totalBytes: 180 * _mb,
    doneBytes: 115 * _mb,
    timeLeft: Duration(seconds: 2),
  );
  static const FileItem sending = FileItem(
    name: '4K_Drone_Footage_B-Roll.mov',
    direction: FileDirection.outgoing,
    state: FileState.sending,
    totalBytes: 2100 * _mb,
    doneBytes: 861 * _mb,
    timeLeft: Duration(minutes: 3),
  );
  static const FileItem held = FileItem(
    name: 'Contract_draft.pdf',
    direction: FileDirection.outgoing,
    state: FileState.held(21),
    totalBytes: 2100 * 1000,
  );
  static const FileItem paused = FileItem(
    name: 'Site_survey.zip',
    direction: FileDirection.outgoing,
    state: FileState.paused,
    totalBytes: 815 * _mb,
    doneBytes: 310 * _mb,
  );
  static const FileItem expired = FileItem(
    name: 'Old_plans.dwg',
    direction: FileDirection.outgoing,
    state: FileState.expired,
    totalBytes: 48 * _mb,
  );
  static const FileItem failed = FileItem(
    name: 'Budget_2026.xlsx',
    direction: FileDirection.incoming,
    state: FileState.failed,
    totalBytes: 3400 * 1000,
  );

  static const List<FileItem> allFiles = [
    saved,
    delivered,
    receiving,
    sending,
    held,
    paused,
    expired,
    failed,
  ];

  static void _noop() {}

  /// A bubble for [item] with every applicable control wired to a no-op.
  static FileBubble bubble(
    FileItem item, {
    double widthFraction = SynkSizes.bubbleFraction,
  }) => FileBubble(
    item: item,
    thumbnail: item == saved ? const SynkThumbnailPlaceholder() : null,
    onTap: _noop,
    onPause: _noop,
    onResume: _noop,
    onSendAgain: _noop,
    onRetry: _noop,
    widthFraction: widthFraction,
  );

  static List<Widget> bubbles(
    AppLocalizations l10n, {
    double widthFraction = SynkSizes.bubbleFraction,
  }) => [
    for (var i = 0; i < allFiles.length; i++) ...[
      if (i > 0) const SizedBox(height: SynkSpace.s10),
      bubble(allFiles[i], widthFraction: widthFraction),
    ],
  ];

  static String _join(AppLocalizations l10n, List<String> parts) =>
      parts.join(l10n.statusSeparator);

  static List<Widget> chatRows(AppLocalizations l10n, {VoidCallback? onTap}) =>
      [
        SectionLabel(l10n.sampleMyDevices, first: true),
        SynkListRow(
          leading: const SynkAvatar.device(glyph: SynkGlyph.laptop),
          title: macBook,
          subtitle: l10n.statusOnline,
          subtitlePresence: Presence.online,
          onTap: onTap,
        ),
        SynkListRow(
          leading: const SynkAvatar.device(glyph: SynkGlyph.phone),
          title: iPhone,
          subtitle: l10n.statusOffline,
          subtitlePresence: Presence.offline,
          onTap: onTap,
        ),
        SectionLabel(l10n.samplePeople),
        SynkListRow(
          leading: const SynkAvatar(name: elena),
          title: elena,
          subtitle: _join(l10n, [
            '${l10n.fileReceiving} ${receiving.name}',
            l10n.percent(64),
          ]),
          subtitleTone: SynkTone.motion,
          trailing: SynkRowTime(l10n.sampleNow),
          onTap: onTap,
        ),
        SynkListRow(
          leading: const SynkAvatar(name: amina),
          title: amina,
          subtitle: _join(l10n, [held.name, l10n.fileHeld(21)]),
          subtitleTone: SynkTone.waiting,
          trailing: SynkRowTime(l10n.sampleTimeToday),
          onTap: onTap,
        ),
        SynkListRow(
          leading: const SynkAvatar(name: chen),
          title: chen,
          subtitle: _join(l10n, ['build_v4.2.apk', l10n.fileDelivered]),
          trailing: SynkRowTime(l10n.sampleTimeTuesday),
          onTap: onTap,
        ),
        SynkListRow(
          leading: const SynkAvatar(name: nia),
          title: nia,
          subtitle: _join(l10n, [failed.name, l10n.fileFailed]),
          subtitleTone: SynkTone.failed,
          onTap: onTap,
        ),
        SynkListRow(
          leading: const SynkAvatar(name: juma),
          title: juma,
          subtitle: l10n.statusWaiting,
          trailing: SynkRowAction(label: l10n.cancel, onTap: _noop),
        ),
      ];

  static List<Widget> youRows(
    AppLocalizations l10n, {
    required bool mobileData,
    required bool compress,
    required ValueChanged<bool> onMobileData,
    required ValueChanged<bool> onCompress,
  }) => [
    SynkListRow(
      leading: const SynkAvatar(name: myUsername),
      title: myUsername,
      titleMono: true,
      subtitle: _join(l10n, [l10n.sampleThisDevice, pixel]),
      trailing: SynkRowAction(
        label: l10n.sampleShowCode,
        onTap: _noop,
        tone: SynkTone.motion,
      ),
    ),
    SectionLabel(l10n.sampleMyDevices),
    const SynkListRow(
      leading: SynkIcon(SynkGlyph.laptop, color: SynkColors.textMuted),
      title: macBook,
      subtitle: samMac,
      subtitleMono: true,
    ),
    SynkListRow(
      leading: SynkIcon(SynkGlyph.plus, color: SynkTone.motion.color),
      title: l10n.sampleSaveDevice,
      titleTone: SynkTone.motion,
      onTap: _noop,
    ),
    SectionLabel(l10n.tabTransfers),
    SynkListRow(
      title: l10n.sampleMobileData,
      subtitle: l10n.sampleMobileDataOff,
      trailing: SynkToggle(
        value: mobileData,
        onChanged: onMobileData,
        semanticLabel: l10n.sampleMobileData,
      ),
    ),
    SynkListRow(
      title: l10n.sampleCompress,
      trailing: SynkToggle(
        value: compress,
        onChanged: onCompress,
        semanticLabel: l10n.sampleCompress,
      ),
    ),
    SynkListRow(title: l10n.sampleSaveTo, subtitle: l10n.sampleSaveToValue),
  ];

  static List<Widget> transferRows(AppLocalizations l10n) => [
    SectionLabel(
      _join(l10n, [l10n.sampleActive, l10n.speed(formatBytes(l10n, 94 * _mb))]),
    ),
    SynkListRow(
      leading: const SynkIcon(SynkGlyph.file, color: SynkColors.textMuted),
      title: sending.name,
      subtitle: _join(l10n, [
        l10n.sampleTo(macBook),
        l10n.percent(41),
        l10n.timeLeft(formatDuration(l10n, const Duration(minutes: 3))),
      ]),
      bottom: SynkProgressBar(value: sending.progress),
    ),
    SynkListRow(
      leading: const SynkIcon(SynkGlyph.file, color: SynkColors.textMuted),
      title: paused.name,
      subtitle: _join(l10n, [l10n.sampleTo(amina), l10n.filePaused]),
      bottom: SynkProgressBar(value: paused.progress, paused: true),
    ),
    SectionLabel(l10n.statusWaiting),
    SynkListRow(
      leading: const SynkIcon(SynkGlyph.clock, color: SynkColors.textMuted),
      title: held.name,
      subtitle: _join(l10n, [l10n.sampleTo(amina), l10n.fileHeld(21)]),
      subtitleTone: SynkTone.waiting,
    ),
    SectionLabel(l10n.sampleDone),
    SynkListRow(
      leading: SynkIcon(SynkGlyph.check, color: SynkTone.done.color),
      title: delivered.name,
      subtitle: _join(l10n, [
        l10n.sampleTo(elena),
        formatBytes(l10n, delivered.totalBytes),
      ]),
    ),
  ];

  static Widget detailsSheet(AppLocalizations l10n) => SynkSheet(
    children: [
      Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text(receiving.name, style: SynkText.titleSmall),
          Text(l10n.sampleFrom(elena), style: SynkText.caption),
        ],
      ),
      Row(
        crossAxisAlignment: CrossAxisAlignment.baseline,
        textBaseline: TextBaseline.alphabetic,
        children: [
          Text(l10n.percent(64), style: SynkText.monoDisplay),
          const SizedBox(width: SynkSpace.s8),
          Text(
            formatProgress(l10n, receiving.doneBytes, receiving.totalBytes),
            style: SynkText.body.copyWith(color: SynkColors.textMuted),
          ),
        ],
      ),
      SynkProgressBar(value: receiving.progress),
      KeyValueGrid(
        entries: [
          (l10n.sampleSpeed, l10n.speed(formatBytes(l10n, 42500 * 1000))),
          (
            l10n.sampleTimeLeft,
            formatDuration(l10n, const Duration(seconds: 2)),
          ),
          (l10n.sampleRoute, _join(l10n, [l10n.routeDirect, l10n.sampleWifi])),
          (l10n.sampleCompression, l10n.sampleSmaller(34)),
          (l10n.sampleVerified, l10n.sampleParts(16, 24)),
        ],
      ),
      Row(
        children: [
          Expanded(
            child: SecondaryButton(label: l10n.cancel, onPressed: _noop),
          ),
          const SizedBox(width: SynkSpace.s10),
          Expanded(
            child: PrimaryButton(label: l10n.pause, onPressed: _noop),
          ),
        ],
      ),
    ],
  );

  static Widget _topBar(String title, {List<Widget> actions = const []}) =>
      Padding(
        padding: const EdgeInsets.fromLTRB(
          SynkSpace.s16,
          SynkSpace.s14,
          SynkSpace.s12,
          SynkSpace.s8,
        ),
        child: Row(
          children: [
            Expanded(child: Text(title, style: SynkText.title)),
            ...actions,
          ],
        ),
      );

  static Widget _list(List<Widget> children) => ListView(
    padding: const EdgeInsets.fromLTRB(
      SynkSpace.s16,
      SynkSpace.s4,
      SynkSpace.s16,
      SynkSpace.s16,
    ),
    children: children,
  );

  static Widget chatsBody(AppLocalizations l10n) => Column(
    crossAxisAlignment: CrossAxisAlignment.stretch,
    children: [
      _topBar(
        l10n.tabChats,
        actions: [
          IconCircleButton(
            glyph: SynkGlyph.search,
            semanticLabel: l10n.sampleSearch,
            onPressed: _noop,
          ),
          IconCircleButton(
            glyph: SynkGlyph.plus,
            semanticLabel: l10n.sampleAddPerson,
            onPressed: _noop,
            filled: true,
          ),
        ],
      ),
      Expanded(child: _list(chatRows(l10n, onTap: _noop))),
    ],
  );

  static Widget transfersBody(AppLocalizations l10n) => Column(
    crossAxisAlignment: CrossAxisAlignment.stretch,
    children: [
      _topBar(
        l10n.tabTransfers,
        actions: [SynkRowAction(label: l10n.pause, onTap: _noop)],
      ),
      Expanded(child: _list(transferRows(l10n))),
    ],
  );

  static Widget youBody(
    AppLocalizations l10n, {
    required bool mobileData,
    required bool compress,
    required ValueChanged<bool> onMobileData,
    required ValueChanged<bool> onCompress,
  }) => Column(
    crossAxisAlignment: CrossAxisAlignment.stretch,
    children: [
      _topBar(l10n.tabYou),
      Expanded(
        child: _list(
          youRows(
            l10n,
            mobileData: mobileData,
            compress: compress,
            onMobileData: onMobileData,
            onCompress: onCompress,
          ),
        ),
      ),
    ],
  );

  static Widget desktopSidebar(AppLocalizations l10n) => Column(
    crossAxisAlignment: CrossAxisAlignment.stretch,
    children: [
      SectionLabel(l10n.sampleMyDevices, first: true, inset: true),
      SynkListRow(
        inset: true,
        leading: const SynkIcon(SynkGlyph.phone, color: SynkColors.textMuted),
        title: pixel,
        subtitle: l10n.statusOnline,
        subtitlePresence: Presence.online,
        onTap: _noop,
      ),
      SectionLabel(l10n.samplePeople, inset: true),
      SynkListRow(
        inset: true,
        selected: true,
        leading: const SynkAvatar(name: elena, size: SynkAvatarSize.compact),
        title: elena,
        subtitle: _join(l10n, [l10n.fileReceiving, l10n.percent(64)]),
        subtitleTone: SynkTone.motion,
        onTap: _noop,
      ),
      SynkListRow(
        inset: true,
        leading: const SynkAvatar(name: amina, size: SynkAvatarSize.compact),
        title: amina,
        subtitle: l10n.fileHeld(21),
        subtitleTone: SynkTone.waiting,
        onTap: _noop,
      ),
      const Spacer(),
      SynkListRow(
        inset: true,
        leading: const SynkIcon(SynkGlyph.swap, color: SynkColors.textMuted),
        title: _join(l10n, [
          l10n.sampleActive,
          l10n.speed(formatBytes(l10n, 94 * _mb)),
        ]),
        titleTone: SynkTone.muted,
        onTap: _noop,
      ),
    ],
  );

  static Widget desktopConversation(AppLocalizations l10n) => Column(
    crossAxisAlignment: CrossAxisAlignment.stretch,
    children: [
      Container(
        padding: const EdgeInsets.symmetric(
          vertical: SynkSpace.s12,
          horizontal: SynkSpace.s16,
        ),
        decoration: const BoxDecoration(
          border: Border(
            bottom: BorderSide(
              color: SynkColors.line,
              width: SynkSizes.hairline,
            ),
          ),
        ),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(elena, style: SynkText.titleSmall),
            Row(
              children: [
                const StatusDot(Presence.online),
                const SizedBox(width: SynkSpace.s5),
                Text(l10n.routeDirect, style: SynkText.status),
              ],
            ),
          ],
        ),
      ),
      Expanded(
        child: ListView(
          padding: const EdgeInsets.symmetric(
            vertical: SynkSpace.s14,
            horizontal: SynkSpace.s16,
          ),
          children: [
            bubble(delivered, widthFraction: SynkSizes.bubbleFractionDesktop),
            const SizedBox(height: SynkSpace.s10),
            bubble(receiving, widthFraction: SynkSizes.bubbleFractionDesktop),
          ],
        ),
      ),
    ],
  );
}
