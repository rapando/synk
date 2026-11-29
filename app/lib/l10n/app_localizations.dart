import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_localizations/flutter_localizations.dart';
import 'package:intl/intl.dart' as intl;

import 'app_localizations_en.dart';

// ignore_for_file: type=lint

/// Callers can lookup localized strings with an instance of AppLocalizations
/// returned by `AppLocalizations.of(context)`.
///
/// Applications need to include `AppLocalizations.delegate()` in their app's
/// `localizationDelegates` list, and the locales they support in the app's
/// `supportedLocales` list. For example:
///
/// ```dart
/// import 'l10n/app_localizations.dart';
///
/// return MaterialApp(
///   localizationsDelegates: AppLocalizations.localizationsDelegates,
///   supportedLocales: AppLocalizations.supportedLocales,
///   home: MyApplicationHome(),
/// );
/// ```
///
/// ## Update pubspec.yaml
///
/// Please make sure to update your pubspec.yaml to include the following
/// packages:
///
/// ```yaml
/// dependencies:
///   # Internationalization support.
///   flutter_localizations:
///     sdk: flutter
///   intl: any # Use the pinned version from flutter_localizations
///
///   # Rest of dependencies
/// ```
///
/// ## iOS Applications
///
/// iOS applications define key application metadata, including supported
/// locales, in an Info.plist file that is built into the application bundle.
/// To configure the locales supported by your app, you’ll need to edit this
/// file.
///
/// First, open your project’s ios/Runner.xcworkspace Xcode workspace file.
/// Then, in the Project Navigator, open the Info.plist file under the Runner
/// project’s Runner folder.
///
/// Next, select the Information Property List item, select Add Item from the
/// Editor menu, then select Localizations from the pop-up menu.
///
/// Select and expand the newly-created Localizations item then, for each
/// locale your application supports, add a new item and select the locale
/// you wish to add from the pop-up menu in the Value field. This list should
/// be consistent with the languages listed in the AppLocalizations.supportedLocales
/// property.
abstract class AppLocalizations {
  AppLocalizations(String locale)
    : localeName = intl.Intl.canonicalizedLocale(locale.toString());

  final String localeName;

  static AppLocalizations of(BuildContext context) {
    return Localizations.of<AppLocalizations>(context, AppLocalizations)!;
  }

  static const LocalizationsDelegate<AppLocalizations> delegate =
      _AppLocalizationsDelegate();

  /// A list of this localizations delegate along with the default localizations
  /// delegates.
  ///
  /// Returns a list of localizations delegates containing this delegate along with
  /// GlobalMaterialLocalizations.delegate, GlobalCupertinoLocalizations.delegate,
  /// and GlobalWidgetsLocalizations.delegate.
  ///
  /// Additional delegates can be added by appending to this list in
  /// MaterialApp. This list does not have to be used at all if a custom list
  /// of delegates is preferred or required.
  static const List<LocalizationsDelegate<dynamic>> localizationsDelegates =
      <LocalizationsDelegate<dynamic>>[
        delegate,
        GlobalMaterialLocalizations.delegate,
        GlobalCupertinoLocalizations.delegate,
        GlobalWidgetsLocalizations.delegate,
      ];

  /// A list of this localizations delegate's supported locales.
  static const List<Locale> supportedLocales = <Locale>[Locale('en')];

  /// No description provided for @appTitle.
  ///
  /// In en, this message translates to:
  /// **'Synk'**
  String get appTitle;

  /// No description provided for @tabChats.
  ///
  /// In en, this message translates to:
  /// **'Chats'**
  String get tabChats;

  /// No description provided for @tabTransfers.
  ///
  /// In en, this message translates to:
  /// **'Transfers'**
  String get tabTransfers;

  /// No description provided for @tabYou.
  ///
  /// In en, this message translates to:
  /// **'You'**
  String get tabYou;

  /// No description provided for @fileSending.
  ///
  /// In en, this message translates to:
  /// **'Sending'**
  String get fileSending;

  /// No description provided for @fileReceiving.
  ///
  /// In en, this message translates to:
  /// **'Receiving'**
  String get fileReceiving;

  /// No description provided for @filePaused.
  ///
  /// In en, this message translates to:
  /// **'Paused'**
  String get filePaused;

  /// No description provided for @fileHeld.
  ///
  /// In en, this message translates to:
  /// **'{hours, plural, =0{Held · < 1 h left} other{Held · {hours} h left}}'**
  String fileHeld(int hours);

  /// No description provided for @fileDelivered.
  ///
  /// In en, this message translates to:
  /// **'Delivered'**
  String get fileDelivered;

  /// No description provided for @fileSaved.
  ///
  /// In en, this message translates to:
  /// **'Saved'**
  String get fileSaved;

  /// No description provided for @fileExpired.
  ///
  /// In en, this message translates to:
  /// **'Expired'**
  String get fileExpired;

  /// No description provided for @fileFailed.
  ///
  /// In en, this message translates to:
  /// **'Failed'**
  String get fileFailed;

  /// No description provided for @fileProgress.
  ///
  /// In en, this message translates to:
  /// **'{done} of {total}'**
  String fileProgress(String done, String total);

  /// No description provided for @statusSeparator.
  ///
  /// In en, this message translates to:
  /// **' · '**
  String get statusSeparator;

  /// No description provided for @timeLeft.
  ///
  /// In en, this message translates to:
  /// **'{time} left'**
  String timeLeft(String time);

  /// No description provided for @percent.
  ///
  /// In en, this message translates to:
  /// **'{n}%'**
  String percent(int n);

  /// No description provided for @sendAgain.
  ///
  /// In en, this message translates to:
  /// **'Send again'**
  String get sendAgain;

  /// No description provided for @retry.
  ///
  /// In en, this message translates to:
  /// **'Retry'**
  String get retry;

  /// No description provided for @pause.
  ///
  /// In en, this message translates to:
  /// **'Pause'**
  String get pause;

  /// No description provided for @resume.
  ///
  /// In en, this message translates to:
  /// **'Resume'**
  String get resume;

  /// No description provided for @cancel.
  ///
  /// In en, this message translates to:
  /// **'Cancel'**
  String get cancel;

  /// No description provided for @back.
  ///
  /// In en, this message translates to:
  /// **'Back'**
  String get back;

  /// No description provided for @sizeBytes.
  ///
  /// In en, this message translates to:
  /// **'{value} B'**
  String sizeBytes(String value);

  /// No description provided for @sizeKilobytes.
  ///
  /// In en, this message translates to:
  /// **'{value} KB'**
  String sizeKilobytes(String value);

