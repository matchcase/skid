# skid

**Keep the same skills in Claude Code, Codex, OpenCode, and Reasonix.**
Manage them in one `skid.toml` file alongside Claude Code subagents, slash
commands, and MCP servers.

`skid add` records a pin and installs the skill. Run `skid status` to see which
copies have drifted, `skid sync` to repair them, or `skid undo` to restore the
previous spec and sync again.

## Installation

You need Rust 1.88+ and Git. To install directly from GitHub, run

```sh
cargo install --git https://github.com/matchcase/skid
```

Or install from the root of a local checkout.

```sh
cargo install --path .
```

**Use one of the commands above until this project is published on crates.io.**
`cargo install skid` currently installs an [unrelated class scheduler](https://crates.io/crates/skid); once published, this package will be distributed as `skid-cli` (providing the `skid` binary).

At runtime, Git fetches `github:` and `git:` sources. Resolving or verifying
`npx:` service versions requires `npm`.

## Quick start

If you have a local skill at `~/skills/review/SKILL.md`, add its directory
to both Claude Code and Codex. You can try this offline.

```sh
skid init    # once, to create skid.toml
skid add 'path:~/skills/review' --agents claude-code,codex
skid status
```

You should see `review` marked `ok` for both agents. After editing the source,
run `skid update review` to record its new hash and refresh both copies.
To preview repairs to installed copies, run `skid sync --dry-run`.

## Commands

```
skid init                # scaffold a spec (agents = [claude-code])
skid add <spec>          # resolve → record pin → sync
skid rm <name>           # remove from spec → sync
skid update [name]       # re-resolve → show what changed → record → sync
skid sync                # the pure function: converge agent dirs to the spec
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

- **Pins live in `skid.toml`.** `add` and `update` record Git commits, local
  content hashes, and `npx:` package versions. If a `path:` source changes,
  `sync` stops until you restore the source or update its pin.
- **Sync checks each copy.** It stages changed files, verifies their hashes,
  and renames them into place. A `.skid` marker tracks which entries skid can
  remove. Run `sync` again after an interruption.
- **Changes are recoverable.** skid backs up replaced or removed entries as
  `*.skid-bak-*`. It also saves spec checkpoints for `skid undo`. Checkpoints
  contain the spec only, so keep your own history of local source files.

| agent | content placement | service declarations |
|---|---|---|
| claude-code | `~/.claude/skills/` · `~/.claude/agents/` (subagent) · `~/.claude/commands/` (command) | `~/.claude.json` (`mcpServers` key, non-destructive merge) |
| opencode | `~/.config/opencode/skills/` | none (deferred) |
| codex | `~/.codex/skills/` | none (deferred) |
| reasonix | `~/.agents/skills/` (convention root) | none (deferred) |
| generic | `SKID_GENERIC_DIRS` (colon-separated dirs) | none |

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

## Design documents

- [Design goals](PLAN.md)
- [Spec format, sources, pins, and placement](docs/spec.md)
- [Architecture, commands, and testing](docs/architecture.md)

## Development

```
make check     # fmt --check + clippy -D warnings + full test suite
make race      # the concurrency soundness suites (path ×20, git ×10)
make build     # release build
make install   # cargo install --path .
```

Requirements: Rust 1.88+ (edition 2024), the `git` CLI, and `npm` for resolving `npx:`
service versions. `git` is the only fetch primitive; there is no HTTP client in skid.

## License

Copyright © 2026 Sarthak Shah.

You may use skid under either the [MIT License](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option.
