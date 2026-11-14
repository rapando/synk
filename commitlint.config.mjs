// Conventional Commits for PR commits and PR titles (.github/workflows/commitlint.yml).
// Keep the type list in step with scripts/git-hooks/commit-msg and release-please-config.json.
export default {
  extends: ['@commitlint/config-conventional'],
  rules: {
    'type-enum': [
      2,
      'always',
      ['feat', 'fix', 'perf', 'refactor', 'docs', 'test', 'build', 'ci', 'chore', 'revert', 'style'],
    ],
    // The local hook does not check case or body line length; keep CI no stricter.
    'subject-case': [0],
    'body-max-line-length': [0],
    'footer-max-line-length': [0],
  },
};