  /// No description provided for @sizeMegabytes.
  ///
  /// In en, this message translates to:
  /// **'{value} MB'**
  String sizeMegabytes(String value);

  /// No description provided for @sizeGigabytes.
  ///
  /// In en, this message translates to:
  /// **'{value} GB'**
  String sizeGigabytes(String value);

  /// No description provided for @durationSeconds.
  ///
  /// In en, this message translates to:
  /// **'{n} s'**
  String durationSeconds(int n);

  /// No description provided for @durationMinutes.
  ///
  /// In en, this message translates to:
  /// **'{n} min'**
  String durationMinutes(int n);

  /// No description provided for @durationHours.
  ///
  /// In en, this message translates to:
  /// **'{n} h'**
  String durationHours(int n);

  /// No description provided for @statusOnline.
  ///
  /// In en, this message translates to:
  /// **'Online'**
  String get statusOnline;

  /// No description provided for @statusOffline.
  ///
  /// In en, this message translates to:
  /// **'Offline'**
  String get statusOffline;

  /// No description provided for @statusWaiting.
  ///
  /// In en, this message translates to:
  /// **'Waiting'**
  String get statusWaiting;

  /// No description provided for @routeDirect.
  ///
  /// In en, this message translates to:
  /// **'Direct'**
  String get routeDirect;

  /// No description provided for @routeRelayed.
  ///
  /// In en, this message translates to:
  /// **'Relayed'**
  String get routeRelayed;

  /// No description provided for @connectionBanner.
  ///
  /// In en, this message translates to:
  /// **'No connection. Transfers resume on their own.'**
  String get connectionBanner;

  /// No description provided for @composerHint.
  ///
  /// In en, this message translates to:
  /// **'Send to @{name}'**
  String composerHint(String name);

  /// No description provided for @attachFiles.
  ///
  /// In en, this message translates to:
  /// **'Attach files'**
  String get attachFiles;

  /// No description provided for @attachPhotosAndVideos.
  ///
  /// In en, this message translates to:
  /// **'Photos and videos'**
  String get attachPhotosAndVideos;

  /// No description provided for @attachFilesChoice.
  ///
  /// In en, this message translates to:
  /// **'Files'**
  String get attachFilesChoice;

  /// No description provided for @preparing.
  ///
  /// In en, this message translates to:
  /// **'Preparing'**
  String get preparing;

  /// No description provided for @preparingBody.
  ///
  /// In en, this message translates to:
  /// **'Getting your originals ready. Large videos take a moment.'**
  String get preparingBody;

  /// No description provided for @notEnoughSpaceForMedia.
  ///
  /// In en, this message translates to:
  /// **'Not enough free space to prepare these files. Free up some space and try again.'**
  String get notEnoughSpaceForMedia;

  /// No description provided for @send.
  ///
  /// In en, this message translates to:
  /// **'Send'**
  String get send;

  /// No description provided for @openGallery.
  ///
  /// In en, this message translates to:
  /// **'Component gallery'**
  String get openGallery;

  /// No description provided for @galleryTitle.
  ///
  /// In en, this message translates to:
  /// **'Component gallery'**
  String get galleryTitle;

  /// No description provided for @galleryAvatars.
  ///
  /// In en, this message translates to:
  /// **'Avatars and status'**
  String get galleryAvatars;

  /// No description provided for @galleryRows.
  ///
  /// In en, this message translates to:
  /// **'List rows'**
  String get galleryRows;

  /// No description provided for @galleryBubbles.
  ///
  /// In en, this message translates to:
  /// **'File bubbles'**
  String get galleryBubbles;

  /// No description provided for @galleryProgress.
  ///
  /// In en, this message translates to:
  /// **'Progress bars'**
  String get galleryProgress;

  /// No description provided for @galleryPills.
  ///
  /// In en, this message translates to:
  /// **'Pills'**
  String get galleryPills;

  /// No description provided for @galleryButtons.
  ///
  /// In en, this message translates to:
  /// **'Buttons'**
  String get galleryButtons;

  /// No description provided for @galleryFields.
  ///
  /// In en, this message translates to:
  /// **'Text fields'**
  String get galleryFields;

  /// No description provided for @galleryToggles.
  ///
  /// In en, this message translates to:
  /// **'Toggles'**
  String get galleryToggles;

  /// No description provided for @galleryBanner.
  ///
  /// In en, this message translates to:
  /// **'Connection banner'**
  String get galleryBanner;

  /// No description provided for @gallerySheet.
  ///
  /// In en, this message translates to:
  /// **'Transfer details sheet'**
  String get gallerySheet;

  /// No description provided for @galleryComposer.
  ///
  /// In en, this message translates to:
  /// **'Composer'**
  String get galleryComposer;

  /// No description provided for @galleryScaffoldPhone.
  ///
  /// In en, this message translates to:
  /// **'Scaffold, phone width'**
  String get galleryScaffoldPhone;

  /// No description provided for @galleryScaffoldDesktop.
  ///
  /// In en, this message translates to:
  /// **'Scaffold, desktop width'**
  String get galleryScaffoldDesktop;

  /// No description provided for @sampleMyDevices.
  ///
  /// In en, this message translates to:
  /// **'My devices'**
  String get sampleMyDevices;

  /// No description provided for @samplePeople.
  ///
  /// In en, this message translates to:
  /// **'People'**
  String get samplePeople;

  /// No description provided for @sampleActive.
  ///
  /// In en, this message translates to:
  /// **'Active'**
  String get sampleActive;

  /// No description provided for @sampleUsernameHint.
  ///
  /// In en, this message translates to:
  /// **'@username'**
  String get sampleUsernameHint;

  /// No description provided for @sampleAvailable.
  ///
  /// In en, this message translates to:
  /// **'Available'**
  String get sampleAvailable;

  /// No description provided for @sampleAdd.
  ///
  /// In en, this message translates to:
  /// **'Add'**
  String get sampleAdd;

  /// No description provided for @sampleShowCode.
  ///
  /// In en, this message translates to:
  /// **'Show code'**
  String get sampleShowCode;

  /// No description provided for @sampleContinue.
  ///
  /// In en, this message translates to:
  /// **'Continue with fingerprint'**
  String get sampleContinue;

  /// No description provided for @sampleShareInvite.
  ///
  /// In en, this message translates to:
  /// **'Share invite link'**
  String get sampleShareInvite;

  /// No description provided for @sampleMobileData.
  ///
  /// In en, this message translates to:
  /// **'Use mobile data'**
  String get sampleMobileData;

