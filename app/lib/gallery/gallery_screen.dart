import 'package:material_ui/material_ui.dart';

import '../components/components.dart';
import '../l10n/app_localizations.dart';
import '../theme/glyphs.dart';
import '../theme/tokens.dart';
import '../theme/tone.dart';
import '../theme/typography.dart';
import 'gallery_samples.dart';

/// Debug-only screen showing every component in every state on the dark
/// canvas, for visual review against the approved mockups.
class GalleryScreen extends StatefulWidget {
  const GalleryScreen({super.key});

  static const String routeName = '/gallery';

  @override
  State<GalleryScreen> createState() => _GalleryScreenState();
}

class _GalleryScreenState extends State<GalleryScreen> {
  bool _mobileData = true;
  bool _compress = false;
  SynkTab _phoneTab = SynkTab.chats;
  final _username = TextEditingController(text: GallerySamples.myUsername);
  final _addField = TextEditingController();

  @override
  void dispose() {
    _username.dispose();
    _addField.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    return Scaffold(
      backgroundColor: SynkColors.canvas,
      body: SafeArea(
        child: DefaultTextStyle(
          style: SynkText.body,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Padding(
                padding: const EdgeInsets.fromLTRB(
                  SynkSpace.s8,
                  SynkSpace.s8,
                  SynkSpace.gutter,
                  SynkSpace.s4,
                ),
                child: Row(
                  children: [
                    IconCircleButton(
                      glyph: SynkGlyph.back,
                      semanticLabel: l10n.back,
                      onPressed: () => Navigator.of(context).maybePop(),
                    ),
                    const SizedBox(width: SynkSpace.s8),
                    Expanded(
                      child: Semantics(
                        header: true,
                        child: Text(l10n.galleryTitle, style: SynkText.title),
                      ),
                    ),
                  ],
                ),
              ),
              Expanded(
                child: ListView(
                  padding: const EdgeInsets.fromLTRB(
                    SynkSpace.gutter,
                    0,
                    SynkSpace.gutter,
                    SynkSpace.s32,
                  ),
                  children: [
                    ..._column(l10n),
                    _Heading(l10n.galleryScaffoldPhone),
                    Center(child: _phoneFrame(l10n)),
                    _Heading(l10n.galleryScaffoldDesktop),
                    SingleChildScrollView(
                      scrollDirection: Axis.horizontal,
                      child: _desktopFrame(l10n),
                    ),
                  ],
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }

  List<Widget> _column(AppLocalizations l10n) => [
    for (final section in _sections(l10n))
      Center(
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: SynkSizes.galleryColumn),
          child: SizedBox(width: double.infinity, child: section),
        ),
      ),
  ];

  List<Widget> _sections(AppLocalizations l10n) => [
    _Heading(l10n.galleryIcons),
    Wrap(
      spacing: SynkSpace.s16,
      runSpacing: SynkSpace.s12,
      children: [
        for (final g in SynkGlyph.values) SynkIcon(g, semanticLabel: g.name),
      ],
    ),
    _Heading(l10n.galleryAvatars),
    Wrap(
      spacing: SynkSpace.s16,
      runSpacing: SynkSpace.s12,
      crossAxisAlignment: WrapCrossAlignment.center,
      children: const [
        SynkAvatar(name: GallerySamples.elena),
        SynkAvatar(name: GallerySamples.amina, size: SynkAvatarSize.compact),
        SynkAvatar(name: GallerySamples.samMac, size: SynkAvatarSize.large),
        SynkAvatar.device(glyph: SynkGlyph.laptop),
        SynkAvatar.device(glyph: SynkGlyph.phone),
        StatusDot(Presence.online, announce: true),
        StatusDot(Presence.offline, announce: true),
        StatusDot(Presence.waiting, announce: true),
      ],
    ),
    _Heading(l10n.galleryRows),
    ...GallerySamples.chatRows(l10n, onTap: () {}),
    ...GallerySamples.youRows(
      l10n,
      mobileData: _mobileData,
      compress: _compress,
      onMobileData: (v) => setState(() => _mobileData = v),
      onCompress: (v) => setState(() => _compress = v),
    ),
    ...GallerySamples.transferRows(l10n),
    _Heading(l10n.galleryBubbles),
    ...GallerySamples.bubbles(l10n),
    _Heading(l10n.galleryProgress),
    const _Spaced(
      children: [
        SynkProgressBar(value: 0),
        SynkProgressBar(value: 0.64),
        SynkProgressBar(value: 0.38, paused: true),
        SynkProgressBar(value: 1),
      ],
    ),
    _Heading(l10n.galleryPills),
    Wrap(
      spacing: SynkSpace.s8,
      runSpacing: SynkSpace.s8,
      children: [
        SynkPill(l10n.routeDirect, tone: SynkTone.done),
        SynkPill(l10n.routeRelayed, tone: SynkTone.motion),
        SynkPill(l10n.fileHeld(23), tone: SynkTone.waiting),
        SynkPill(l10n.fileFailed, tone: SynkTone.failed),
        SynkPill(l10n.statusOffline),
      ],
    ),
    _Heading(l10n.galleryButtons),
    _Spaced(
      children: [
        PrimaryButton(label: l10n.sampleContinue, onPressed: () {}),
        SecondaryButton(label: l10n.sampleShareInvite, onPressed: () {}),
        Row(
          children: [
            Expanded(
              child: SecondaryButton(label: l10n.cancel, onPressed: () {}),
            ),
            const SizedBox(width: SynkSpace.s10),
            Expanded(
              child: PrimaryButton(label: l10n.pause, onPressed: () {}),
            ),
          ],
        ),
        Row(
          children: [
            IconCircleButton(
              glyph: SynkGlyph.search,
              semanticLabel: l10n.sampleSearch,
              onPressed: () {},
            ),
            IconCircleButton(
              glyph: SynkGlyph.plus,
              semanticLabel: l10n.sampleAddPerson,
              onPressed: () {},
              filled: true,
            ),
          ],
        ),
      ],
    ),
    _Heading(l10n.galleryFields),
    _Spaced(
      children: [
        SynkTextField(
          controller: _username,
          trailing: Text(
            l10n.sampleAvailable,
            style: SynkText.caption.copyWith(color: SynkColors.emerald),
          ),
        ),
        SynkTextField(
          controller: _addField,
          hintText: l10n.sampleUsernameHint,
          trailing: SynkTappable(
            onTap: () {},
            alignment: AlignmentDirectional.centerEnd,
            child: Text(
              l10n.sampleAdd,
              style: SynkText.actionStrong.copyWith(color: SynkColors.cyan),
            ),
          ),
        ),
      ],
    ),
    _Heading(l10n.galleryToggles),
    Row(
      children: [
        SynkToggle(
          value: _mobileData,
          onChanged: (v) => setState(() => _mobileData = v),
          semanticLabel: l10n.sampleMobileData,
        ),
        SynkToggle(
          value: _compress,
          onChanged: (v) => setState(() => _compress = v),
          semanticLabel: l10n.sampleCompress,
        ),
      ],
    ),
    _Heading(l10n.galleryBanner),
    const ConnectionBanner(),
    _Heading(l10n.gallerySheet),
    GallerySamples.detailsSheet(l10n),
    _Heading(l10n.galleryComposer),
    Composer(
      recipient: GallerySamples.elena.substring(1),
      onAttach: () {},
      onSend: () {},
    ),
  ];

  Widget _phoneFrame(AppLocalizations l10n) => Container(
    width: SynkSizes.phoneFrameWidth,
    height: SynkSizes.phoneFrameHeight,
    clipBehavior: Clip.antiAlias,
    decoration: BoxDecoration(
      borderRadius: BorderRadius.circular(SynkRadii.frame),
      border: Border.all(color: SynkColors.grab, width: SynkSizes.hairline),
    ),
    child: SynkScaffold(
      currentTab: _phoneTab,
      onTabSelected: (t) => setState(() => _phoneTab = t),
      chats: GallerySamples.chatsBody(l10n),
      transfers: GallerySamples.transfersBody(l10n),
      you: GallerySamples.youBody(
        l10n,
        mobileData: _mobileData,
        compress: _compress,
        onMobileData: (v) => setState(() => _mobileData = v),
        onCompress: (v) => setState(() => _compress = v),
      ),
      sidebar: const SizedBox.shrink(),
    ),
  );

  Widget _desktopFrame(AppLocalizations l10n) => Container(
    width: SynkSizes.desktopFrameWidth,
    height: SynkSizes.desktopFrameHeight,
    clipBehavior: Clip.antiAlias,
    decoration: BoxDecoration(
      borderRadius: BorderRadius.circular(SynkRadii.bubble),
      border: Border.all(color: SynkColors.grab, width: SynkSizes.hairline),
    ),
    child: SynkScaffold(
      currentTab: SynkTab.chats,
      onTabSelected: (_) {},
      chats: const SizedBox.shrink(),
      transfers: const SizedBox.shrink(),
      you: const SizedBox.shrink(),
      sidebar: GallerySamples.desktopSidebar(l10n),
      desktopContent: GallerySamples.desktopConversation(l10n),
    ),
  );
}

class _Heading extends StatelessWidget {
  const _Heading(this.text);

  final String text;

  @override
  Widget build(BuildContext context) => Padding(
    padding: const EdgeInsets.only(top: SynkSpace.s32, bottom: SynkSpace.s12),
    child: Semantics(
      header: true,
      child: Text(text, style: SynkText.titleSmall),
    ),
  );
}

class _Spaced extends StatelessWidget {
  const _Spaced({required this.children});

  final List<Widget> children;

  @override
  Widget build(BuildContext context) => Column(
    crossAxisAlignment: CrossAxisAlignment.stretch,
    children: [
      for (var i = 0; i < children.length; i++) ...[
        if (i > 0) const SizedBox(height: SynkSpace.s12),
        children[i],
      ],
    ],
  );
}
