# File map

- `plan.md` — the owner's original brief; do not edit
- `CLAUDE.md` — short rules loaded into every session
- `docs/SPEC.md` — what Synk is and how it must behave; change only with the owner's approval
- `docs/PLAN.md` — ordered tasks, tiers, dependencies, status
- `docs/PROTOCOL.md` — (task 2) wire protocol, chunking, resume handshake, held-file encryption
- `designs/` — Google Stitch screens and `synk_protocol/DESIGN.md` tokens; reference only
- `.claude/skills/` — per-area working rules
- `.claude/agents/` — project agents (core, server, flutter, platform, network-tester, security-reviewer)
- `crates/synk-proto/` — (planned) wire types shared by engine and server
- `crates/synk-core/` — (planned) transfer engine; `net` module is the only iroh importer
- `crates/synk-ffi/` — (planned) flutter_rust_bridge surface
- `crates/synk-cli/` — (planned) terminal driver for tests and benchmarks
- `server/` — (planned) registry, login, contacts, relay, hold store; `migrations/` for SQL
- `app/` — (planned) Flutter app; `lib/theme`, `lib/components`, `lib/engine`, `lib/l10n`
- `tests/net/` — (planned) network profiles and benchmark harness
- `deploy/` — (planned) Vultr deployment config and runbook