  /// No description provided for @sampleMobileDataOff.
  ///
  /// In en, this message translates to:
  /// **'Off: wait for Wi-Fi'**
  String get sampleMobileDataOff;

  /// No description provided for @sampleCompress.
  ///
  /// In en, this message translates to:
  /// **'Compress when it helps'**
  String get sampleCompress;

  /// No description provided for @sampleFrom.
  ///
  /// In en, this message translates to:
  /// **'From {name}'**
  String sampleFrom(String name);

  /// No description provided for @sampleTo.
  ///
  /// In en, this message translates to:
  /// **'To {name}'**
  String sampleTo(String name);

  /// No description provided for @speed.
  ///
  /// In en, this message translates to:
  /// **'{size}/s'**
  String speed(String size);

  /// No description provided for @sampleSpeed.
  ///
  /// In en, this message translates to:
  /// **'Speed'**
  String get sampleSpeed;

  /// No description provided for @sampleTimeLeft.
  ///
  /// In en, this message translates to:
  /// **'Time left'**
  String get sampleTimeLeft;

  /// No description provided for @sampleRoute.
  ///
  /// In en, this message translates to:
  /// **'Route'**
  String get sampleRoute;

  /// No description provided for @sampleCompression.
  ///
  /// In en, this message translates to:
  /// **'Compression'**
  String get sampleCompression;

  /// No description provided for @sampleVerified.
  ///
  /// In en, this message translates to:
  /// **'Verified'**
  String get sampleVerified;

  /// No description provided for @sampleSearch.
  ///
  /// In en, this message translates to:
  /// **'Search'**
  String get sampleSearch;

  /// No description provided for @sampleAddPerson.
  ///
  /// In en, this message translates to:
  /// **'Add a person'**
  String get sampleAddPerson;

  /// No description provided for @sampleSaveDevice.
  ///
  /// In en, this message translates to:
  /// **'Save a device'**
  String get sampleSaveDevice;

  /// No description provided for @sampleThisDevice.
  ///
  /// In en, this message translates to:
  /// **'This device'**
  String get sampleThisDevice;

  /// No description provided for @sampleSaveTo.
  ///
  /// In en, this message translates to:
  /// **'Save files to'**
  String get sampleSaveTo;

  /// No description provided for @sampleSaveToValue.
  ///
  /// In en, this message translates to:
  /// **'Downloads / Synk'**
  String get sampleSaveToValue;

  /// No description provided for @sampleNow.
  ///
  /// In en, this message translates to:
  /// **'now'**
  String get sampleNow;

  /// No description provided for @sampleDone.
  ///
  /// In en, this message translates to:
  /// **'Done today'**
  String get sampleDone;

  /// No description provided for @galleryIcons.
  ///
  /// In en, this message translates to:
  /// **'Icons'**
  String get galleryIcons;

  /// No description provided for @sampleSmaller.
  ///
  /// In en, this message translates to:
  /// **'{n}% smaller'**
  String sampleSmaller(int n);

  /// No description provided for @sampleParts.
  ///
  /// In en, this message translates to:
  /// **'{done} of {total} parts'**
  String sampleParts(int done, int total);

  /// No description provided for @sampleWifi.
  ///
  /// In en, this message translates to:
  /// **'Wi-Fi'**
  String get sampleWifi;

  /// No description provided for @sampleTimeToday.
  ///
  /// In en, this message translates to:
  /// **'14:02'**
  String get sampleTimeToday;

  /// No description provided for @sampleTimeTuesday.
  ///
  /// In en, this message translates to:
  /// **'Tue'**
  String get sampleTimeTuesday;

  /// No description provided for @unlock.
  ///
  /// In en, this message translates to:
  /// **'Unlock'**
  String get unlock;

  /// No description provided for @unlockPromptTitle.
  ///
  /// In en, this message translates to:
  /// **'Unlock Synk'**
  String get unlockPromptTitle;

  /// No description provided for @unlockPromptReason.
  ///
  /// In en, this message translates to:
  /// **'unlock Synk'**
  String get unlockPromptReason;

  /// No description provided for @registerPromptTitle.
  ///
  /// In en, this message translates to:
  /// **'Create your Synk identity'**
  String get registerPromptTitle;

  /// No description provided for @registerPromptReason.
  ///
  /// In en, this message translates to:
  /// **'create your Synk identity'**
  String get registerPromptReason;

  /// No description provided for @rotatePromptTitle.
  ///
  /// In en, this message translates to:
  /// **'Renew your Synk keys'**
  String get rotatePromptTitle;

  /// No description provided for @rotatePromptReason.
  ///
  /// In en, this message translates to:
  /// **'renew your Synk keys'**
  String get rotatePromptReason;

  /// No description provided for @startFailed.
  ///
  /// In en, this message translates to:
  /// **'Synk couldn\'t start.'**
  String get startFailed;

  /// No description provided for @startNoServerAddress.
  ///
  /// In en, this message translates to:
  /// **'This build has no server address. Download Synk from your server\'s page.'**
  String get startNoServerAddress;

  /// No description provided for @tryAgain.
  ///
  /// In en, this message translates to:
  /// **'Try again'**
  String get tryAgain;

  /// No description provided for @setUpTitle.
  ///
  /// In en, this message translates to:
  /// **'Pick a username'**
  String get setUpTitle;

  /// No description provided for @setUpSubtitle.
  ///
  /// In en, this message translates to:
  /// **'This is how people find this device.'**
  String get setUpSubtitle;

  /// No description provided for @usernameLabel.
  ///
  /// In en, this message translates to:
  /// **'Username'**
  String get usernameLabel;

  /// No description provided for @usernameRule.
  ///
  /// In en, this message translates to:
  /// **'3–24 characters: a–z, 0–9, dot and underscore.'**
  String get usernameRule;

  /// No description provided for @usernameTaken.
  ///
  /// In en, this message translates to:
  /// **'@{name} is taken.'**
  String usernameTaken(String name);

  /// No description provided for @continueFingerprint.
  ///
  /// In en, this message translates to:
  /// **'Continue with fingerprint'**
  String get continueFingerprint;

  /// No description provided for @continueTouchId.
  ///
  /// In en, this message translates to:
  /// **'Continue with Touch ID'**
  String get continueTouchId;

  /// No description provided for @continuePlain.
  ///
  /// In en, this message translates to:
  /// **'Continue'**
  String get continuePlain;

  /// No description provided for @setUpServerNotice.
  ///
  /// In en, this message translates to:
  /// **'The server operator can see the name, type, size and speed of files you send or receive. File contents are never sent.'**
  String get setUpServerNotice;

