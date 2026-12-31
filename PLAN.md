# skid: one spec, one pure function, eight commands

**An environment manager for AI coding agents** · status: design-final (stateless
revision) · **decided: Rust** · `docs/spec.md` (normative formats) ·
`docs/architecture.md` (the engine, milestones)

---

## 1. What it is

A tiny tool that **converges an agent environment** (skills and MCP servers) to a
single declarative spec file. Inspired by nix/guix; stripped of the package-manager
machinery: no store, no lockfile, no daemon, no prompts, no derived-dir locks. (We keep
spec checkpoints under `SKID_HOME/checkpoints/` for `skid undo`/`skid generations`, and
an exclusive flock on `.skid.lock` to serialize spec read-modify-write mutations; the
heavy store/generation machinery and locks for derived agent dirs are gone.)

## 2. The problem (observed, not assumed)

A survey of this machine found: 8+ agent install targets with divergent layouts, skills
stored as plain directory copies with no inventory tool ("what do I have, where, is it
current?" is unanswerable), zero MCP servers configured (declaring one means hand-writing
`~/.claude.json`, codex `config.toml`, opencode.json, and Reasonix `config.toml` in four
different shapes), and existing tools (`npx skills`, plugin systems, registries) that
copy files without pins, convergence, or health.

## 3. The design

| Component | Shape |
|---|---|
| **One spec file** | `skid.toml`: agents, `[[content]]`, `[[service]]`, and pins recorded inline by `add`/`update`. No lockfile. |
| **Two payload classes** | content (inert files; git-SHA-pinned) · services (processes; version-pinned; env-var credentials only) |
| **One pure function** | `skid sync : (skid.toml, sources) → agent dirs`. Stateless for derived dirs, idempotent, deterministic, prompt-free, concurrent-safe. Run by anyone, any number of times, by anything; the caller is unknowable and irrelevant. |
| **Derived agent dirs** | Placement dirs are derived from the spec (`.skid` markers scope removals so user files are left alone); `~/.claude.json` merges only managed `mcpServers` entries while preserving unrelated keys and user servers; anything replaced or removed is first backed up to `*.skid-bak-*`, so nothing is ever destroyed. |
| **Spec checkpoints (`skid undo`)** | Every state-changing mutation snapshots `skid.toml` under `SKID_HOME/checkpoints/`. `skid undo` restores the previous generation and re-syncs (`skid generations` lists them). Because the spec is a plain text file, VCS revert + `skid sync` works too. |
| **A cache, not a store** | `~/.local/share/skid/cache/<name>/` holds the fetched tree per git unit (pin+content-hash-checked, deletable, regenerable). `path:` sources sync straight from source. |
| **Adapters are facts** | (agent, kind) → placement dirs + service-file format. Adding an agent or kind is a table row. |
| **git is the fetch primitive** | pins are commit SHAs; the `git` CLI fetches; `npm view` resolves service versions. No HTTP client. |

## 4. CLI (eight commands)

```
skid init                # scaffold a spec (agents = [claude-code], the v1 adapter set)
skid add <spec>          # resolve → record pin → sync
skid rm <name>           # remove from spec → sync
skid update [name]       # re-resolve → show what changed → record → sync
skid sync                # the pure function: converge agent dirs to the spec
skid status              # presence + local compare + backups (no network by default)
skid undo                # restore the previous spec checkpoint, then re-sync
skid generations         # list spec checkpoints (newest first)
```

Global: `--dry-run` (show what sync would change), `--verbose`, `--json`.
Exit codes: 0 clean · 1 error · 2 usage · 3 drift (`status`).

## 5. Roadmap

- **v1 (this repo)**: the eight commands (`init add rm update sync status undo
  generations`), `skill` + `subagent` + `command` kinds (tree and file
  units), claude-code + opencode + codex + reasonix + generic placement facts,
  `~/.claude.json` (`mcpServers` non-destructive merge) declarations, drift-checking
  `status` (offline by default, opt-in `--verify-services`), `skid undo`/`skid generations`
  (spec checkpoints), content-verified cache.
- **Later, observation-gated**: more agents and kinds (`hook` and `instructions`,
  deferred with reasons in `docs/spec.md` §6) as table rows; service declarations for
  agents whose config formats are observed; a registry only if discovery is observed
  to hurt.
- **Not planned**: derived-dir store/GC/generations, lockfile, resolver, hooks, prompts,
  derived-dir locks, daemon, registry, sandboxing, arbitrary settings-file templating.

## 6. Non-goals (including the one rule)

- **skid is for everyone.** It is not an org tool, not a hobbyist tool, not an agent
  tool, not a human tool; those are the same tool. A feature whose justification names
  a class of user is rejected; a feature must be dead-weight-free for every plausible
  user. (The org-monorepo test: it must work with zero org-specific machinery, and it
  does, because the spec is a file in a revisioned context, which is universal.)
- A skill format (we consume SKILL.md), a build system, running or probing MCP
  processes, fighting agents for files they own, anything Nix does that a text file
  doesn't need.

## 7. Sources

Agent Skills spec (agentskills.io); Claude Code plugins/marketplaces docs; opencode
docs; skills.sh / Smithery / Glama / mcp.so; nix.dev + Guix manual; home-manager;
chezmoi; GNU Stow; arXiv:2301.12987 (weakness); local survey of `~/.claude`, `~/.codex`,
`~/.codewhale`, `~/.hermes`, `~/.reasonix`, `~/.config/opencode`.
