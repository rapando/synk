import 'models.dart';

/// An engine message as a sentence: first letter upper-cased, a full stop at
/// the end. The engine's words are kept otherwise.
String errorSentence(String message) {
  final text = message.trim();
  if (text.isEmpty) return text;
  final first = String.fromCharCode(text.runes.first);
  final rest = text.substring(first.length);
  final last = text[text.length - 1];
  final stop = '.!?'.contains(last) ? '' : '.';
  return '${first.toUpperCase()}$rest$stop';
}

/// Why an invite link cannot be previewed or accepted.
enum InviteProblem {
  /// Someone already used it.
  used,
  expired,

  /// The person's own link.
  own,

  /// Unknown, cancelled, or not an invite link.
  notFound,
}

/// The [InviteProblem] behind [error], or null when the error is not about the
/// link itself (no connection, rate limit, …).
///
/// The bridge reports used, expired, cancelled, and unknown links all as
/// `inviteUnavailable`; the server's answer in the message tells them apart
/// (`409 Conflict: invite already used`, `410 Expired: invite expired`,
/// `404 NotFound`). An own link is a `400` "own invite" answer.
InviteProblem? inviteProblemOf(EngineError error) {
  final text = error.message.toLowerCase();
  switch (error.code) {
    case EngineErrorCode.inviteUnavailable:
      if (text.contains('already used') || text.contains('conflict')) {
        return InviteProblem.used;
      }
      if (text.contains('expired')) return InviteProblem.expired;
      if (text.contains('own invite')) return InviteProblem.own;
      return InviteProblem.notFound;
    case EngineErrorCode.badInvite:
      return InviteProblem.notFound;
    case EngineErrorCode.invalidArgument:
      return text.contains('own invite') ? InviteProblem.own : null;
    default:
      return null;
  }
}