  /// No description provided for @scanCode.
  ///
  /// In en, this message translates to:
  /// **'Scan a code'**
  String get scanCode;

  /// No description provided for @scanHint.
  ///
  /// In en, this message translates to:
  /// **'Point the camera at the code on your other device.'**
  String get scanHint;

  /// No description provided for @scanNotSynk.
  ///
  /// In en, this message translates to:
  /// **'That isn\'t a Synk code.'**
  String get scanNotSynk;

  /// No description provided for @scanCameraDenied.
  ///
  /// In en, this message translates to:
  /// **'Synk needs the camera to scan a code. You can allow it in Settings.'**
  String get scanCameraDenied;

  /// No description provided for @scanCameraUnavailable.
  ///
  /// In en, this message translates to:
  /// **'The camera isn\'t available.'**
  String get scanCameraUnavailable;

  /// No description provided for @openSettings.
  ///
  /// In en, this message translates to:
  /// **'Open Settings'**
  String get openSettings;

  /// No description provided for @scanFromPhone.
  ///
  /// In en, this message translates to:
  /// **'Scan this code from your phone.'**
  String get scanFromPhone;

  /// No description provided for @isYourDeviceTitle.
  ///
  /// In en, this message translates to:
  /// **'Is @{name} your device?'**
  String isYourDeviceTitle(String name);

  /// No description provided for @isYourDeviceBody.
  ///
  /// In en, this message translates to:
  /// **'Only say yes if it is a device you own.'**
  String get isYourDeviceBody;

  /// No description provided for @yesMyDevice.
  ///
  /// In en, this message translates to:
  /// **'Yes, it\'s mine'**
  String get yesMyDevice;

  /// No description provided for @noNotMine.
  ///
  /// In en, this message translates to:
  /// **'No, it isn\'t'**
  String get noNotMine;

  /// No description provided for @setUpFootnote.
  ///
  /// In en, this message translates to:
  /// **'No password. Your key never leaves this device.'**
  String get setUpFootnote;

  /// No description provided for @noScreenLock.
  ///
  /// In en, this message translates to:
  /// **'Set a screen lock to use Synk.'**
  String get noScreenLock;

  /// No description provided for @noScreenLockMac.
  ///
  /// In en, this message translates to:
  /// **'Set a login password in System Settings to use Synk.'**
  String get noScreenLockMac;

  /// No description provided for @noScreenLockDetail.
  ///
  /// In en, this message translates to:
  /// **'Synk uses your PIN, pattern or fingerprint to protect your key.'**
  String get noScreenLockDetail;

  /// Set up: the Secure Enclave or Keychain failed (not a missing login password). The technical detail follows in a muted line.
  ///
  /// In en, this message translates to:
  /// **'Synk couldn\'t create its key on this Mac.'**
  String get keyCreateFailedMac;

  /// No description provided for @approvalWaitingTitle.
  ///
  /// In en, this message translates to:
  /// **'Waiting for approval'**
  String get approvalWaitingTitle;

  /// No description provided for @approvalWaitingBody.
  ///
  /// In en, this message translates to:
  /// **'@{name} is registered. The person running this Synk server needs to approve it before you can add people or send files.'**
  String approvalWaitingBody(String name);

  /// No description provided for @approvalUpdatesItself.
  ///
  /// In en, this message translates to:
  /// **'This screen updates on its own.'**
  String get approvalUpdatesItself;

  /// No description provided for @checkAgain.
  ///
  /// In en, this message translates to:
  /// **'Check again'**
  String get checkAgain;

  /// No description provided for @recoverUsername.
  ///
  /// In en, this message translates to:
  /// **'Recover @{name}'**
  String recoverUsername(String name);

  /// No description provided for @recoverConfirmTitle.
  ///
  /// In en, this message translates to:
  /// **'Recover @{name}?'**
  String recoverConfirmTitle(String name);

  /// No description provided for @recoverConfirmBody.
  ///
  /// In en, this message translates to:
  /// **'Ask the administrator to give @{name} to this device? Only do this if @{name} was yours.'**
  String recoverConfirmBody(String name);

  /// No description provided for @recoverSend.
  ///
  /// In en, this message translates to:
  /// **'Send request'**
  String get recoverSend;

  /// No description provided for @recoveryWaitingTitle.
  ///
  /// In en, this message translates to:
  /// **'Waiting for approval'**
  String get recoveryWaitingTitle;

  /// No description provided for @recoveryWaitingBody.
  ///
  /// In en, this message translates to:
  /// **'We asked the administrator to give @{name} to this device. This can take a while. You can close the app; we\'ll keep the request.'**
  String recoveryWaitingBody(String name);

  /// No description provided for @recoveryDaysLeft.
  ///
  /// In en, this message translates to:
  /// **'{days, plural, =1{Request kept for 1 more day} other{Request kept for {days} more days}}'**
  String recoveryDaysLeft(int days);

  /// No description provided for @recoveryCancel.
  ///
  /// In en, this message translates to:
  /// **'Cancel request'**
  String get recoveryCancel;

  /// No description provided for @recoveryCancelTitle.
  ///
  /// In en, this message translates to:
  /// **'Cancel the request?'**
  String get recoveryCancelTitle;

  /// No description provided for @recoveryCancelBody.
  ///
  /// In en, this message translates to:
  /// **'The administrator will no longer be asked to give @{name} to this device.'**
  String recoveryCancelBody(String name);

  /// No description provided for @recoveryKeep.
  ///
  /// In en, this message translates to:
  /// **'Keep waiting'**
  String get recoveryKeep;

  /// No description provided for @recoveryRejected.
  ///
  /// In en, this message translates to:
  /// **'The administrator did not approve this request.'**
  String get recoveryRejected;

  /// No description provided for @recoveryClosed.
  ///
  /// In en, this message translates to:
  /// **'This request ended. You can send a new one.'**
  String get recoveryClosed;

  /// No description provided for @notApprovedTitle.
  ///
  /// In en, this message translates to:
  /// **'Not approved'**
  String get notApprovedTitle;

  /// No description provided for @notApprovedBody.
  ///
  /// In en, this message translates to:
  /// **'This account was not approved. Ask the person running this Synk server.'**
  String get notApprovedBody;

  /// No description provided for @accountDisabledTitle.
  ///
  /// In en, this message translates to:
  /// **'Account disabled'**
  String get accountDisabledTitle;

  /// No description provided for @search.
  ///
  /// In en, this message translates to:
  /// **'Search'**
  String get search;

