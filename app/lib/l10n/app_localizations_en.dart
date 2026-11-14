// ignore: unused_import
import 'package:intl/intl.dart' as intl;

import 'app_localizations.dart';

// ignore_for_file: type=lint

/// The translations for English (`en`).
class AppLocalizationsEn extends AppLocalizations {
  AppLocalizationsEn([String locale = 'en']) : super(locale);

  @override
  String get appTitle => 'Synk';

  @override
  String get tabChats => 'Chats';

  @override
  String get tabTransfers => 'Transfers';

  @override
  String get tabYou => 'You';

  @override
  String get fileSending => 'Sending';

  @override
  String get fileReceiving => 'Receiving';

  @override
  String get filePaused => 'Paused';

  @override
  String fileHeld(int hours) {
    return 'Held · $hours h left';
  }

  @override
  String get fileDelivered => 'Delivered';

  @override
  String get fileSaved => 'Saved';

  @override
  String get fileExpired => 'Expired';

  @override
  String get fileFailed => 'Failed';

  @override
  String fileProgress(String done, String total) {
    return '$done of $total';
  }

  @override
  String get statusSeparator => ' · ';

  @override
  String timeLeft(String time) {
    return '$time left';
  }

  @override
  String percent(int n) {
    return '$n%';
  }

  @override
  String get sendAgain => 'Send again';

  @override
  String get retry => 'Retry';

  @override
  String get pause => 'Pause';

  @override
  String get resume => 'Resume';

  @override
  String get cancel => 'Cancel';

  @override
  String get back => 'Back';

  @override
  String sizeBytes(String value) {
    return '$value B';
  }

  @override
  String sizeKilobytes(String value) {
    return '$value KB';
  }

  @override
  String sizeMegabytes(String value) {
    return '$value MB';
  }

  @override
  String sizeGigabytes(String value) {
    return '$value GB';
  }

  @override
  String durationSeconds(int n) {
    return '$n s';
  }

  @override
  String durationMinutes(int n) {
    return '$n min';
  }

  @override
  String durationHours(int n) {
    return '$n h';
  }

  @override
  String get statusOnline => 'Online';

  @override
  String get statusOffline => 'Offline';

  @override
  String get statusWaiting => 'Waiting';

  @override
  String get routeDirect => 'Direct';

  @override
  String get routeRelayed => 'Relayed';

  @override
  String get connectionBanner =>
      'No connection. Transfers resume on their own.';

  @override
  String composerHint(String name) {
    return 'Send to @$name';
  }

  @override
  String get attachFiles => 'Attach files';

  @override
  String get send => 'Send';

  @override
  String get openGallery => 'Component gallery';

  @override
  String get galleryTitle => 'Component gallery';

  @override
  String get galleryAvatars => 'Avatars and status';

  @override
  String get galleryRows => 'List rows';

  @override
  String get galleryBubbles => 'File bubbles';

  @override
  String get galleryProgress => 'Progress bars';

  @override
  String get galleryPills => 'Pills';

  @override
  String get galleryButtons => 'Buttons';

  @override
  String get galleryFields => 'Text fields';

  @override
  String get galleryToggles => 'Toggles';

  @override
  String get galleryBanner => 'Connection banner';

  @override
  String get gallerySheet => 'Transfer details sheet';

  @override
  String get galleryComposer => 'Composer';

  @override
  String get galleryScaffoldPhone => 'Scaffold, phone width';

  @override
  String get galleryScaffoldDesktop => 'Scaffold, desktop width';

  @override
  String get sampleMyDevices => 'My devices';

  @override
  String get samplePeople => 'People';

  @override
  String get sampleActive => 'Active';

  @override
  String get sampleUsernameHint => '@username';

  @override
  String get sampleAvailable => 'Available';

  @override
  String get sampleAdd => 'Add';

  @override
  String get sampleShowCode => 'Show code';

  @override
  String get sampleContinue => 'Continue with fingerprint';

  @override
  String get sampleShareInvite => 'Share invite link';

  @override
  String get sampleMobileData => 'Use mobile data';

  @override
  String get sampleMobileDataOff => 'Off: wait for Wi-Fi';

  @override
  String get sampleCompress => 'Compress when it helps';

  @override
  String sampleFrom(String name) {
    return 'From $name';
  }

  @override
  String sampleTo(String name) {
    return 'To $name';
  }

  @override
  String speed(String size) {
    return '$size/s';
  }

  @override
  String get sampleSpeed => 'Speed';

  @override
  String get sampleTimeLeft => 'Time left';

  @override
  String get sampleRoute => 'Route';

  @override
  String get sampleCompression => 'Compression';

  @override
  String get sampleVerified => 'Verified';

  @override
  String get sampleSearch => 'Search';

  @override
  String get sampleAddPerson => 'Add a person';

  @override
  String get sampleSaveDevice => 'Save a device';

  @override
  String get sampleThisDevice => 'This device';

  @override
  String get sampleSaveTo => 'Save files to';

  @override
  String get sampleSaveToValue => 'Downloads / Synk';

  @override
  String get sampleNow => 'now';

  @override
  String get sampleDone => 'Done today';

  @override
  String get galleryIcons => 'Icons';

  @override
  String sampleSmaller(int n) {
    return '$n% smaller';
  }

  @override
  String sampleParts(int done, int total) {
    return '$done of $total parts';
  }

  @override
  String get sampleWifi => 'Wi-Fi';

  @override
  String get sampleTimeToday => '14:02';

  @override
  String get sampleTimeTuesday => 'Tue';

  @override
  String get unlock => 'Unlock';

  @override
  String get unlockPromptTitle => 'Unlock Synk';

  @override
  String get unlockPromptReason => 'unlock Synk';

  @override
  String get registerPromptTitle => 'Create your Synk identity';

  @override
  String get registerPromptReason => 'create your Synk identity';

  @override
  String get rotatePromptTitle => 'Renew your Synk keys';

  @override
  String get rotatePromptReason => 'renew your Synk keys';
}
