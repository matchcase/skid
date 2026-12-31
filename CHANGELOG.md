# Changelog

Notable changes to skid, newest first. Versions follow [semver](https://semver.org/).

## v0.1.0

The first complete cut of skid: a deliberately minimal, stateless environment
manager for AI coding agents. One spec file, one pure function, eight commands.

### Added

- **The spec** (`skid.toml`): one declarative file describing an agent environment
  (`[env] agents`, `[[content]]` units, and `[[service]]` entries), with pins recorded
  **inline** (git revision, `path:` content hash, service version). No lockfile.
- **`sync`**: the pure function `(spec, sources) → agent dirs`. Stateless for the
  derived dirs: no store, no daemon, no prompts. Idempotent and concurrent-safe;
  interleaved syncs converge.
- **Commands**: `init`, `add`, `rm`, `update`, `sync`, `status`, plus `undo` and
  `generations` (spec checkpoints).
- **Kinds**: `skill` (directory trees), `subagent` and `command` (single `.md` files,
  name-keyed). `skid add --kind` overrides the shape-derived kind when a source is
  ambiguous (a `.md` file is a subagent, or a slash command).
- **Undo as spec checkpoints**: every mutation that changes the spec records a
  generation under `SKID_HOME/checkpoints/`; `skid undo` restores the previous one and
  re-syncs. History is linear: an undo steps the head back, and the next mutation
  truncates the stale future.
- **Two payload classes**: *content* (inert files such as `skill` trees and `subagent` files,
  git-SHA- or content-hash-pinned) and *services* (MCP servers; version-pinned, with
  env-var-only credentials).
- **Adapters as placement facts**: `claude-code` (skills + subagents + commands +
  non-destructive `~/.claude.json` `mcpServers` merge), `opencode`, `codex`, `reasonix`
  (skills), and `generic` via `SKID_GENERIC_DIRS`. Adding an agent or kind is a table
  row + tests.
- **`status`**: the one read-only view (presence + local comparison + backups). Never
  executes anything and touches no network by default; exit `3` on drift. It flags a
  corrupt `.skid` marker (which silently disables cleanup) and is explicit that
  `npx:`/`uvx:` availability is unverified offline. `status --verify-services` is the
  opt-in registry check that confirms a pinned service version still resolves.
- **Safety guarantees**: nothing in the spec executes; every replacement or removal is
  backup-first (`*.skid-bak-*`, never auto-deleted); a `.skid` marker scopes removals
  to skid-placed entries so user content is never touched; staging is pid-qualified and
  hash-verified before an atomic rename; spec and checkpoint writes are atomic.
- **Integrity**: the fetch cache is verified by pin **and** content hash in every
  consumer; a corrupt cache is refetched, never propagated. Git fetches are strictly
  non-interactive (no credential or SSH prompt) and time-bounded, so a hung remote
  fails fast instead of wedging.
- **Concurrency**: the derived dirs need no locks (backup + verified rename converges);
  spec mutations are serialized by an exclusive lock because the spec is state.
- **CLI plumbing**: `--dry-run` (Plan mode, a faithful preview), `--verbose`,
  `--json` (machine-readable results on stdout, diagnostics on stderr), exit codes
  `0` ok / `1` error / `2` usage / `3` drift.

- **Adversarial-input coverage**: a deterministic fuzz harness (fixed corpus +
  seeded mutation generator) asserts the spec parser (a trust boundary, since a spec
  arrives from a repo or PR) always fails cleanly: never a panic, never a bad exit.

### Changed

- Switched skid from `GPL-3.0-or-later` to `MIT OR Apache-2.0`. Users can
  choose the [MIT License](LICENSE-MIT) or the [Apache License 2.0](LICENSE-APACHE).

### Notes

- Verified by 25 unit + 50 integration tests, hermetic (local `file://` git remotes
  and PATH shims, no network) plus repeated concurrency soundness runs and the fuzz
  harness on Linux and macOS.
- Requires Rust 1.88+ (edition 2024) and the `git` CLI; `npm` only for resolving `npx:`
  service versions.