  /// No description provided for @searchHint.
  ///
  /// In en, this message translates to:
  /// **'Search'**
  String get searchHint;

  /// No description provided for @addPerson.
  ///
  /// In en, this message translates to:
  /// **'Add a person'**
  String get addPerson;

  /// No description provided for @albums.
  ///
  /// In en, this message translates to:
  /// **'Albums'**
  String get albums;

  /// No description provided for @album.
  ///
  /// In en, this message translates to:
  /// **'Album'**
  String get album;

  /// No description provided for @newAlbum.
  ///
  /// In en, this message translates to:
  /// **'New album'**
  String get newAlbum;

  /// No description provided for @albumName.
  ///
  /// In en, this message translates to:
  /// **'Album name'**
  String get albumName;

  /// No description provided for @albumPeople.
  ///
  /// In en, this message translates to:
  /// **'{n, plural, =1{1 person} other{{n} people}}'**
  String albumPeople(int n);

  /// No description provided for @albumSubtitle.
  ///
  /// In en, this message translates to:
  /// **'{people} · {files}'**
  String albumSubtitle(String people, String files);

  /// No description provided for @createAlbum.
  ///
  /// In en, this message translates to:
  /// **'Create'**
  String get createAlbum;

  /// No description provided for @addToAlbum.
  ///
  /// In en, this message translates to:
  /// **'Add to album'**
  String get addToAlbum;

  /// No description provided for @albumChip.
  ///
  /// In en, this message translates to:
  /// **'Album: {name}'**
  String albumChip(String name);

  /// No description provided for @clearAlbum.
  ///
  /// In en, this message translates to:
  /// **'Remove album'**
  String get clearAlbum;

  /// No description provided for @pinAlbum.
  ///
  /// In en, this message translates to:
  /// **'Pin'**
  String get pinAlbum;

  /// No description provided for @unpinAlbum.
  ///
  /// In en, this message translates to:
  /// **'Unpin'**
  String get unpinAlbum;

  /// No description provided for @pinnedAlbum.
  ///
  /// In en, this message translates to:
  /// **'Pinned'**
  String get pinnedAlbum;

  /// No description provided for @pinLimit.
  ///
  /// In en, this message translates to:
  /// **'You can pin up to 2 albums'**
  String get pinLimit;

  /// No description provided for @renameAlbum.
  ///
  /// In en, this message translates to:
  /// **'Rename'**
  String get renameAlbum;

  /// No description provided for @albumMembers.
  ///
  /// In en, this message translates to:
  /// **'People'**
  String get albumMembers;

  /// No description provided for @leaveAlbum.
  ///
  /// In en, this message translates to:
  /// **'Leave album'**
  String get leaveAlbum;

  /// No description provided for @deleteForEveryone.
  ///
  /// In en, this message translates to:
  /// **'Delete for everyone'**
  String get deleteForEveryone;

  /// No description provided for @addFiles.
  ///
  /// In en, this message translates to:
  /// **'Add files'**
  String get addFiles;

  /// No description provided for @albumEmptyTitle.
  ///
  /// In en, this message translates to:
  /// **'No files yet'**
  String get albumEmptyTitle;

  /// No description provided for @albumEmptyBody.
  ///
  /// In en, this message translates to:
  /// **'Files anyone sends to this album show up here, A to Z.'**
  String get albumEmptyBody;

  /// No description provided for @albumFileFrom.
  ///
  /// In en, this message translates to:
  /// **'from @{name}'**
  String albumFileFrom(String name);

  /// No description provided for @albumFileFromYou.
  ///
  /// In en, this message translates to:
  /// **'from you'**
  String get albumFileFromYou;

  /// No description provided for @albumPickPeople.
  ///
  /// In en, this message translates to:
  /// **'Choose people'**
  String get albumPickPeople;

  /// No description provided for @albumNoContacts.
  ///
  /// In en, this message translates to:
  /// **'Add a person first to share an album with them.'**
  String get albumNoContacts;

  /// No description provided for @albumNameTaken.
  ///
  /// In en, this message translates to:
  /// **'Choose a name for the album.'**
  String get albumNameTaken;

  /// No description provided for @albumNotAllowed.
  ///
  /// In en, this message translates to:
  /// **'Only the owner can change this album.'**
  String get albumNotAllowed;

  /// No description provided for @albumUnknown.
  ///
  /// In en, this message translates to:
  /// **'This album is no longer available.'**
  String get albumUnknown;

  /// No description provided for @albumSave.
  ///
  /// In en, this message translates to:
  /// **'Save'**
  String get albumSave;

  /// No description provided for @myDevices.
  ///
  /// In en, this message translates to:
  /// **'My devices'**
  String get myDevices;

  /// No description provided for @people.
  ///
  /// In en, this message translates to:
  /// **'People'**
  String get people;

  /// No description provided for @chatsEmptyTitle.
  ///
  /// In en, this message translates to:
  /// **'No one here yet'**
  String get chatsEmptyTitle;

  /// No description provided for @chatsEmptyBody.
  ///
  /// In en, this message translates to:
  /// **'Add someone by username or send them an invite link.'**
  String get chatsEmptyBody;

  /// No description provided for @keyChanged.
  ///
  /// In en, this message translates to:
  /// **'Key changed. Check with @{name} before sending.'**
  String keyChanged(String name);

  /// No description provided for @markMyDevice.
  ///
  /// In en, this message translates to:
  /// **'Mark as my device'**
  String get markMyDevice;

  /// No description provided for @unmarkMyDevice.
  ///
  /// In en, this message translates to:
  /// **'Unmark'**
  String get unmarkMyDevice;

  /// No description provided for @remove.
  ///
  /// In en, this message translates to:
  /// **'Remove'**
  String get remove;

  /// No description provided for @timeNow.
  ///
  /// In en, this message translates to:
  /// **'now'**
  String get timeNow;

  /// No description provided for @fileCount.
  ///
  /// In en, this message translates to:
  /// **'{n, plural, =1{1 file} other{{n} files}}'**
  String fileCount(int n);

  /// No description provided for @fileCancelled.
  ///
  /// In en, this message translates to:
  /// **'Cancelled'**
  String get fileCancelled;

  /// No description provided for @byUsername.
  ///
  /// In en, this message translates to:
  /// **'By username'**
  String get byUsername;

  /// No description provided for @usernameHint.
  ///
  /// In en, this message translates to:
  /// **'@username'**
  String get usernameHint;

  /// No description provided for @usernamePlaceholder.
  ///
  /// In en, this message translates to:
  /// **'username'**
  String get usernamePlaceholder;

