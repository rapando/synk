import 'package:intl/intl.dart';

import '../l10n/app_localizations.dart';

const int _kilo = 1000;
const int _mega = _kilo * _kilo;
const int _giga = _mega * _kilo;
const int _oneDecimalBelow = 10;

enum _Unit { bytes, kilo, mega, giga }

_Unit _unitFor(int bytes) {
  if (bytes >= _giga) return _Unit.giga;
  if (bytes >= _mega) return _Unit.mega;
  if (bytes >= _kilo) return _Unit.kilo;
  return _Unit.bytes;
}

int _divisor(_Unit unit) => switch (unit) {
  _Unit.bytes => 1,
  _Unit.kilo => _kilo,
  _Unit.mega => _mega,
  _Unit.giga => _giga,
};

String _number(AppLocalizations l10n, int bytes, _Unit unit) {
  final value = bytes / _divisor(unit);
  final pattern = unit != _Unit.bytes && value < _oneDecimalBelow ? '0.#' : '0';
  return NumberFormat(pattern, l10n.localeName).format(value);
}

String _withUnit(AppLocalizations l10n, String value, _Unit unit) =>
    switch (unit) {
      _Unit.bytes => l10n.sizeBytes(value),
      _Unit.kilo => l10n.sizeKilobytes(value),
      _Unit.mega => l10n.sizeMegabytes(value),
      _Unit.giga => l10n.sizeGigabytes(value),
    };

/// "420 MB", "1.4 GB", "2.1 MB".
String formatBytes(AppLocalizations l10n, int bytes) {
  final unit = _unitFor(bytes);
  return _withUnit(l10n, _number(l10n, bytes, unit), unit);
}

/// "115 of 180 MB": the done figure uses the total's unit.
String formatProgress(AppLocalizations l10n, int done, int total) {
  final unit = _unitFor(total);
  return l10n.fileProgress(
    _number(l10n, done, unit),
    _withUnit(l10n, _number(l10n, total, unit), unit),
  );
}

/// "2 s", "3 min", "21 h".
String formatDuration(AppLocalizations l10n, Duration d) {
  final seconds = d.inSeconds;
  if (seconds < Duration.secondsPerMinute) {
    return l10n.durationSeconds(seconds);
  }
  if (seconds < Duration.secondsPerHour) {
    return l10n.durationMinutes((seconds / Duration.secondsPerMinute).ceil());
  }
  return l10n.durationHours((seconds / Duration.secondsPerHour).ceil());
}
