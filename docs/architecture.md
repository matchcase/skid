# skid architecture v1 (Rust)

Status: design-final (stateless revision) · Companion to the [spec](spec.md) and
[design goals](../PLAN.md). One crate, one pure function, eight commands.

---

## 1. Principles

1. **skid is a pure function with no caller contract** (spec.md §1, §9): `sync : (spec,
   sources) → agent dirs`. Stateless for derived dirs, idempotent, deterministic,
   prompt-free, concurrent-safe. It does not know, care, or behave differently based on
   who invokes it: humans, agents, cron, CI, and machines are interchangeable.
2. **Spec checkpoints for undo (and VCS-friendly).** Every state-changing spec mutation
   appends a snapshot under `SKID_HOME/checkpoints/`; `skid undo` restores the previous
   generation and re-syncs (`skid generations` lists them). Because `skid.toml` is a plain
   text file, reverting it in git and running `skid sync` works identically.
3. **Agent dirs are derived.** Placement dirs are converged to the spec (`.skid` markers
   scope removals so user files are untouched); `~/.claude.json` merges only skid-managed
   `mcpServers` entries while preserving unrelated top-level keys and unmanaged servers.
   Nothing is destroyed: every replacement or removal is preceded by `*.skid-bak-*`.
4. **Two payload classes** (content vs services): one rule per class, no exceptions.
5. **No machinery for unobserved problems, and no persona-specific machinery in any
   direction** (PLAN.md §6): a feature whose justification names a class of user is
   rejected.

## 2. Workspace (one crate)

```
skid/
├── Cargo.toml
├── src/
│   ├── main.rs            # clap CLI (derive), exit codes, --json
│   ├── spec.rs            # skid.toml types, parse, validation, atomic writes
│   ├── checkpoint.rs      # spec-input generations (skid undo / skid generations)
│   ├── fetch.rs           # git (CLI) checkout of pinned SHA; path: copy + hash; npm view
│   ├── engine.rs          # sync: the pure function (trees → placements → configs) + SpecLock
│   ├── adapters.rs        # placement facts + non-destructive service-config merging
│   ├── status.rs          # presence + local compare + backups (+ opt-in --verify-services)
│   └── errors.rs          # error enum → stable codes
└── tests/                 # integration: hermetic homes, fake git remotes, fuzz harness
```

Dependencies: `clap`, `serde`, `toml`, `serde_json`, `sha2`/`hex`, `anyhow`/`thiserror`,
`dirs`, `fs-err`, `fs2` (exclusive flock on `.skid.lock` for spec read-modify-write),
`libc` (Unix target only, for portable `kill(pid, 0)` liveness checks), `tempfile`. No
async, no HTTP, no git library: the `git` CLI is the fetch primitive, and `npm view` is the
version primitive.

## 3. Data model

```rust
pub struct Spec { env: Env, content: Vec<Content>, services: Vec<Service> }
pub struct Env  { agents: Vec<String> }
pub struct Content { name, kind, source, revision: Option<String>, hash: Option<String>, agents }
pub struct Service { name, kind, source, version: Option<String>, env: BTreeMap<String,String>, agents }
pub enum ContentSource { Github{..}, Git{url, subdir}, Path(PathBuf) }
pub enum ServiceSource { Npx{pkg}, Uvx{pkg}, Command{bin}, Url(String) }
```

The spec (`skid.toml`) is the single source of truth: no lockfile (pins are inline) and
no derived-dir store or manifest. `SKID_HOME/checkpoints/` keeps linear snapshots of
`skid.toml` for `skid undo`/`skid generations`, and `SKID_HOME/markers/` tracks managed
service names in shared config files like `~/.claude.json`.

## 4. Adapters: facts, not code

```rust
pub struct Adapter {
    pub id: String,
    pub placements: BTreeMap<String, Vec<Placement>>,  // kind → dirs + Tree/File mode
    pub service_file: Option<(PathBuf, McpShape)>,
}
```

- Placement dirs are per-agent facts (spec.md §6); copy mode everywhere, since agent dirs are
  derived and duplication is harmless. Duplicate targets across agents are a parse error.