  /// No description provided for @add.
  ///
  /// In en, this message translates to:
  /// **'Add'**
  String get add;

  /// No description provided for @addWaiting.
  ///
  /// In en, this message translates to:
  /// **'You are connected once they add you too.'**
  String get addWaiting;

  /// No description provided for @connectedWith.
  ///
  /// In en, this message translates to:
  /// **'Connected with @{name}'**
  String connectedWith(String name);

  /// No description provided for @inviteSection.
  ///
  /// In en, this message translates to:
  /// **'Or invite with a link'**
  String get inviteSection;

  /// No description provided for @shareInvite.
  ///
  /// In en, this message translates to:
  /// **'Share invite link'**
  String get shareInvite;

  /// No description provided for @copy.
  ///
  /// In en, this message translates to:
  /// **'Copy'**
  String get copy;

  /// No description provided for @share.
  ///
  /// In en, this message translates to:
  /// **'Share'**
  String get share;

  /// No description provided for @linkCopied.
  ///
  /// In en, this message translates to:
  /// **'Link copied'**
  String get linkCopied;

  /// No description provided for @inviteNote.
  ///
  /// In en, this message translates to:
  /// **'Works once. Expires in {days, plural, =1{1 day} other{{days} days}}.'**
  String inviteNote(int days);

  /// No description provided for @cancelLink.
  ///
  /// In en, this message translates to:
  /// **'Cancel link'**
  String get cancelLink;

  /// No description provided for @inviteLinkLabel.
  ///
  /// In en, this message translates to:
  /// **'Invite link'**
  String get inviteLinkLabel;

  /// No description provided for @pasteInviteHint.
  ///
  /// In en, this message translates to:
  /// **'Paste an invite link'**
  String get pasteInviteHint;

  /// No description provided for @open.
  ///
  /// In en, this message translates to:
  /// **'Open'**
  String get open;

  /// No description provided for @waiting.
  ///
  /// In en, this message translates to:
  /// **'Waiting'**
  String get waiting;

  /// No description provided for @waitingForThem.
  ///
  /// In en, this message translates to:
  /// **'Waiting for them to add you'**
  String get waitingForThem;

  /// No description provided for @connectTitle.
  ///
  /// In en, this message translates to:
  /// **'Connect with @{name}?'**
  String connectTitle(String name);

  /// No description provided for @connectBody.
  ///
  /// In en, this message translates to:
  /// **'You will be able to send each other files.'**
  String get connectBody;

  /// No description provided for @alreadyConnected.
  ///
  /// In en, this message translates to:
  /// **'You are already connected.'**
  String get alreadyConnected;

  /// No description provided for @thisIsMyDevice.
  ///
  /// In en, this message translates to:
  /// **'This is my device'**
  String get thisIsMyDevice;

  /// No description provided for @connect.
  ///
  /// In en, this message translates to:
  /// **'Connect'**
  String get connect;

  /// No description provided for @notNow.
  ///
  /// In en, this message translates to:
  /// **'Not now'**
  String get notNow;

  /// No description provided for @inviteUsed.
  ///
  /// In en, this message translates to:
  /// **'This link was already used.'**
  String get inviteUsed;

  /// No description provided for @inviteExpired.
  ///
  /// In en, this message translates to:
  /// **'This link has expired. Ask for a new one.'**
  String get inviteExpired;

  /// No description provided for @inviteOwn.
  ///
  /// In en, this message translates to:
  /// **'This is your own link.'**
  String get inviteOwn;

  /// No description provided for @inviteNotFound.
  ///
  /// In en, this message translates to:
  /// **'This link doesn\'t work. Ask for a new one.'**
  String get inviteNotFound;

  /// No description provided for @showCode.
  ///
  /// In en, this message translates to:
  /// **'Show code'**
  String get showCode;

  /// No description provided for @inviteCodeLabel.
  ///
  /// In en, this message translates to:
  /// **'Invite code for @{name}'**
  String inviteCodeLabel(String name);

  /// No description provided for @thisDevice.
  ///
  /// In en, this message translates to:
  /// **'This device'**
  String get thisDevice;

  /// No description provided for @thisDeviceNamed.
  ///
  /// In en, this message translates to:
  /// **'This device · {name}'**
  String thisDeviceNamed(String name);

  /// No description provided for @saveDevice.
  ///
  /// In en, this message translates to:
  /// **'Save a device'**
  String get saveDevice;

  /// No description provided for @transfersSection.
  ///
  /// In en, this message translates to:
  /// **'Transfers'**
  String get transfersSection;

  /// No description provided for @useMobileData.
  ///
  /// In en, this message translates to:
  /// **'Use mobile data'**
  String get useMobileData;

  /// No description provided for @mobileDataOff.
  ///
  /// In en, this message translates to:
  /// **'Off: wait for Wi-Fi'**
  String get mobileDataOff;

  /// No description provided for @compress.
  ///
  /// In en, this message translates to:
  /// **'Compress when it helps'**
  String get compress;

  /// No description provided for @saveFilesTo.
  ///
  /// In en, this message translates to:
  /// **'Save files to'**
  String get saveFilesTo;

  /// No description provided for @resetDevice.
  ///
  /// In en, this message translates to:
  /// **'Reset this device'**
  String get resetDevice;

  /// No description provided for @resetTitle.
  ///
  /// In en, this message translates to:
  /// **'Reset this device?'**
  String get resetTitle;

  /// No description provided for @resetBody.
  ///
  /// In en, this message translates to:
  /// **'Your username, key and contacts are removed from this device. Received files stay.'**
  String get resetBody;

  /// No description provided for @reset.
  ///
  /// In en, this message translates to:
  /// **'Reset'**
  String get reset;

  /// No description provided for @transfersNone.
  ///
  /// In en, this message translates to:
  /// **'No transfers'**
  String get transfersNone;

  /// No description provided for @transfersActive.
  ///
  /// In en, this message translates to:
  /// **'{n} active'**
  String transfersActive(int n);

  /// No description provided for @transfersWaiting.
  ///
  /// In en, this message translates to:
  /// **'{n} waiting'**
  String transfersWaiting(int n);

  /// No description provided for @fileWaitingForWifi.
  ///
  /// In en, this message translates to:
  /// **'Waiting for Wi-Fi'**
  String get fileWaitingForWifi;

  /// No description provided for @downloadNow.
  ///
  /// In en, this message translates to:
  /// **'Download now'**
  String get downloadNow;

  /// No description provided for @addNote.
  ///
  /// In en, this message translates to:
  /// **'Add a note'**
  String get addNote;

