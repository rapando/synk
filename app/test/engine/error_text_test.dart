import 'package:flutter_test/flutter_test.dart';
import 'package:synk/engine/error_text.dart';
import 'package:synk/engine/models.dart';

void main() {
  test('errorSentence capitalises and ends with a full stop', () {
    expect(
      errorSentence('cannot reach the server'),
      'Cannot reach the server.',
    );
    expect(errorSentence('Already a sentence.'), 'Already a sentence.');
    expect(errorSentence('really?'), 'Really?');
    expect(errorSentence('  '), '');
  });

  test('invite problems from the bridge errors', () {
    InviteProblem? of(EngineErrorCode code, String message) =>
        inviteProblemOf(EngineError(code, message));
    expect(
      of(
        EngineErrorCode.inviteUnavailable,
        'server answered 409 Conflict: invite already used',
      ),
      InviteProblem.used,
    );
    expect(
      of(
        EngineErrorCode.inviteUnavailable,
        'server answered 410 Expired: invite expired',
      ),
      InviteProblem.expired,
    );
    expect(
      of(EngineErrorCode.inviteUnavailable, 'server answered 404 NotFound'),
      InviteProblem.notFound,
    );
    expect(
      of(EngineErrorCode.badInvite, 'invalid invite link or token'),
      InviteProblem.notFound,
    );
    expect(
      of(
        EngineErrorCode.invalidArgument,
        'server answered 400 BadRequest: you cannot accept your own invite',
      ),
      InviteProblem.own,
    );
    expect(of(EngineErrorCode.serverUnreachable, 'offline'), isNull);
  });
}
