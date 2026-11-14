@Tags(['golden'])
library;

import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:synk/components/components.dart';
import 'package:synk/gallery/gallery_samples.dart';
import 'package:synk/l10n/app_localizations.dart';
import 'package:synk/theme/glyphs.dart';
import 'package:synk/theme/tokens.dart';
import 'package:synk/theme/tone.dart';

import 'support/host.dart';

void _noop() {}

/// Gives a builder access to localised strings inside the test host.
class _L10n extends StatelessWidget {
  const _L10n(this.builder);

  final Widget Function(AppLocalizations l10n) builder;

  @override
  Widget build(BuildContext context) => builder(AppLocalizations.of(context));
}

Widget _column(List<Widget> children) => Column(
  mainAxisSize: MainAxisSize.min,
  crossAxisAlignment: CrossAxisAlignment.stretch,
  children: children,
);

void main() {
  group('SynkIcon', () {
    testWidgets('all glyphs', (t) async {
      await expectGolden(
        t,
        'icons',
        Wrap(
          spacing: 12,
          runSpacing: 12,
          children: [for (final g in SynkGlyph.values) SynkIcon(g)],
        ),
      );
    });
  });

  group('SynkAvatar', () {
    final cases = <String, Widget>{
      'avatar_person': const SynkAvatar(name: '@elena.lens'),
      'avatar_compact': const SynkAvatar(
        name: '@amina.k',
        size: SynkAvatarSize.compact,
      ),
      'avatar_large': const SynkAvatar(
        name: '@sam.mac',
        size: SynkAvatarSize.large,
      ),
      'avatar_device_laptop': const SynkAvatar.device(glyph: SynkGlyph.laptop),
      'avatar_device_phone': const SynkAvatar.device(glyph: SynkGlyph.phone),
    };
    for (final MapEntry(:key, :value) in cases.entries) {
      testWidgets(key, (t) async {
        await expectGolden(
          t,
          key,
          Align(alignment: Alignment.topLeft, child: value),
        );
      });
    }
  });

  group('StatusDot', () {
    for (final p in Presence.values) {
      testWidgets(p.name, (t) async {
        await expectGolden(
          t,
          'status_dot_${p.name}',
          Align(alignment: Alignment.topLeft, child: StatusDot(p)),
          width: 40,
        );
      });
    }
  });

  group('SynkListRow', () {
    final cases = <String, Widget Function(AppLocalizations)>{
      'row_device_online': (l) => SynkListRow(
        leading: const SynkAvatar.device(glyph: SynkGlyph.laptop),
        title: 'MacBook Pro',
        subtitle: l.statusOnline,
        subtitlePresence: Presence.online,
      ),
      'row_motion_time': (l) => SynkListRow(
        leading: const SynkAvatar(name: '@elena.lens'),
        title: '@elena.lens',
        subtitle: '${l.fileReceiving} Design_System_v3.fig · ${l.percent(64)}',
        subtitleTone: SynkTone.motion,
        trailing: SynkRowTime(l.sampleNow),
      ),
      'row_waiting': (l) => SynkListRow(
        leading: const SynkAvatar(name: '@amina.k'),
        title: '@amina.k',
        subtitle: l.fileHeld(21),
        subtitleTone: SynkTone.waiting,
        trailing: const SynkRowTime('14:02'),
      ),
      'row_done': (l) => SynkListRow(
        leading: const SynkAvatar(name: '@chen'),
        title: '@chen',
        subtitle: 'build_v4.2.apk · ${l.fileDelivered}',
        subtitleTone: SynkTone.done,
      ),
      'row_failed': (l) => SynkListRow(
        leading: const SynkAvatar(name: '@nia'),
        title: '@nia',
        subtitle: 'Budget_2026.xlsx · ${l.fileFailed}',
        subtitleTone: SynkTone.failed,
      ),
      'row_mono_action': (l) => SynkListRow(
        leading: const SynkAvatar(name: '@sam.pixel'),
        title: '@sam.pixel',
        titleMono: true,
        subtitle: l.sampleThisDevice,
        trailing: SynkRowAction(
          label: l.sampleShowCode,
          onTap: _noop,
          tone: SynkTone.motion,
        ),
      ),
      'row_toggle': (l) => SynkListRow(
        title: l.sampleMobileData,
        subtitle: l.sampleMobileDataOff,
        trailing: SynkToggle(
          value: true,
          onChanged: (_) {},
          semanticLabel: l.sampleMobileData,
        ),
      ),
      'row_progress': (l) => SynkListRow(
        leading: const SynkIcon(SynkGlyph.file, color: SynkColors.textMuted),
        title: '4K_Drone_Footage_B-Roll.mov',
        subtitle: l.percent(41),
        bottom: const SynkProgressBar(value: 0.41),
      ),
      'row_selected_inset': (l) => SynkListRow(
        inset: true,
        selected: true,
        leading: const SynkAvatar(
          name: '@elena.lens',
          size: SynkAvatarSize.compact,
        ),
        title: '@elena.lens',
        subtitle: l.fileReceiving,
        subtitleTone: SynkTone.motion,
        onTap: _noop,
      ),
      'section_labels': (l) => _column([
        SectionLabel(l.sampleMyDevices, first: true),
        SectionLabel(l.samplePeople),
      ]),
    };
    for (final MapEntry(:key, :value) in cases.entries) {
      testWidgets(key, (t) async {
        await expectGolden(t, key, _L10n(value), width: 296);
      });
    }
  });

  group('FileBubble', () {
    final cases = <String, FileItem>{
      'bubble_saved_thumbnail': GallerySamples.saved,
      'bubble_delivered_note': GallerySamples.delivered,
      'bubble_receiving': GallerySamples.receiving,
      'bubble_sending': GallerySamples.sending,
      'bubble_held': GallerySamples.held,
      'bubble_paused': GallerySamples.paused,
      'bubble_expired': GallerySamples.expired,
      'bubble_failed': GallerySamples.failed,
    };
    for (final MapEntry(:key, :value) in cases.entries) {
      testWidgets(key, (t) async {
        await expectGolden(t, key, GallerySamples.bubble(value), width: 296);
      });
    }

    testWidgets('bubble_receiving_desktop', (t) async {
      await expectGolden(
        t,
        'bubble_receiving_desktop',
        GallerySamples.bubble(
          GallerySamples.receiving,
          widthFraction: SynkSizes.bubbleFractionDesktop,
        ),
        width: 520,
      );
    });

    testWidgets('bubble_no_controls', (t) async {
      await expectGolden(
        t,
        'bubble_no_controls',
        const FileBubble(item: GallerySamples.receiving),
        width: 296,
      );
    });
  });

  group('SynkProgressBar', () {
    final cases = <String, Widget>{
      'progress_empty': const SynkProgressBar(value: 0),
      'progress_active': const SynkProgressBar(value: 0.64),
      'progress_paused': const SynkProgressBar(value: 0.38, paused: true),
      'progress_full': const SynkProgressBar(value: 1),
    };
    for (final MapEntry(:key, :value) in cases.entries) {
      testWidgets(key, (t) async {
        await expectGolden(t, key, value, width: 200);
      });
    }
  });

  group('SynkPill', () {
    for (final tone in SynkTone.values) {
      testWidgets(tone.name, (t) async {
        await expectGolden(
          t,
          'pill_${tone.name}',
          _L10n(
            (l) => Align(
              alignment: Alignment.topLeft,
              child: SynkPill(l.fileHeld(23), tone: tone),
            ),
          ),
          width: 160,
        );
      });
    }
  });

  group('Buttons', () {
    testWidgets('button_primary', (t) async {
      await expectGolden(
        t,
        'button_primary',
        _L10n((l) => PrimaryButton(label: l.sampleContinue, onPressed: _noop)),
        width: 264,
      );
    });
    testWidgets('button_secondary', (t) async {
      await expectGolden(
        t,
        'button_secondary',
        _L10n((l) => SecondaryButton(label: l.cancel, onPressed: _noop)),
        width: 264,
      );
    });
    testWidgets('icon_circle_ghost', (t) async {
      await expectGolden(
        t,
        'icon_circle_ghost',
        const Align(
          alignment: Alignment.topLeft,
          child: IconCircleButton(
            glyph: SynkGlyph.search,
            semanticLabel: 'Search',
            onPressed: _noop,
          ),
        ),
        width: 60,
      );
    });
    testWidgets('icon_circle_filled', (t) async {
      await expectGolden(
        t,
        'icon_circle_filled',
        const Align(
          alignment: Alignment.topLeft,
          child: IconCircleButton(
            glyph: SynkGlyph.plus,
            semanticLabel: 'Add',
            onPressed: _noop,
            filled: true,
          ),
        ),
        width: 60,
      );
    });
  });

  group('SynkTextField', () {
    testWidgets('field_hint_action', (t) async {
      await expectGolden(
        t,
        'field_hint_action',
        _L10n(
          (l) => SynkTextField(
            hintText: l.sampleUsernameHint,
            trailing: Text(l.sampleAdd),
          ),
        ),
        width: 264,
      );
    });
    testWidgets('field_filled_status', (t) async {
      final controller = TextEditingController(text: '@sam.pixel');
      addTearDown(controller.dispose);
      await expectGolden(
        t,
        'field_filled_status',
        _L10n(
          (l) => SynkTextField(
            controller: controller,
            trailing: Text(
              l.sampleAvailable,
              style: const TextStyle(color: SynkColors.emerald),
            ),
          ),
        ),
        width: 264,
      );
    });
  });

  group('SynkToggle', () {
    for (final on in [true, false]) {
      testWidgets(on ? 'on' : 'off', (t) async {
        await expectGolden(
          t,
          'toggle_${on ? 'on' : 'off'}',
          Align(
            alignment: Alignment.topLeft,
            child: SynkToggle(
              value: on,
              onChanged: (_) {},
              semanticLabel: 'Toggle',
            ),
          ),
          width: 60,
        );
      });
    }
  });

  testWidgets('connection_banner', (t) async {
    await expectGolden(t, 'connection_banner', const ConnectionBanner());
  });

  testWidgets('key_value_grid', (t) async {
    await expectGolden(
      t,
      'key_value_grid',
      _L10n(
        (l) => KeyValueGrid(
          entries: [
            (l.sampleSpeed, '42.5 MB/s'),
            (l.sampleTimeLeft, '2 s'),
            (l.sampleRoute, '${l.routeDirect} · ${l.sampleWifi}'),
          ],
        ),
      ),
      width: 260,
    );
  });

  testWidgets('sheet_transfer_details', (t) async {
    await expectGolden(
      t,
      'sheet_transfer_details',
      _L10n(GallerySamples.detailsSheet),
      width: 296,
    );
  });

  testWidgets('composer', (t) async {
    await expectGolden(
      t,
      'composer',
      const Composer(recipient: 'elena.lens', onAttach: _noop, onSend: _noop),
      width: 296,
    );
  });

  group('SynkScaffold', () {
    for (final tab in SynkTab.values) {
      testWidgets('phone ${tab.name}', (t) async {
        await expectGolden(
          t,
          'scaffold_phone_${tab.name}',
          SizedBox(
            height: SynkSizes.phoneFrameHeight,
            child: _L10n(
              (l) => SynkScaffold(
                currentTab: tab,
                onTabSelected: (_) {},
                chats: GallerySamples.chatsBody(l),
                transfers: GallerySamples.transfersBody(l),
                you: GallerySamples.youBody(
                  l,
                  mobileData: true,
                  compress: false,
                  onMobileData: (_) {},
                  onCompress: (_) {},
                ),
                sidebar: const SizedBox.shrink(),
              ),
            ),
          ),
          width: SynkSizes.phoneFrameWidth,
        );
      });
    }

    testWidgets('desktop', (t) async {
      await expectGolden(
        t,
        'scaffold_desktop',
        SizedBox(
          height: SynkSizes.desktopFrameHeight,
          child: _L10n(
            (l) => SynkScaffold(
              currentTab: SynkTab.chats,
              onTabSelected: (_) {},
              chats: const SizedBox.shrink(),
              transfers: const SizedBox.shrink(),
              you: const SizedBox.shrink(),
              sidebar: GallerySamples.desktopSidebar(l),
              desktopContent: GallerySamples.desktopConversation(l),
            ),
          ),
        ),
        width: SynkSizes.desktopFrameWidth,
      );
    });
  });
}