- v1 facts table: `claude-code` (`skill` tree → `~/.claude/skills`, `subagent`/`command`
  files → `~/.claude/agents` and `~/.claude/commands`, + `~/.claude.json` `"mcpServers"`
  non-destructive merge), `opencode`/`codex`/`reasonix` (`skill` only; reasonix uses
  `~/.agents/skills`, a convention root per its own config docs, scanned by default with the
  exclusion line commented out; may need `[skills] paths`), `generic`
  (`SKID_GENERIC_DIRS`). Placements are keyed by kind with a `Tree`/`File` mode
  (file-units land at `dir/<name>.md`). Adding an agent or kind = a row here + tests.
- Service-declaration merging is a pure function
  `(existing_bytes, desired_services, previously_managed, env, shape) → MergedServiceConfig`;
  `${VAR}` expansion at sync time from the process environment; unset → `UnsetVar`;
  unrelated top-level keys and unmanaged servers are preserved verbatim.
- Adding an agent = a row in the facts table + golden tests. No adapter interface,
  because there is no adapter behavior.

## 5. The engine: `sync` (the only machinery)

```
sync(spec, home):
  for unit in content:
    tree = path: source dir        | git: cache/<name>/ if <name>.pin + <name>.content match
                                   |      else fetch into cache/<name> (temp + rename), write markers
    for agent in unit.agents, for pl in adapter.placements[unit.kind]:
      target = pl.dir/<entry>
      if target exists and hash_unit(target) == hash_unit(tree): record in .skid marker; continue
      if plan: report "would sync"; continue
      create dir; if target exists (and still differs on re-check): rename → target.skid-bak-<pid>-<ts>
      copy unit → target.skid-new-<pid>-<ts> (file by content, tree by dir);
      hash-verify the copy; rename → target; record in .skid marker
      (a lost rename race accepts the winner's tree when it hash-matches, else fails)
  for adapter, for pl in adapter.placements:
    for managed entry in .skid marker not assigned by spec to pl.dir:
      if plan: report "would back up and remove"; continue
      rename → entry.skid-bak-*; remove from .skid marker
  for adapter with service_file:
    merge desired + previously_managed into existing JSON (preserving unrelated keys & user servers)
    if !changed: reconcile service marker if needed; continue
    if plan: report "would write"; continue
    copy existing bytes → <file>.skid-bak-<pid>-<ts> (preserving Unix permissions; live file stays intact)
    write merged bytes → <file>.skid-new-<pid>-<ts> (preserving permissions) → atomic rename
    save SKID_HOME/markers/<agent>-services.json
```

- **No derived-dir locks**: every placement mutation is backup-then-atomic-rename;
  interleaved syncs converge (extra backups are harmless); a crash mid-sync is recovered
  by running sync again. Spec-file mutations (`add`/`rm`/`update`/`undo`) take an
  exclusive `fs2` flock on `.skid.lock` next to `skid.toml` because the spec is shared
  read-modify-write state.
- **Staging discipline**: every staging path (placement `*.skid-new-<pid>-<ts>`,
  cache, marker, config) embeds the owning pid; copies are hash-verified before
  rename (a partial tree is never placed); the stale-tmp sweep is dot-anchored to
  skid's own namespace (and prefix-scoped for shared parents like `$HOME`) and only
  sweeps entries whose owning pid is dead (Unix `kill(pid, 0)`; age fallback elsewhere).
- **The cache is derived**: deleting it only costs a refetch. `path:` sources never
  touch the cache; they are always copied fresh from source, which makes drift against
  the source visible to `status` for free.
- `add`/`rm`/`update` = lock spec → edit spec (record pins) → checkpoint → `sync`.
  `--dry-run` (Plan mode) reports every action, including stale-staging sweeps, without
  performing it; `Execute` performs them.

## 6. Commands

```
skid init                # scaffold a spec (agents = [claude-code])
skid add <spec>          # resolve → record pin → checkpoint → sync        (network)
skid rm <name>           # remove from spec → checkpoint → sync
skid update [name]       # re-resolve → show what changed → record → checkpoint → sync  (network)
skid sync                # converge agent dirs and service configs to the spec
skid status              # presence + local compare + backups (no network by default;
                         #   --verify-services opts into a registry check for npx:)
skid undo                # restore the previous spec checkpoint and re-sync
skid generations         # list spec checkpoints (newest first)
```

