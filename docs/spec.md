# skid spec v1: the spec file & payload model

Status: design-final (stateless revision) · Normative for `skid` v1 ·
See also the [architecture](architecture.md) and [design goals](../PLAN.md).

---

## 1. Design commitments (read this first)

The design commits only to what was observed, and to the *weakest* run-model: skid is a
pure function with no caller contract (Bennett, "The Optimal Choice of Hypothesis Is
the Weakest, Not the Shortest", arXiv:2301.12987).

| Observed | Committed |
|---|---|
| Skills are content an LLM reads; they rarely change and never "break at runtime" | **content class**: SHA-pinned, placed by sync, drift-checked by status |
| MCP servers are processes agents launch; `npx -y` latest is roulette | **service class**: version-pinned, declared into config files |
| Agent config lives in ~8 dirs, 5 formats, no owner (survey) | **one spec file** + per-agent placement facts (adapters) |
| The spec is the mutable input | **checkpointed generations**: every state-changing mutation snapshots the spec; `skid undo` restores the previous one and re-syncs (spec checkpoints, not a derived-dir store) |
| Claude Code stores user-scoped MCP servers in `~/.claude.json` alongside its own state | **non-destructive `mcpServers` merge**: merge only skid-managed entries under `"mcpServers"`, preserving unrelated top-level keys and unmanaged servers; tracked via a service marker so `rm`/`undo` clean up only skid-managed entries |
| Credentials appear as env-var references (`api_key_env`, `bearer_token_env_var`) | **env-var indirection only**; secrets never in spec |
| Invocation is unknowable (humans, agents, cron, CI, machines, all observed) | **no caller contract**: no prompts, no TTY checks, no derived-dir locks, deterministic, concurrent-safe (spec-file mutations serialize via `.skid.lock` flock) |
| Anything sync replaces or removes must not be destroyed | **backup before overwrite**: `*.skid-bak-*`, no bookkeeping |

Explicitly **cut** (rejected commitments): derived-dir content-addressed store & GC,
derived-dir generations, lockfile, dependency resolver, hooks/trust tiers, general
settings-file wiring, secrets files, sandbox, daemon, `url:` content sources, registry,
prompts, derived-dir locks. (Spec-input checkpoints for `skid undo`/`skid generations`,
an exclusive flock on `.skid.lock` for spec read-modify-write, and non-destructive
`mcpServers` merging into `~/.claude.json` ARE part of v1.)

**The one rule (PLAN.md §6): skid is for everyone. No persona-specific machinery in
any direction.** A feature whose justification names a class of user (hobbyist, org,
agent, human) is rejected. The org-monorepo example (teams, PR review, CI, and machines
consuming a revision) must work with zero org-specific machinery; it does.

## 2. Terminology

- **spec** (`skid.toml`): the single file describing an agent environment. Auto-maintained
  by `skid add`/`rm`/`update`; pins recorded **inline** as commands run.
- **content**: an inert payload an agent *reads* (skills, commands, subagents, hooks,
  instructions). Lifecycle: pin → sync places it → status checks it.
- **service**: a payload an agent *launches or connects to* (MCP servers). Lifecycle:
  pin → sync declares it → agent applies on restart.
- **cache** (`~/.local/share/skid/cache/<name>/`): the fetched tree of a git unit at its
  recorded pin, guarded by a `<name>.pin` (the pin) and a `<name>.content` sibling
  (a content hash of the cached tree/file). A cache is reused only when both match; a
  corrupt-but-pin-matching cache is refetched, never propagated into an agent dir
  (same integrity model as `path:`). Derived data: deletable, regenerable, never
  authoritative. `path:` sources bypass the cache entirely.
- **adapter**: per-agent knowledge (placement dirs, service-file format).
- **derived target**: an agent placement dir or declaration file (a build artifact of
  the spec). sync makes it equal the spec; nothing is deleted without a backup.

## 3. The spec (`skid.toml`)

The paths below use Linux defaults. See the [README](../README.md) for macOS
defaults and overrides.

Location: `~/.config/skid/skid.toml` (override with `SKID_SPEC`). Written by skid,
readable/editable by humans and agents alike. In a revisioned context (git repo), the
containing revision is the spec's own history and undo log.

```toml
[env]
agents = ["claude-code", "opencode", "reasonix"]   # agents this environment manages

# ── content class ────────────────────────────────────────────────────────────────
[[content]]
name = "frontend-design"                  # [a-z0-9-], <=64 chars
kind = "skill"                            # v1: skill (tree) | subagent (file) | command (file); kinds are data (see §6)
source = "github:acme/frontend-design"    # github: | git: | path:
revision = "9f1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c"   # recorded by add/update (full SHA)
agents = ["claude-code", "opencode"]      # default: [env].agents

[[content]]
name = "local-notes"
kind = "skill"
source = "path:~/skills/local-notes"
hash = "ab12…"                           # path: sources only; bare sha256 hex (no prefix), recorded by add/update

# ── service class ────────────────────────────────────────────────────────────────
[[service]]
name = "context7"
kind = "mcp"
source = "npx:@upstash/context7-mcp"
version = "0.7.5"                         # recorded pin; resolved only by `skid update`
env = { CONTEXT7_API_KEY = "${CONTEXT7_API_KEY}" }   # env-var reference; never a value
agents = ["claude-code"]
```

Rules:
- Unknown keys are **errors** (catch typos); a flat `metadata` string map is allowed on
  `[[content]]`/`[[service]]` entries (advisory only, never interpreted; rejected anywhere else).
- `name` unique within its class; a content and a service may not share a name.
  Content names are `[a-z0-9-]`, <=64 chars; service names also allow `.` and `_`
  (`npx:` packages and `command:` bins commonly carry them).
- Every pin (`revision`, `hash`, `version`) is **recorded, never inferred**: an entry
  without a pin is "unrecorded": `skid status` flags it, and `skid update <name>` records it.
  So a hand-edit that adds a content/service entry should be followed by
  `skid update <name>` (which records the pin from the source, then syncs), and only
  for entries whose source is unchanged do you just `skid sync`.
- A hand-edit that changes `source` without refreshing the pin fails with `FetchFailed`
  naming the unit and pointing at `skid update <name>` (the pin was recorded against the
  old source).
- No command edits `[env] agents`; hand-edit it, then run `skid sync`.

## 4. Sources & pins

| scheme | class | pin | integrity |
|---|---|---|---|
| `github:owner/repo[/subdir]` | content | `revision` = commit SHA (git's own content addressing) | git |
| `git:<url>[/subdir]` | content | `revision` = commit SHA; the repo path ends at the `.git` marker | git |
| `path:<dir>` | content | `hash` = sha256 over sorted (relpath, file-hash) pairs | computed; drift = hash change |
| `npx:<pkg>` | service | `version` (pinned; re-resolved only by `skid update` via the `npm view <pkg> version` CLI, no HTTP client) | package manager |
| `uvx:<pkg>` | service | none in v1 (declaration-only; invokes `uvx <pkg>` or `uvx <pkg>@<ver>` without `-y`; auto-pinning deferred until a `uvx` version primitive is observed) | none |
| `command:<bin>` | service | none (declaration only) | `status` checks PATH |
| `url:<endpoint>` | service | none (declaration only) | declared; reachability probing deferred (unobserved) |

`path:` hash policy: regular files hashed by content; symlinks hashed by their target
string (never followed); hidden files included; nothing ignored (no `.gitignore`
semantics); empty directories participate (as a marker), so a tree differing only by
an empty dir hashes differently, matching `copy_dir`, which preserves them.

Fetching: the `git` CLI (present on every machine with agents) for git sources; plain
copy for `path:`. No HTTP client, no archive extraction.

## 5. The environment directory

```
~/.local/share/skid/                 # SKID_HOME override
├── cache/                           # derived, deletable git fetch cache
│   ├── <name>/                      # fetched tree (or file) at recorded pin
│   ├── <name>.pin                   # pin this cache was built from
│   └── <name>.content               # content hash integrity guard
├── checkpoints/                     # spec-input generations (skid undo / generations)
│   ├── head                         # current generation seq
│   └── 0001.toml, 0002.toml, …      # linear snapshots of skid.toml (last 32 kept)
└── markers/                         # ownership markers for shared service files
    └── <agent>-services.json        # skid-managed server names (fail-closed)
```

There is no derived-dir store, no lockfile, no daemon, and no log: agent placement dirs
are regenerated from the spec, and `cache/` is deletable derived data. Backups
(`*.skid-bak-*`) live next to their targets in the agent directories (and next to
`~/.claude.json`), never inside `SKID_HOME`. Backups accumulate per content change (never
per sync; a no-op sync adds nothing) and there is deliberately **no auto-cleanup**: they
are surfaced by `status` and deleted by hand. Stale staging dirs (`*.skid-new-*` from
interrupted syncs) are swept from placement dirs, service-file parents (prefix-scoped to
that service file), markers, and the cache at sync time, by owning-pid liveness (Unix via
`kill(pid, 0)`; abandoned-by-age elsewhere): a live sync is never touched, and a dead
one is moved aside into `*.skid-bak-*`. The sweep is dot-anchored and shape-checked
(`<pid>-<ts>`): a user file that merely contains `skid-new` is never touched.

## 6. Placement: adapters & kinds

Adapters are **facts, not machinery**: a table of (agent, kind) → placement dirs, plus
the agent's config-file format for services. Adding an agent or kind is a table row +
tests. Placement is **copy mode everywhere**: agent dirs are derived build artifacts, so
duplication among agents is harmless (the disease was unmanaged duplication; the cure is
regeneration, not deduplication).

| agent | content placement | service declaration file | notes |
|---|---|---|---|
| claude-code | `~/.claude/skills/` (tree) · `~/.claude/agents/` (file, subagent) · `~/.claude/commands/` (file, command) | `~/.claude.json` (`mcpServers` key, non-destructive merge) | user-scoped Claude Code MCP servers live in `~/.claude.json` (`.mcp.json` is project-scoped only) |
| opencode | `~/.config/opencode/skills/` (copy) | none (not managed in v1: `opencode.json` holds user model/config; deferred until a native separate file is observed) | reads plain `SKILL.md` dirs |
| codex | `~/.codex/skills/` (copy) | none (not managed in v1: codex declares MCP servers in `config.toml`/project files, with no claimable user-level whole-file slot) | reads plain `SKILL.md` dirs |
| reasonix | `~/.agents/skills/` (copy) | none (not managed in v1: `config.toml` is user-owned for providers and secrets, so it is never claimed) | reasonix's config names `~/.agents/skills` as a convention root and the shipped exclusion line is commented out (scanned by default, though evidence is a config comment rather than an API guarantee); if a setup does not scan it, add the dir to `[skills] paths` |
| generic | user-configured dirs (`SKID_GENERIC_DIRS`, colon-separated) | none | any agent reading plain `SKILL.md` dirs |

Kinds (all content; table rows, where adding one is a facts-row + tests): `skill`
(tree units), `subagent` (file units, `<name>.md`), `command` (file units,
`<name>.md`, auto-discovered by the agent from its commands dir).

**Deferred, with reasons** (rather than shipped half-working):
`hook`: the agent activates hooks through its *settings* file (`hooks` key), so
merely placing a script in the hooks dir would be inert; it needs settings wiring,
which skid deliberately does not do.
`instructions`: `CLAUDE.md` is a user-authored memory file with a *fixed* target
(not name-keyed), which does not fit the derived-ownership model: claiming it
wholesale would fight the user, who edits it constantly.

**Tree vs file units.** A `skill` is a directory tree placed at `dir/<name>/`; a
`subagent` or `command` is a single file placed at `dir/<name>.md` (claude-code:
`~/.claude/agents/` and `~/.claude/commands/`).
A unit is a file-unit when its source resolves to a file (`path:` to a file, or a git
subdir naming a file such as `git:url.git/agents/x.md`). File-units are hashed by content,
copied by content, and verified the same way; `skid add` derives the unit name from the
source stem (`reasoning.subagent.md` → `reasoning-subagent`) and the placement target is
always `<name>.md` (agents read the frontmatter `name`, so the file name is cosmetic).

**Derived-dir semantics**: for each agent placement dir, sync ensures every unit the spec
assigns to that agent is present and matches its source. A `.skid` marker in each
placement dir tracks entries skid itself placed, so removals back up (`name.skid-bak-<pid>-<ts>`)
and remove only previously skid-managed entries that are no longer in the spec;
never-managed user files are left alone. Overlapping placement dirs across agents
(duplicate targets for the same unit) are a parse error.

## 7. Config slices (services)

- Shared agent config files (claude-code: `~/.claude.json`, under the top-level
  `"mcpServers"` object) are updated **non-destructively**:
  - Generated from `[[service]]` entries: name, source (`npx:` with `-y`, `uvx:` without
    `-y`, `command:`, `url:`), pinned version, `env` (with `${VAR}` expanded **at sync
    time** from the process environment only; an unset `${VAR}` is an **error**, and sync
    fails naming the variable). The expanded value is written into the config at rest.
  - All unrelated top-level keys (e.g. `numStartups`, `projects`, `oauthAccount`) and all
    unmanaged entries inside `"mcpServers"` are preserved verbatim.
  - A service ownership marker (`SKID_HOME/markers/<agent>-services.json`) records which
    server names skid placed, so `skid rm` and `skid undo` remove only skid-managed
    servers while leaving everything else untouched. Corrupt existing JSON is refused
    rather than clobbered.
  - Before any write, the pre-change file is copied to a sibling `*.skid-bak-<pid>-<ts>`
    (preserving Unix file permissions, without ever unlinking the live target), and the
    updated JSON is atomically renamed into place. If the spec declares no services and no
    previously managed servers exist, the file is never touched.
- **skid never starts, stops, or probes a running MCP server**; agents pick up
  declaration changes on restart.

## 8. Update semantics

- `skid update [name]` is the **only** way pins move:
  - git content: fetch → new SHA → show `git log --oneline <old>..<new>` summary → record
    new SHA → sync.
  - `path:` content: recompute hash → show changed → record → sync.
  - services (npx only in v1): re-resolve version (`npm view <pkg> version`) → show
    old → new → record → sync. `uvx:` entries are declaration-only.
- `skid add` pins the resolved SHA/version at install time. Content drift upstream is
  invisible until `update`, by design (content is stable; surprise is the enemy).
- A pin that no longer exists upstream (force-push, deleted repo/package) is
  `FetchFailed`: the old pin is kept, the spec is untouched; recovery is `skid update`
  on the unit once upstream is fixed, or a manual spec edit.
- Downgrade = same path; nothing special.

## 9. sync: the pure function

`skid sync` converges agent dirs to the spec. It is the only machinery, and it has no
caller contract: any number of callers (humans, agents, cron, CI, image builds) may run it
concurrently; interleaved syncs converge (every overwrite is backup-then-replace, copies are
verified before atomic renames, and a crash mid-sync is recovered by simply running
sync again).

1. For each content unit, obtain the tree: `path:` sources come directly from the source
   dir; git sources from the cache (fetching into it only when the pin changed).
2. For each unit × agent: ensure the placement entry equals the tree (copy when missing
   or different). Copies are staged under a **pid-qualified** `*.skid-new-<pid>-<ts>`
   name and **hash-verified against the tree before the atomic rename**, so a partial
   copy is never placed, and no two processes can touch the same staging path. If the
   rename loses a race to a concurrent sync, the winner's tree is accepted when it
   matches (verified), else sync fails loudly and the rerun converges.
3. For each placement dir: back up and remove skid-managed entries (`.skid` marker) the
   spec no longer assigns. Stale staging dirs from interrupted syncs are swept by
   owning-pid liveness (a live pid is never touched).
4. For each adapter with a service-file slot that has declared or previously-managed
   services: merge managed entries non-destructively into its `"mcpServers"` map
   (preserving unrelated top-level keys and unmanaged servers), back up the previous file
   in place if anything changed, atomically write the updated file, and update the
   service marker.

`--dry-run` (Plan mode) reports every action a real run would take, including
stale-staging sweeps, without performing it. `skid undo` restores the previous spec
checkpoint under `SKID_HOME/checkpoints/` and re-syncs (`skid generations` lists them);
reverting `skid.toml` in a VCS and running `skid sync` works identically. `status` is the
read-only counterpart: presence and local comparison, touching no network by default;
`--verify-services` is the opt-in that checks pinned `npx:` versions against the registry.

## 10. Supply-chain note (read before installing from a source)

skid never executes spec content and never prompts for trust. But installing a
entry makes the **agent** act on it: a content unit (skill) is *read* as
`SKILL.md`, and a service (`npx:`/`uvx:`/`command:`) is *launched* by the agent. So
the risk is at the agent layer, exactly as if you ran the source's code. skid's
protections are limited to: hard pins (git SHA / content hash, so installs never
float to "latest" until a deliberate `skid update`), content-verified fetch, and
backup-first delivery. Treat a skill or service from an untrusted source as you
would any code you run: review it, or use a trusted/curated source.
