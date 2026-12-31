# skid

**Sync pinned skills across Claude Code, Codex, OpenCode, and Reasonix from one `skid.toml`.** For Claude Code, skid also manages subagents, slash commands, and MCP servers.

`skid add` resolves a source, records an inline pin, and installs it. Run `skid status` to detect drift, `skid sync` to repair it, or `skid undo` to restore a previous spec checkpoint and re-sync.

## Supported agents

| agent | content placement | service declarations |
|---|---|---|
| claude-code | `~/.claude/skills/` · `~/.claude/agents/` (subagent) · `~/.claude/commands/` (command) | `~/.claude.json` (`mcpServers` key, non-destructive merge) |
| opencode | `~/.config/opencode/skills/` | none (deferred) |
| codex | `~/.codex/skills/` | none (deferred) |
| reasonix | `~/.agents/skills/` (convention root) | none (deferred) |
| generic | `SKID_GENERIC_DIRS` (colon-separated dirs) | none |

## Installation

You need Rust 1.88+ and Git. To install directly from GitHub, run

```sh
cargo install --git https://github.com/matchcase/skid --locked
```

Or install from the root of a local checkout.

```sh
cargo install --path . --locked
```

**Use one of the commands above until this project is published on crates.io.**
`cargo install skid` currently installs an [unrelated class scheduler](https://crates.io/crates/skid); once published, this package will be distributed as `skid-cli` (providing the `skid` binary).

At runtime, Git fetches `github:` and `git:` sources. Resolving or verifying
`npx:` service versions requires `npm`.

## Quick start

Try the full pin, drift-detection, and repair loop offline in a disposable
directory (the subshell keeps your real `$HOME` untouched):

```sh
(
  demo=$(mktemp -d)
  trap 'rm -rf "$demo"' EXIT
  mkdir -p "$demo/home" "$demo/skills/review"
  cat <<'EOF' > "$demo/skills/review/SKILL.md"
---
name: review
description: Check diffs for edge cases
---

Inspect modified files for edge cases and missing tests.
EOF

  export HOME="$demo/home" SKID_SPEC="$demo/skid.toml" SKID_HOME="$demo/data"

  skid init
  skid add "path:$demo/skills/review" --agents claude-code,codex
  skid status

  # Edit one installed copy to introduce drift (status exits 3)
  printf '\nlocal edit\n' >> "$HOME/.codex/skills/review/SKILL.md"
  skid status || echo "drift detected (exit $?)"

  # Preview and apply the repair
  skid sync --dry-run
  skid sync
  skid status
)
```

The first `skid status` marks `review` as `ok` for both agents. Editing the
installed copy causes `skid status` to report drift and exit `3`; `skid sync`
backs up the modified copy (`*.skid-bak-*`) and restores the pinned content.
After intentional edits to a local source directory, run `skid update review`
to record its new hash and refresh every installed copy.

## Commands

```
skid init                # scaffold a spec (agents = [claude-code])
skid add <spec>          # resolve → record pin → sync
skid rm <name>           # remove from spec → sync
skid update [name]       # re-resolve → show what changed → record → sync
skid sync                # make agent dirs and service configs match the spec
skid status              # presence + local compare + backups (no network by default)
skid undo                # restore the previous spec checkpoint, then re-sync
skid generations         # list spec checkpoints (newest first)
```

Exit codes: `0` clean · `1` error · `2` usage · `3` drift (`status`).
Global flags include `--dry-run`, `--verbose`, and `--json`.
Use `skid status --verify-services` to check pinned `npx:` versions against
the registry.

Set `SKID_SPEC` to override the spec file and `SKID_HOME` to override the data
directory. Linux defaults to `~/.config/skid/skid.toml` and `~/.local/share/skid`
when the corresponding XDG variables are unset. On macOS, the spec and data
both live under `~/Library/Application Support/skid/` by default.

## The spec

This example uses an illustrative Git revision. Run `skid add` to record real
pins. Set `agents` on an entry to override the defaults in `[env]`.

```toml
[env]
agents = ["claude-code", "opencode", "codex"]

[[content]]
name = "frontend-design"
source = "github:acme/frontend-design"     # github: | git: | path:
revision = "9f1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c"

[[service]]
name = "context7-mcp"
source = "npx:@upstash/context7-mcp"
agents = ["claude-code"]
version = "0.7.5"                          # pin recorded by add/update
```

## How it works

Sync reconciles managed files with the pinned specification and preserves
unrelated entries.

- **Pins live in `skid.toml`.** `add` and `update` record Git commits, local
  content hashes, and `npx:` package versions. If a `path:` source changes,
  `sync` stops until you restore the source or update its pin.
- **Sync checks each copy.** It stages changed files, verifies their hashes,
  and renames them into place. A `.skid` marker tracks which entries skid can
  remove. Run `sync` again after an interruption.
- **Changes are recoverable.** skid backs up replaced or removed entries as
  `*.skid-bak-*`. It also saves spec checkpoints for `skid undo`. Checkpoints
  contain the spec only, so keep your own history of local source files.

## Safety

Review skills and services before adding them. An agent reads skill instructions
with its own privileges and can run commands declared by an MCP service.
A pin keeps the selected version stable, but a malicious skill can still
inject instructions into an agent's context.

skid uses Git and npm to resolve sources. It never launches an MCP server.
For `command:` services, `status` checks the executable on `PATH`.
For `uvx:` services, specify a version in the spec if you need a pin.

Use environment variable references such as `${API_KEY}` in the spec. skid
expands them when writing the agent configuration, so protect that file and
its backups.

## Documentation

- [Spec format, sources, pins, and placement](docs/spec.md)
- [Architecture, commands, and testing](docs/architecture.md)
- [Changelog](CHANGELOG.md)

## Development

```
make check     # fmt --check + clippy -D warnings + full test suite
make race      # the concurrency soundness suites (path ×20, git ×10)
make build     # release build
make install   # cargo install --path . --locked
```

Requirements: Rust 1.88+ (edition 2024), the `git` CLI, and `npm` for resolving `npx:`
service versions. `git` is the only fetch primitive; there is no HTTP client in skid.

## License

Copyright © 2026 Sarthak Shah.

You may use skid under either the [MIT License](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option.