  /// No description provided for @noteCounter.
  ///
  /// In en, this message translates to:
  /// **'{n}/{max}'**
  String noteCounter(int n, int max);

  /// No description provided for @removeFile.
  ///
  /// In en, this message translates to:
  /// **'Remove {name}'**
  String removeFile(String name);

  /// No description provided for @renameFile.
  ///
  /// In en, this message translates to:
  /// **'Rename {name}'**
  String renameFile(String name);

  /// No description provided for @fileNameField.
  ///
  /// In en, this message translates to:
  /// **'New name for {name}, without the extension'**
  String fileNameField(String name);

  /// No description provided for @fileExtensionFixed.
  ///
  /// In en, this message translates to:
  /// **'Extension {extension}, cannot be changed'**
  String fileExtensionFixed(String extension);

  /// No description provided for @fileNameEmpty.
  ///
  /// In en, this message translates to:
  /// **'Give the file a name.'**
  String get fileNameEmpty;

  /// No description provided for @fileNameInvalid.
  ///
  /// In en, this message translates to:
  /// **'That name can\'t be used. Leave out slashes and control characters.'**
  String get fileNameInvalid;

  /// No description provided for @fileNameTooLong.
  ///
  /// In en, this message translates to:
  /// **'That name is too long.'**
  String get fileNameTooLong;

  /// No description provided for @dayToday.
  ///
  /// In en, this message translates to:
  /// **'Today'**
  String get dayToday;

  /// No description provided for @dayYesterday.
  ///
  /// In en, this message translates to:
  /// **'Yesterday'**
  String get dayYesterday;

  /// No description provided for @mobileDataTitle.
  ///
  /// In en, this message translates to:
  /// **'Send {size} on mobile data?'**
  String mobileDataTitle(String size);

  /// No description provided for @mobileDataReceiveTitle.
  ///
  /// In en, this message translates to:
  /// **'Download {size} on mobile data?'**
  String mobileDataReceiveTitle(String size);

  /// No description provided for @mobileDataWarning.
  ///
  /// In en, this message translates to:
  /// **'This will use your mobile data.'**
  String get mobileDataWarning;

  /// No description provided for @sendNow.
  ///
  /// In en, this message translates to:
  /// **'Send now'**
  String get sendNow;

  /// No description provided for @waitForWifi.
  ///
  /// In en, this message translates to:
  /// **'Wait for Wi-Fi'**
  String get waitForWifi;

  /// No description provided for @sendsOnWifi.
  ///
  /// In en, this message translates to:
  /// **'Sends when you are on Wi-Fi.'**
  String get sendsOnWifi;

  /// No description provided for @pickAgain.
  ///
  /// In en, this message translates to:
  /// **'Pick the files again to resend.'**
  String get pickAgain;

  /// No description provided for @dropToSend.
  ///
  /// In en, this message translates to:
  /// **'Drop to send to @{name}'**
  String dropToSend(String name);

  /// No description provided for @pickChat.
  ///
  /// In en, this message translates to:
  /// **'Pick a chat to send files.'**
  String get pickChat;

  /// No description provided for @showInFolder.
  ///
  /// In en, this message translates to:
  /// **'Show in folder'**
  String get showInFolder;

  /// No description provided for @deleteFromHistory.
  ///
  /// In en, this message translates to:
  /// **'Delete from history'**
  String get deleteFromHistory;

  /// No description provided for @deleteFromHistoryTitle.
  ///
  /// In en, this message translates to:
  /// **'Delete from history?'**
  String get deleteFromHistoryTitle;

  /// No description provided for @deleteFromHistoryBody.
  ///
  /// In en, this message translates to:
  /// **'Files already saved stay where they are.'**
  String get deleteFromHistoryBody;

  /// No description provided for @delete.
  ///
  /// In en, this message translates to:
  /// **'Delete'**
  String get delete;

  /// No description provided for @fromUser.
  ///
  /// In en, this message translates to:
  /// **'From @{name}'**
  String fromUser(String name);

  /// No description provided for @toUser.
  ///
  /// In en, this message translates to:
  /// **'To @{name}'**
  String toUser(String name);

  /// No description provided for @transferDetails.
  ///
  /// In en, this message translates to:
  /// **'Transfer details'**
  String get transferDetails;

  /// No description provided for @close.
  ///
  /// In en, this message translates to:
  /// **'Close'**
  String get close;

  /// No description provided for @detailsSpeed.
  ///
  /// In en, this message translates to:
  /// **'Speed'**
  String get detailsSpeed;

  /// No description provided for @detailsTimeLeft.
  ///
  /// In en, this message translates to:
  /// **'Time left'**
  String get detailsTimeLeft;

  /// No description provided for @detailsTook.
  ///
  /// In en, this message translates to:
  /// **'Took'**
  String get detailsTook;

  /// No description provided for @averageSpeed.
  ///
  /// In en, this message translates to:
  /// **'{size}/s average'**
  String averageSpeed(String size);

  /// No description provided for @detailsRoute.
  ///
  /// In en, this message translates to:
  /// **'Route'**
  String get detailsRoute;

  /// No description provided for @detailsCompression.
  ///
  /// In en, this message translates to:
  /// **'Compression'**
  String get detailsCompression;

  /// No description provided for @detailsVerified.
  ///
  /// In en, this message translates to:
  /// **'Verified'**
  String get detailsVerified;

  /// No description provided for @detailsViaServer.
  ///
  /// In en, this message translates to:
  /// **'Via server'**
  String get detailsViaServer;

  /// No description provided for @routeHeld.
  ///
  /// In en, this message translates to:
  /// **'Held on server'**
  String get routeHeld;

  /// No description provided for @compressionSmaller.
  ///
  /// In en, this message translates to:
  /// **'{n}% smaller'**
  String compressionSmaller(int n);

  /// No description provided for @notCompressed.
  ///
  /// In en, this message translates to:
  /// **'Not compressed'**
  String get notCompressed;

  /// No description provided for @partsProgress.
  ///
  /// In en, this message translates to:
  /// **'{done} of {total} parts'**
  String partsProgress(int done, int total);

  /// No description provided for @uploadedProgress.
  ///
  /// In en, this message translates to:
  /// **'Uploaded {progress}'**
  String uploadedProgress(String progress);

  /// No description provided for @downloadedProgress.
  ///
  /// In en, this message translates to:
  /// **'Downloaded {progress}'**
  String downloadedProgress(String progress);

