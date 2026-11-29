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
    String _temp0 = intl.Intl.pluralLogic(
      hours,
      locale: localeName,
      other: 'Held · $hours h left',
      zero: 'Held · < 1 h left',
    );
    return '$_temp0';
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
  String get attachPhotosAndVideos => 'Photos and videos';

  @override
  String get attachFilesChoice => 'Files';

  @override
  String get preparing => 'Preparing';

  @override
  String get preparingBody =>
      'Getting your originals ready. Large videos take a moment.';

  @override
  String get notEnoughSpaceForMedia =>
      'Not enough free space to prepare these files. Free up some space and try again.';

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

  @override
  String get startFailed => 'Synk couldn\'t start.';

  @override
  String get startNoServerAddress =>
      'This build has no server address. Download Synk from your server\'s page.';

  @override
  String get tryAgain => 'Try again';

  @override
  String get setUpTitle => 'Pick a username';

  @override
  String get setUpSubtitle => 'This is how people find this device.';

  @override
  String get usernameLabel => 'Username';

  @override
  String get usernameRule => '3–24 characters: a–z, 0–9, dot and underscore.';

  @override
  String usernameTaken(String name) {
    return '@$name is taken.';
  }

  @override
  String get continueFingerprint => 'Continue with fingerprint';

  @override
  String get continueTouchId => 'Continue with Touch ID';

  @override
  String get continuePlain => 'Continue';

  @override
  String get setUpServerNotice =>
      'The server operator can see the name, type, size and speed of files you send or receive. File contents are never sent.';

  @override
  String get scanCode => 'Scan a code';

  @override
  String get scanHint => 'Point the camera at the code on your other device.';

  @override
  String get scanNotSynk => 'That isn\'t a Synk code.';

  @override
  String get scanCameraDenied =>
      'Synk needs the camera to scan a code. You can allow it in Settings.';

  @override
  String get scanCameraUnavailable => 'The camera isn\'t available.';

  @override
  String get openSettings => 'Open Settings';

  @override
  String get scanFromPhone => 'Scan this code from your phone.';

  @override
  String isYourDeviceTitle(String name) {
    return 'Is @$name your device?';
  }

  @override
  String get isYourDeviceBody => 'Only say yes if it is a device you own.';

  @override
  String get yesMyDevice => 'Yes, it\'s mine';

  @override
  String get noNotMine => 'No, it isn\'t';

  @override
  String get setUpFootnote => 'No password. Your key never leaves this device.';

  @override
  String get noScreenLock => 'Set a screen lock to use Synk.';

  @override
  String get noScreenLockMac =>
      'Set a login password in System Settings to use Synk.';

  @override
  String get noScreenLockDetail =>
      'Synk uses your PIN, pattern or fingerprint to protect your key.';

  @override
  String get keyCreateFailedMac => 'Synk couldn\'t create its key on this Mac.';

  @override
  String get approvalWaitingTitle => 'Waiting for approval';

  @override
  String approvalWaitingBody(String name) {
    return '@$name is registered. The person running this Synk server needs to approve it before you can add people or send files.';
  }

  @override
  String get approvalUpdatesItself => 'This screen updates on its own.';

  @override
  String get checkAgain => 'Check again';

  @override
  String recoverUsername(String name) {
    return 'Recover @$name';
  }

  @override
  String recoverConfirmTitle(String name) {
    return 'Recover @$name?';
  }

  @override
  String recoverConfirmBody(String name) {
    return 'Ask the administrator to give @$name to this device? Only do this if @$name was yours.';
  }

  @override
  String get recoverSend => 'Send request';

  @override
  String get recoveryWaitingTitle => 'Waiting for approval';

  @override
  String recoveryWaitingBody(String name) {
    return 'We asked the administrator to give @$name to this device. This can take a while. You can close the app; we\'ll keep the request.';
  }

  @override
  String recoveryDaysLeft(int days) {
    String _temp0 = intl.Intl.pluralLogic(
      days,
      locale: localeName,
      other: 'Request kept for $days more days',
      one: 'Request kept for 1 more day',
    );
    return '$_temp0';
  }

  @override
  String get recoveryCancel => 'Cancel request';

  @override
  String get recoveryCancelTitle => 'Cancel the request?';

  @override
  String recoveryCancelBody(String name) {
    return 'The administrator will no longer be asked to give @$name to this device.';
  }

  @override
  String get recoveryKeep => 'Keep waiting';

  @override
  String get recoveryRejected =>
      'The administrator did not approve this request.';

  @override
  String get recoveryClosed => 'This request ended. You can send a new one.';

  @override
  String get notApprovedTitle => 'Not approved';

  @override
  String get notApprovedBody =>
      'This account was not approved. Ask the person running this Synk server.';

  @override
  String get accountDisabledTitle => 'Account disabled';

  @override
  String get search => 'Search';

  @override
  String get searchHint => 'Search';

  @override
  String get addPerson => 'Add a person';

  @override
  String get albums => 'Albums';

  @override
  String get album => 'Album';

  @override
  String get newAlbum => 'New album';

  @override
  String get albumName => 'Album name';

  @override
  String albumPeople(int n) {
    String _temp0 = intl.Intl.pluralLogic(
      n,
      locale: localeName,
      other: '$n people',
      one: '1 person',
    );
    return '$_temp0';
  }

  @override
  String albumSubtitle(String people, String files) {
    return '$people · $files';
  }

  @override
  String get createAlbum => 'Create';

  @override
  String get addToAlbum => 'Add to album';

  @override
  String albumChip(String name) {
    return 'Album: $name';
  }

  @override
  String get clearAlbum => 'Remove album';

  @override
  String get pinAlbum => 'Pin';

  @override
  String get unpinAlbum => 'Unpin';

  @override
  String get pinnedAlbum => 'Pinned';

  @override
  String get pinLimit => 'You can pin up to 2 albums';

  @override
  String get renameAlbum => 'Rename';

  @override
  String get albumMembers => 'People';

  @override
  String get leaveAlbum => 'Leave album';

  @override
  String get deleteForEveryone => 'Delete for everyone';

  @override
  String get addFiles => 'Add files';

  @override
  String get albumEmptyTitle => 'No files yet';

  @override
  String get albumEmptyBody =>
      'Files anyone sends to this album show up here, A to Z.';

  @override
  String albumFileFrom(String name) {
    return 'from @$name';
  }

  @override
  String get albumFileFromYou => 'from you';

  @override
  String get albumPickPeople => 'Choose people';

  @override
  String get albumNoContacts =>
      'Add a person first to share an album with them.';

  @override
  String get albumNameTaken => 'Choose a name for the album.';

  @override
  String get albumNotAllowed => 'Only the owner can change this album.';

  @override
  String get albumUnknown => 'This album is no longer available.';

  @override
  String get albumSave => 'Save';

  @override
  String get myDevices => 'My devices';

  @override
  String get people => 'People';

  @override
  String get chatsEmptyTitle => 'No one here yet';

  @override
  String get chatsEmptyBody =>
      'Add someone by username or send them an invite link.';

  @override
  String keyChanged(String name) {
    return 'Key changed. Check with @$name before sending.';
  }

  @override
  String get markMyDevice => 'Mark as my device';

  @override
  String get unmarkMyDevice => 'Unmark';

  @override
  String get remove => 'Remove';

  @override
  String get timeNow => 'now';

  @override
  String fileCount(int n) {
    String _temp0 = intl.Intl.pluralLogic(
      n,
      locale: localeName,
      other: '$n files',
      one: '1 file',
    );
    return '$_temp0';
  }

  @override
  String get fileCancelled => 'Cancelled';

  @override
  String get byUsername => 'By username';

  @override
  String get usernameHint => '@username';

  @override
  String get usernamePlaceholder => 'username';

  @override
  String get add => 'Add';

  @override
  String get addWaiting => 'You are connected once they add you too.';

  @override
  String connectedWith(String name) {
    return 'Connected with @$name';
  }

  @override
  String get inviteSection => 'Or invite with a link';

  @override
  String get shareInvite => 'Share invite link';

  @override
  String get copy => 'Copy';

  @override
  String get share => 'Share';

  @override
  String get linkCopied => 'Link copied';

  @override
  String inviteNote(int days) {
    String _temp0 = intl.Intl.pluralLogic(
      days,
      locale: localeName,
      other: '$days days',
      one: '1 day',
    );
    return 'Works once. Expires in $_temp0.';
  }

  @override
  String get cancelLink => 'Cancel link';

  @override
  String get inviteLinkLabel => 'Invite link';

  @override
  String get pasteInviteHint => 'Paste an invite link';

  @override
  String get open => 'Open';

  @override
  String get waiting => 'Waiting';

  @override
  String get waitingForThem => 'Waiting for them to add you';

  @override
  String connectTitle(String name) {
    return 'Connect with @$name?';
  }

  @override
  String get connectBody => 'You will be able to send each other files.';

  @override
  String get alreadyConnected => 'You are already connected.';

  @override
  String get thisIsMyDevice => 'This is my device';

  @override
  String get connect => 'Connect';

  @override
  String get notNow => 'Not now';

  @override
  String get inviteUsed => 'This link was already used.';

  @override
  String get inviteExpired => 'This link has expired. Ask for a new one.';

  @override
  String get inviteOwn => 'This is your own link.';

  @override
  String get inviteNotFound => 'This link doesn\'t work. Ask for a new one.';

  @override
  String get showCode => 'Show code';

  @override
  String inviteCodeLabel(String name) {
    return 'Invite code for @$name';
  }

  @override
  String get thisDevice => 'This device';

  @override
  String thisDeviceNamed(String name) {
    return 'This device · $name';
  }

  @override
  String get saveDevice => 'Save a device';

  @override
  String get transfersSection => 'Transfers';

  @override
  String get useMobileData => 'Use mobile data';

  @override
  String get mobileDataOff => 'Off: wait for Wi-Fi';

  @override
  String get compress => 'Compress when it helps';

  @override
  String get saveFilesTo => 'Save files to';

  @override
  String get resetDevice => 'Reset this device';

  @override
  String get resetTitle => 'Reset this device?';

  @override
  String get resetBody =>
      'Your username, key and contacts are removed from this device. Received files stay.';

  @override
  String get reset => 'Reset';

  @override
  String get transfersNone => 'No transfers';

  @override
  String transfersActive(int n) {
    return '$n active';
  }

  @override
  String transfersWaiting(int n) {
    return '$n waiting';
  }

  @override
  String get fileWaitingForWifi => 'Waiting for Wi-Fi';

  @override
  String get downloadNow => 'Download now';

  @override
  String get addNote => 'Add a note';

  @override
  String noteCounter(int n, int max) {
    return '$n/$max';
  }

  @override
  String removeFile(String name) {
    return 'Remove $name';
  }

  @override
  String renameFile(String name) {
    return 'Rename $name';
  }

  @override
  String fileNameField(String name) {
    return 'New name for $name, without the extension';
  }

  @override
  String fileExtensionFixed(String extension) {
    return 'Extension $extension, cannot be changed';
  }

  @override
  String get fileNameEmpty => 'Give the file a name.';

  @override
  String get fileNameInvalid =>
      'That name can\'t be used. Leave out slashes and control characters.';

  @override
  String get fileNameTooLong => 'That name is too long.';

  @override
  String get dayToday => 'Today';

  @override
  String get dayYesterday => 'Yesterday';

  @override
  String mobileDataTitle(String size) {
    return 'Send $size on mobile data?';
  }

  @override
  String mobileDataReceiveTitle(String size) {
    return 'Download $size on mobile data?';
  }

  @override
  String get mobileDataWarning => 'This will use your mobile data.';

  @override
  String get sendNow => 'Send now';

  @override
  String get waitForWifi => 'Wait for Wi-Fi';

  @override
  String get sendsOnWifi => 'Sends when you are on Wi-Fi.';

  @override
  String get pickAgain => 'Pick the files again to resend.';

  @override
  String dropToSend(String name) {
    return 'Drop to send to @$name';
  }

  @override
  String get pickChat => 'Pick a chat to send files.';

  @override
  String get showInFolder => 'Show in folder';

  @override
  String get deleteFromHistory => 'Delete from history';

  @override
  String get deleteFromHistoryTitle => 'Delete from history?';

  @override
  String get deleteFromHistoryBody =>
      'Files already saved stay where they are.';

  @override
  String get delete => 'Delete';

  @override
  String fromUser(String name) {
    return 'From @$name';
  }

  @override
  String toUser(String name) {
    return 'To @$name';
  }

  @override
  String get transferDetails => 'Transfer details';

  @override
  String get close => 'Close';

  @override
  String get detailsSpeed => 'Speed';

  @override
  String get detailsTimeLeft => 'Time left';

  @override
  String get detailsTook => 'Took';

  @override
  String averageSpeed(String size) {
    return '$size/s average';
  }

  @override
  String get detailsRoute => 'Route';

  @override
  String get detailsCompression => 'Compression';

  @override
  String get detailsVerified => 'Verified';

  @override
  String get detailsViaServer => 'Via server';

  @override
  String get routeHeld => 'Held on server';

  @override
  String compressionSmaller(int n) {
    return '$n% smaller';
  }

  @override
  String get notCompressed => 'Not compressed';

  @override
  String partsProgress(int done, int total) {
    return '$done of $total parts';
  }

  @override
  String uploadedProgress(String progress) {
    return 'Uploaded $progress';
  }

  @override
  String downloadedProgress(String progress) {
    return 'Downloaded $progress';
  }

  @override
  String heldDeleteBy(String time) {
    return 'Deleted from the server if not received by $time';
  }

  @override
  String savedTo(String path) {
    return 'Saved to $path';
  }

  @override
  String get pauseAll => 'Pause all';

  @override
  String get resumeAll => 'Resume all';

  @override
  String get sectionActive => 'Active';

  @override
  String get sectionWaiting => 'Waiting';

  @override
  String get sectionDoneToday => 'Done today';

  @override
  String get nothingMoving => 'Nothing moving.';

  @override
  String bgSending(String files) {
    return 'Sending $files';
  }

  @override
  String bgReceiving(String files) {
    return 'Receiving $files';
  }

  @override
  String get openSynk => 'Open Synk';

  @override
  String get quit => 'Quit';

  @override
  String get networkWifi => 'Wi-Fi';

  @override
  String get sendTo => 'Send to';

  @override
  String get receiveFromAnyone => 'Receive from anyone';

  @override
  String get receiveFromAnyoneHint =>
      'Let someone without Synk send you files on this Wi-Fi.';

  @override
  String get guestNoNetwork => 'Connect to Wi-Fi to receive from anyone';

  @override
  String get guestTrust => 'Use this only on a network you trust.';

  @override
  String get guestCopyLink => 'Copy link';

  @override
  String get guestStop => 'Stop';

  @override
  String get guestQrLabel => 'Code for the receive link';

  @override
  String get guestExpiredTitle => 'This link has expired';

  @override
  String get guestExpiredBody => 'Make a new link to receive again.';

  @override
  String get guestNewLink => 'New link';

  @override
  String get guestRow => 'Guest';

  @override
  String get guestNotVerified => 'Not verified';

  @override
  String get guestPeerLabel => 'From a guest';

  @override
  String get guestAskTitle => 'Allow these files?';

  @override
  String get guestAskDevice => 'Says it is';

  @override
  String get guestAskAddress => 'Address';

  @override
  String get guestAskFiles => 'Files';

  @override
  String guestAskMore(int n) {
    String _temp0 = intl.Intl.pluralLogic(
      n,
      locale: localeName,
      other: '$n more',
      one: '1 more',
    );
    return 'and $_temp0';
  }

  @override
  String get guestUnknownDevice => 'Unknown device';

  @override
  String get guestAllow => 'Allow';

  @override
  String get guestDecline => 'Decline';

  @override
  String guestDeclined(int n, String device) {
    String _temp0 = intl.Intl.pluralLogic(
      n,
      locale: localeName,
      other: '$n files',
      one: '1 file',
    );
    return 'Declined $_temp0 from $device.';
  }

  @override
  String get guestNoSpace => 'There is not enough space for these files.';
}
