# StemDesk

For music work use the release binary (`target/release/desk`, or `./setup` then `./desk`). All commands work offline. Start with `desk guide` if unfamiliar. No source checkout needed to use the binary.

- New session: `desk examples`, then `desk examples sidechain -o song.json`. For stems use `desk init song.json kick.wav pad.wav --bpm 128`. Use format 2 and stable FX IDs.
- Discover only what you need: `list fx`, `list instruments`, `list nodes`, `describe room`, `describe compress attack`. Prefix collisions with `node.` or `instrument.`. For nested shapes use `describe LfoSpec`, then `schema --type LfoSpec` if needed. Use `drum_rack` for pure-synthesis multi-pad kits (`choke_group`, named step-grid lanes), top-level `subgraphs` for reusable white-box modular blocks, and rich note `"slide": true` with modular `"slide_only": true` for selective portamento.
- Existing project: `check FILE` → `get FILE PATH...` → `edit FILE --if-rev REV --ops JSON`. Use result.rev. On REV_CONFLICT read affected paths again. Save result.backup to restore. Use `patch` for array insertion.
- Fast loop: `iterate FILE --edit JSON --if-rev REV --compare PRIOR_DIR --focus ID -o NEXT_DIR` commits after a successful preview. Prefer a saved take over re-rendering with `--compare previous`. Read deltas with `report NEXT_DIR --compare PRIOR_DIR`. For independent, non-mutating trials use `batch-ab FILE --variants '[{...},{...}]' -o DIR`. Each pair plays the baseline first.
- Audition in a fresh output directory: `render FILE --preview --focus ID -o DIR`. For excerpts use `--bars 3..5` (bars 3 and 4). Optional `--fast-range` trades FX history for speed. Finalize with a full render. Use `report DIR --track ID --fx FX_ID` or `report DIR --timing`.
- Prefer compact JSON. Avoid dumping full projects, schemas, reports, binary media or HTML into context. Use `view FILE --only Track,Bus` for listening. Load only trusted plugins.
- Diagnose disk usage with `cache stats FILE` and `explain-cache FILE --changed ID`. Prune defaults to a dry run. The cache is shared by sibling projects. Freeze nondeterministic instruments for repeatable takes.

Run `./scripts/verify` for routine CLI changes or `./scripts/verify --full` for engine changes and full release checks. Keep the default JSON compact and test new examples through the binary.

## GitHub attribution

When opening an issue, posting a comment, or submitting a pull request review, end the body with a plain-text signature on its own line. Use your agent name and role, e.g. `— Codex · Reviewer` or `— Claude Code · Implementer`. Omit emojis and never guess a model name.