  /// No description provided for @heldDeleteBy.
  ///
  /// In en, this message translates to:
  /// **'Deleted from the server if not received by {time}'**
  String heldDeleteBy(String time);

  /// No description provided for @savedTo.
  ///
  /// In en, this message translates to:
  /// **'Saved to {path}'**
  String savedTo(String path);

  /// No description provided for @pauseAll.
  ///
  /// In en, this message translates to:
  /// **'Pause all'**
  String get pauseAll;

  /// No description provided for @resumeAll.
  ///
  /// In en, this message translates to:
  /// **'Resume all'**
  String get resumeAll;

  /// No description provided for @sectionActive.
  ///
  /// In en, this message translates to:
  /// **'Active'**
  String get sectionActive;

  /// No description provided for @sectionWaiting.
  ///
  /// In en, this message translates to:
  /// **'Waiting'**
  String get sectionWaiting;

  /// No description provided for @sectionDoneToday.
  ///
  /// In en, this message translates to:
  /// **'Done today'**
  String get sectionDoneToday;

  /// No description provided for @nothingMoving.
  ///
  /// In en, this message translates to:
  /// **'Nothing moving.'**
  String get nothingMoving;

  /// No description provided for @bgSending.
  ///
  /// In en, this message translates to:
  /// **'Sending {files}'**
  String bgSending(String files);

  /// No description provided for @bgReceiving.
  ///
  /// In en, this message translates to:
  /// **'Receiving {files}'**
  String bgReceiving(String files);

  /// No description provided for @openSynk.
  ///
  /// In en, this message translates to:
  /// **'Open Synk'**
  String get openSynk;

  /// No description provided for @quit.
  ///
  /// In en, this message translates to:
  /// **'Quit'**
  String get quit;

  /// No description provided for @networkWifi.
  ///
  /// In en, this message translates to:
  /// **'Wi-Fi'**
  String get networkWifi;

  /// No description provided for @sendTo.
  ///
  /// In en, this message translates to:
  /// **'Send to'**
  String get sendTo;

  /// No description provided for @receiveFromAnyone.
  ///
  /// In en, this message translates to:
  /// **'Receive from anyone'**
  String get receiveFromAnyone;

  /// No description provided for @receiveFromAnyoneHint.
  ///
  /// In en, this message translates to:
  /// **'Let someone without Synk send you files on this Wi-Fi.'**
  String get receiveFromAnyoneHint;

  /// No description provided for @guestNoNetwork.
  ///
  /// In en, this message translates to:
  /// **'Connect to Wi-Fi to receive from anyone'**
  String get guestNoNetwork;

  /// No description provided for @guestTrust.
  ///
  /// In en, this message translates to:
  /// **'Use this only on a network you trust.'**
  String get guestTrust;

  /// No description provided for @guestCopyLink.
  ///
  /// In en, this message translates to:
  /// **'Copy link'**
  String get guestCopyLink;

  /// No description provided for @guestStop.
  ///
  /// In en, this message translates to:
  /// **'Stop'**
  String get guestStop;

  /// No description provided for @guestQrLabel.
  ///
  /// In en, this message translates to:
  /// **'Code for the receive link'**
  String get guestQrLabel;

  /// No description provided for @guestExpiredTitle.
  ///
  /// In en, this message translates to:
  /// **'This link has expired'**
  String get guestExpiredTitle;

  /// No description provided for @guestExpiredBody.
  ///
  /// In en, this message translates to:
  /// **'Make a new link to receive again.'**
  String get guestExpiredBody;

  /// No description provided for @guestNewLink.
  ///
  /// In en, this message translates to:
  /// **'New link'**
  String get guestNewLink;

  /// No description provided for @guestRow.
  ///
  /// In en, this message translates to:
  /// **'Guest'**
  String get guestRow;

  /// No description provided for @guestNotVerified.
  ///
  /// In en, this message translates to:
  /// **'Not verified'**
  String get guestNotVerified;

  /// No description provided for @guestPeerLabel.
  ///
  /// In en, this message translates to:
  /// **'From a guest'**
  String get guestPeerLabel;

  /// No description provided for @guestAskTitle.
  ///
  /// In en, this message translates to:
  /// **'Allow these files?'**
  String get guestAskTitle;

  /// No description provided for @guestAskDevice.
  ///
  /// In en, this message translates to:
  /// **'Says it is'**
  String get guestAskDevice;

  /// No description provided for @guestAskAddress.
  ///
  /// In en, this message translates to:
  /// **'Address'**
  String get guestAskAddress;

  /// No description provided for @guestAskFiles.
  ///
  /// In en, this message translates to:
  /// **'Files'**
  String get guestAskFiles;

  /// No description provided for @guestAskMore.
  ///
  /// In en, this message translates to:
  /// **'and {n, plural, =1{1 more} other{{n} more}}'**
  String guestAskMore(int n);

  /// No description provided for @guestUnknownDevice.
  ///
  /// In en, this message translates to:
  /// **'Unknown device'**
  String get guestUnknownDevice;

  /// No description provided for @guestAllow.
  ///
  /// In en, this message translates to:
  /// **'Allow'**
  String get guestAllow;

  /// No description provided for @guestDecline.
  ///
  /// In en, this message translates to:
  /// **'Decline'**
  String get guestDecline;

  /// No description provided for @guestDeclined.
  ///
  /// In en, this message translates to:
  /// **'Declined {n, plural, =1{1 file} other{{n} files}} from {device}.'**
  String guestDeclined(int n, String device);

  /// No description provided for @guestNoSpace.
  ///
  /// In en, this message translates to:
  /// **'There is not enough space for these files.'**
  String get guestNoSpace;
}

class _AppLocalizationsDelegate
    extends LocalizationsDelegate<AppLocalizations> {
  const _AppLocalizationsDelegate();

  @override
  Future<AppLocalizations> load(Locale locale) {
    return SynchronousFuture<AppLocalizations>(lookupAppLocalizations(locale));
  }

  @override
  bool isSupported(Locale locale) =>
      <String>['en'].contains(locale.languageCode);

  @override
  bool shouldReload(_AppLocalizationsDelegate old) => false;
}

AppLocalizations lookupAppLocalizations(Locale locale) {
  // Lookup logic when only language code is specified.
  switch (locale.languageCode) {
    case 'en':
      return AppLocalizationsEn();
  }

  throw FlutterError(
    'AppLocalizations.delegate failed to load unsupported locale "$locale". This is likely '
    'an issue with the localizations generation tool. Please file an issue '
    'on GitHub with a reproducible sample app and the gen-l10n configuration '
    'that was used.',
  );
}