Global: `--dry-run`, `--verbose`, `--json`, `SKID_HOME`, `SKID_SPEC`.
Exit codes: 0 ok · 1 error · 2 usage · 3 drift (`status`, scriptable).

`status` checks, per agent (no network **unless `--verify-services`** is passed, which
consults npm for pinned `npx:` services; the default stays offline):
- **agent dirs**: missing → `not installed`.
- **content**: placement entry missing → `missing`; else compare `hash_unit(target)`
  against the local reference: the `path:` source, or the cache for git units (no
  cache, or a cache failing the pin+content-hash integrity check → presence-only
  `ok`, note "no local reference"). Differing → `drift`. A corrupt cache is never
  used as the reference (it would false-flag a healthy placement or hide a real one).
- **services**: declaration file missing → `missing`; managed server entry missing or
  semantically different from generated JSON → `missing`/`drift` (unrelated top-level
  keys and unmanaged servers are ignored); stale managed server left after spec edit →
  `drift`; no service-file slot → `not managed`.
- **markers**: corrupt `.skid` or service marker → `drift` (fail-closed; removals
  disabled until deleted and re-synced).
- **spec**: entries without pins → `unrecorded` (run `skid update <name>`).
- **backups**: any `*.skid-bak-*` next to placements or service files surfaced (never
  auto-deleted).
- exit 3 if any row is `missing`/`drift`/`not installed`/`no adapter`/`no placement`/`unrecorded`.

## 7. Errors

`SpecInvalid`, `DuplicatePlacement`, `UnrecordedPin`, `FetchFailed`, `UnsetVar`,
`NoSpec`, `NoSuchEntry`, each with a stable code used by `status` output.

## 8. Testing strategy

- **Unit**: spec parse/validate; service-declaration generation (golden bytes);
  pin recording; path: tree-hash policy; source parsing.
- **Integration** (hermetic: `SKID_HOME` + fake `$HOME`, `file://` git remotes, npm
  PATH shim):
  - loop: `init → add → status` (0) → `rm` → gone.
  - update + undo: `add(v1) → update(v2)` (content changes) → `skid undo` → spec and
    content byte-identical to v1 (restores the prior spec checkpoint and re-syncs).
  - drift: edit a placed file → `status` exits 3 → `sync` restores → `status` 0.
  - idempotency: `sync` twice → second is a no-op; status stays 0.
  - second machine: same spec + git repo → `sync` reproduces; spec unchanged.
  - cache: git unit syncs twice → cache has `<name>.pin`; second sync refetches nothing
    (git invocation counter shim).
  - npm shim: `add npx:…` records the pin and writes the declaration; unset `${VAR}`
    fails sync naming the variable.
  - backups: pre-existing file at a placement → moved to `*.skid-bak-*`, surfaced
    by status; nothing ever deleted without a backup.
- CI: `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test`.

## 9. Milestones

| # | Task | Exit criterion |
|---|---|---|
| 1 | Crate skeleton, CI | green; fmt/clippy enforced |
| 2 | `spec.rs` + `fetch.rs` (types, validation, git/path/npm primitives, hash policy) | fixtures parse; hash policy tests green |
| 3 | `engine.rs`: sync (trees → placements → configs; cache; backups; Plan/Execute) | round-trip + idempotency + backup + dry-run-plan tests green |
| 4 | `status.rs` + CLI wiring (eight commands, exit codes, `--json`) | drift/undone tests green; every command exercised |
| 5 | Integration suite + docs | §8 suite green; docs match implementation |

No further phases are planned. More agents and kinds are table rows, added only when
observed.

## 10. Risks

| Risk | Mitigation |
|---|---|
| Agents change layouts (fast-moving targets) | placement facts are data + golden tests; `status` detects drift; one file to edit |
| sync overwrites user work in derived dirs | backup-before-replace is universal; backups surfaced by `status`; the spec is the contract |
| Cache staleness or corruption | `<name>.pin` (pin) + `<name>.content` (hash) checks; a corrupt-but-pin-matching cache is refetched, not propagated (same integrity model as `path:`); cache stays derived and deletable |
| `git`/`npm` CLI missing | documented requirements; surfaced by `status` |
| Scope creep toward "real" package management | spec.md §1 commitments table enforced in review; no feature without an observation; no feature for one class of user |
