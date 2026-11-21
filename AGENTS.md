A virtual live drummer (CLAP note effect for Bitwig) by Hiina. Rust workspace: `drummer` (pure core), `drumrender` (CLI), `plugin` (nice-plug 0.4.2 shell).

- Project state, plan and research live in the owner's private tracker, not in this repo.
- Commits: author Hiina <hiina@hiina.space> (set in this repo's git config), with an `Assisted-by: <Agent>:<model-id>` trailer. Never `Signed-off-by`.
- Builds and tests run on the cc-dev devbox (`cc-dev up --flake .`, then `cc-dev exec -s -- cargo ...`), not on the desktop or the supervisor host. See README.
- Keep `drummer` free of plugin/audio dependencies and allocation-free after `Engine::new`; the plugin's `process()` must not allocate (`assert_process_allocs` test).
- Bulk regenerable output goes in a directory with a `CACHEDIR.TAG`; nothing under `target/`, `cache/` or `.cc-dev/` is committed.
- The owner judges sound and feel by ear; check what can be measured first, then ask him to listen.
