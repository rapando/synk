import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../components/scaffold.dart';

/// What the desktop right pane shows.
@immutable
sealed class DesktopPane {
  const DesktopPane();
}

/// Nothing selected yet.
final class EmptyPane extends DesktopPane {
  const EmptyPane();
}

final class ChatPane extends DesktopPane {
  const ChatPane(this.username);
  final String username;

  @override
  bool operator ==(Object other) =>
      other is ChatPane && other.username == username;

  @override
  int get hashCode => username.hashCode;
}

final class AlbumPane extends DesktopPane {
  const AlbumPane(this.albumId);
  final String albumId;

  @override
  bool operator ==(Object other) =>
      other is AlbumPane && other.albumId == albumId;

  @override
  int get hashCode => albumId.hashCode;
}

final class TransfersPane extends DesktopPane {
  const TransfersPane();
}

final class YouPane extends DesktopPane {
  const YouPane();
}

final class AddPersonPane extends DesktopPane {
  const AddPersonPane();
}

/// The phone tab and the desktop pane.
@immutable
class ShellState {
  const ShellState({this.tab = SynkTab.chats, this.pane = const EmptyPane()});

  final SynkTab tab;
  final DesktopPane pane;

  ShellState copyWith({SynkTab? tab, DesktopPane? pane}) =>
      ShellState(tab: tab ?? this.tab, pane: pane ?? this.pane);
}

class ShellNotifier extends Notifier<ShellState> {
  @override
  ShellState build() => const ShellState();

  void selectTab(SynkTab tab) => state = state.copyWith(tab: tab);

  void showPane(DesktopPane pane) => state = state.copyWith(pane: pane);

  void reset() => state = const ShellState();
}

final shellProvider = NotifierProvider<ShellNotifier, ShellState>(
  ShellNotifier.new,
);
