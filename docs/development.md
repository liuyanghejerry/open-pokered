# Development guide

Build, debug, testing, and tooling procedures for open-pokered. Repository
policies and architectural constraints live in [AGENTS.md](../AGENTS.md).
Paths and commands below are relative to the repository root unless noted.

- [Workspace and assets](#workspace-location)
- [Build, tests, and benchmarks](#common-commands)
- [Debug CLI and TCP protocol](#debug-cli)
- [Agent experiments](#agent-experiments)
- [Editor and data tools](#tooling-outside-cargo)
- [Visual PR evidence](#visual-pr-evidence)

## Workspace location

The main Cargo workspace root is the **repo root**. Run its `cargo` commands from there.
**Exception:** `crates/pokered-gba` is a standalone workspace with its own
configuration and lockfile; run GBA commands from that directory (see [build commands](#common-commands)):

```bash
cd /path/to/open-pokered
```

The repo layout:

```
Cargo.toml                 # Workspace root (members: pokered crates + scene_apply bin)
crates/
├── pokered-platform/      # Shared hosted/bare-metal synchronization and hash contracts
├── pokered-gba/           # Standalone no_std GBA host (excluded from root workspace)
├── pokered-data/          # All static data; maps/<MapName>/ holds map.json, map.blk,
│                          #   script.scene (+ script_config.json), ui_layouts/*.gui
├── pokered-core/          # Pure game logic, NO I/O (battle/, overworld/, events/,
│                          #   items/, pokemon/, save/, link/, slots/, screen state
│                          #   machines: title, oak_speech, main_menu, naming_screen…)
├── pokered-renderer/      # 160×144 framebuffer rendering, battle anims, fonts
├── pokered-ui/            # UI engine + menus (pluggable Painter backends)
├── pokered-audio/         # Game Boy APU emulation (4 channels), sequencer, SFX
├── pokered-app/           # ★ Shared PokemonGame runtime + native binary/debug CLI
├── pokered-tui/           # Terminal host adapter over pokered-app::PokemonGame
├── pokered-ui-preview/    # WASM shim for pokered-editor WYSIWYG layout preview
├── pokered-layout-preview/# WASM layout preview for the editor (mock data + custom:hp_bar + DSL compile bridge)
├── pokered-web/           # Full game for WASM/browser (wgpu/pixels)
├── pokered-runner-web/    # Headless WASM bridge for the editor's Play activity
├── pokered-debug-server/  # TCP debug server (JSON-line protocol); `debug-server` feature
├── pokered-agent/         # AI-agent observation layer: AgentMode classifier, typed
│                          #   AgentSnapshot, nearby-entity aggregation, ObservationProfile
├── pokered-mobile/        # Shared Android/iOS/HarmonyOS ABI adapter (iOS Xcode shell lives in ios/)
└── scene_apply/           # Story-translation helper: .scene → script_config.json
tools/pokered-editor/      # Pokémon-specific Vue/Vite editor suite + Electron shell
scripts/                   # Python data-extraction/verification helpers + fetch-gfx.sh
docs/                      # Development/platform guides, design references, audits, regression evidence
```

The game's graphics live at `gfx/` (PNG/2bpp asset dumps from the original game, consumed by conversion tools, embedded at build time, and loaded at runtime). This directory is **not committed** — it is a byte-for-byte copy of [`pret/pokered`](https://github.com/pret/pokered)'s `gfx/` tree, fetched on demand and gitignored. **Run `scripts/fetch-gfx.sh` once after cloning** — it is required before *any* build, because `pokered-data` embeds `gfx/blocksets/*.bst` via `include_bytes!` (a missing `gfx/` fails compilation, not just wasm/android/ios packaging). See `docs/gfx-assets.md`.

## Common commands

```bash
# Build / run the game (native / terminal)
cargo run --release --bin pokered-app          # release recommended; debug is much slower
cargo run --release -p pokered-tui             # terminal frontend (--save/--lang/--skip-intro/--warp/--no-audio)

# Tests
cargo test                                      # whole workspace
cargo test -p pokered-core                      # one crate
cargo test test_damage_calculation              # one test by name
cargo test -- --nocapture                       # show println! output
# NOTE: a workspace-wide run unifies cargo features and can fail feature-gated
# suites that pass per-crate — re-run `cargo test -p <crate>` before assuming
# a real failure.

# Benchmarks (Criterion)
cargo bench -p pokered-core

# WASM (wasm-bindgen + Vite host page; see crates/pokered-web/README.md)
rustup target add wasm32-unknown-unknown        # once
cargo install wasm-bindgen-cli --version <wasm-bindgen version in Cargo.lock> --locked  # once
crates/pokered-web/dev.sh                       # debug build + Vite dev server on :8080
crates/pokered-web/build-web.sh release         # deployable site → crates/pokered-web/frontend/dist/
```

```bash
# GBA (Game Boy Advance, thumbv4t-none-eabi)
# One-time setup: pinned nightly + rust-src (build-std), agb-gbafix, mGBA.
rustup toolchain install nightly-2025-12-07 --component rust-src
cargo install agb-gbafix
# gfx/ must be fetched (as for every build) before the GBA build: the ROM
# embeds pre-converted 2bpp tile data generated by pokered-renderer's build.rs.
cd crates/pokered-gba
./build.sh            # cargo +nightly build --release + agb-gbafix -> .gba
./build.sh run        # launch the ROM in mGBA (SDL)
./build.sh logs       # run ~10s in mGBA capturing the agb::println channel
# The GBA build consumes the dotzuki Git revision pinned in
# crates/pokered-gba/Cargo.toml. Only the no_std-patched ron crate remains
# vendored under vendor/ron through that manifest's [patch.crates-io].
# Automated playtest input: --features autopilot (frame-scripted buttons).
```

### Script loading

 `pokered-data`'s `build.rs` compiles every `script.scene` at build time and embeds the serialized AST (plus the JS and each `script_config.json`) (`pokered_data::embedded_scenes`); `OverworldScreen` registers those tables by default, so all frontends (native, TUI, wasm) work with no flags. Passing `--scripts-dir <maps dir>` switches to disk loading with hot reload for dev.

### Regression workflows

Use [playthrough-regression](../.agents/skills/playthrough-regression/SKILL.md) for milestone playthrough (m01–m49 NEW GAME through first clear and saved CONTINUE, plus post-game legendaries m50–m52) as an end-to-end engine regression test: scoping by surface, failure triage, checkpoint/resume semantics. Also covers `scripts/scenarios.py` — seeded and thematic subsystem tests (`s01–s11` battle/items/save/menus, `s12` post-game legendaries, `s13–s16` optional side-quests in `scripts/sidequests.py`, and `s17–s23` thematic + visual-diff regressions in `scripts/thematic_regressions.py` + `scripts/visual_check.py`) — their BDD form, `scripts/bdd.py` + `scripts/features/*.feature` (stdlib Gherkin runner, en/zh-CN keywords), and `scripts/save_builder.py` — offline construction of bootable snapshot JSONs (party/PC boxes/PC items/HoF teams/money/coins/flags/badges/dex/position, plus a `--preset champion` finished-first-playthrough state). CI runs the fast black-box BDD & thematic suites plus Rust `RenderSession` incremental-vs-full visual cache tests (`crates/pokered-app/tests/visual_verify_*.rs`) in `.github/workflows/main.yml`.

## Debug CLI

`pokered-app` is also a headless test/debug harness. This is the fastest way to reach a specific game state without playing through it:

```bash
# Skip intro and warp straight to a map (PascalCase map names, optional x,y)
cargo run --release --bin pokered-app -- run --skip-intro --warp CeruleanCity,14,8

# Load a save (.sav) or JSON snapshot
cargo run --release --bin pokered-app -- run --save pokered.sav --warp PalletTown,10,14
cargo run --release --bin pokered-app -- run --snapshot snapshot.json --skip-intro

# Export .sav to JSON (both commands below do this; no JSON-to-.sav CLI)
cargo run --release --bin pokered-app -- export-snapshot --input pokered.sav -o snapshot.json
cargo run --release --bin pokered-app -- import-snapshot --input pokered.sav

# Headless capture / inspection (no window)
cargo run --release --bin pokered-app -- screenshot --screen battle -o out.png -f 10
cargo run --release --bin pokered-app -- screenshot-all -o screenshots/
cargo run --release --bin pokered-app -- dump-state --screen overworld -f 30   # JSON to stdout
cargo run --release --bin pokered-app -- battle --config sample_battle.json -s result.png

# Per-module debug logging (writes pokered-debug.log)
cargo run --release --bin pokered-app -- --debug-modules save,overworld,battle run
# modules: save overworld battle menu audio warp event render all

# TCP debug server (requires the `debug-server` feature)
cargo run --release --bin pokered-app --features debug-server -- run --debug-port 9000

# Headless mode (no window): for CI + scripted driving. Combine with the
# debug server; the `step_frames` command gives synchronous, deterministic
# frame control (unlike `run_frames`, which only schedules on the real-time loop).
cargo run --release --bin pokered-app --features debug-server -- run --headless --debug-port 9000 --skip-intro --warp PalletTown,10,5

# Determinism: pin both RNG streams from boot with --seed, then
# fork/replay frames exactly via save_state/restore_state slots.
cargo run --release --bin pokered-app --features debug-server -- run --headless --debug-port 9000 --skip-intro --seed 42
```

Screen targets for `screenshot` / `dump-state --screen`: `gamefreak-splash
copyright title main-menu oak overworld battle start-menu options save town-map
slots elevator filter-bag diploma pokedex trainer-card pc naming hof credits
safari-start`.

### TCP protocol and state inspection

Debug-server protocol (JSON-line over TCP): `get_state`, `get_position`,
`get_party`, `get_bag`, `get_flags`, `get_npcs`, `get_map`, `warp`, `press`,
`press_sequence`, `press_timeline`, `run_frames`, `step_frames`,
`wait_until`, `skip_dialogue`, `capture_frame`, `save`, `export_fixture`,
`set_flag`, `give_item`, `give_pokemon`, `start_wild_battle`,
`get_agent_state`, `get_nearby`, `move_to`, `interact`, `interact_with`,
`get_world_graph`, `find_world_route`, `travel_to`, `get_script_semantics`,
`set_seed`, `save_state`, `restore_state`. The generic commands come from the
engine's `dotzuki_app::debug_server`; the game-specific ones are documented on
`GameDebugCommand` in `crates/pokered-debug-server/src/protocol.rs`.
`get_state` also reports
`active_script_effect`, `script_awaiting_battle`, `player_movement_state`,
`dialogue`, and battle phase/message. `get_agent_state` (optional `level`
1-4 or `profile`) returns the typed `pokered-agent` semantic snapshot
(mode/map/position/party/bag/badges/dialogue/battle/nearby);
`get_nearby` (optional `radius`, default 10 step units) returns the
distance-sorted nearby entities. `move_to {x, y}` is a closed-loop walk
(BFS over the game's own collision, one verified tile at a time) that
reports `reached`/`blocked`/`interrupted`/`entered_battle`/
`entered_dialogue`/`map_changed`; `interact` / `interact_with {id}`
(face + A on an adjacent entity or a `get_nearby` id) report
`dialogue`/`battle`/`nothing`/`blocked`/`not_found`/….
`get_world_graph` (optional `maps` filter) exposes the geographic
world graph (connections + warps, LAST_MAP candidates resolved);
`find_world_route {from, to}` returns the map-level legs;
`travel_to {map}` executes the route end-to-end (tile-level routing with
warp transit, wild battles auto-run, trainer battles auto-fought) and
reports `reached`/`blocked`/`entered_battle`/`interrupted`/
`map_mismatch`/`blackout`/`invalid_target`. `get_script_semantics {map?}`
returns the static scene semantics (per-storyline flag/item/battle/
warp `reads`/`effects`; coverage summary when unscoped) — the generated
event graph lives at `crates/pokered-data/story/graph.json` and the full
payload at `target/agent/world_semantics.json`, both refreshed via
`cargo run -p pokered-agent --bin gen_event_graph`. `set_seed {seed}`
pins both RNG streams (runtime form of `--seed`);
`save_state {slot}` / `restore_state {slot}` capture and restore the
full frame-level runtime (save data + screen + overworld/battle
internals + RNG state) with a content hash for identity assertions —
overworld/battle screens only; menus and mid-movie takeovers error
cleanly. A minimal Python client lives at `scripts/debug_drive.py`.

## Agent experiments

The experiment adapter builds on it at `scripts/openpokered/` — typed
client, Gym-style env, task specs (`tasks/*.json`), run metrics
(`target/agent/runs/*.jsonl`), skill actions, and a rule-based oracle
planner. Run a task with `python3 scripts/openpokered/run_task.py
<task.json|all>` (needs a `--features debug-server` binary); unit tests:
`python3 -m unittest scripts.test_openpokered`.
RQ1 calibration (`calibrate_rq1.py`) runs the tier matrix — T3 oracle,
T2 `LocalExplorer`, T1 `ButtonRandomWalk` (`policies.py`) — over task ×
seed into `target/agent/runs/rq1/` with a SUMMARY.md pivot; unit tests:
`python3 -m unittest scripts.test_openpokered_rq1`. Experiment runs pass
`--speed 0` (driven-only headless: game frames advance ONLY inside
synchronous debug commands — wall-clock-insensitive frame determinism
and ~10x lower command latency; `--speed N≥1` merely divides the
16.7ms idle sleep).
World variants for generalization experiments (RQ3) are PURE
DATA: `variants.py` copies `crates/pokered-data/maps/` and applies seeded
mutations (encounter-table permutation, level-capped trainer re-rolls,
wandering-NPC/item-ball relocation, bidirectionally-consistent door-warp
shuffles) with a `variant.json` manifest; a spawned game loads a variant
via `POKERED_MAPS_DIR` + `--scripts-dir` (the desktop build reads map
data/scenes from the filesystem; `run_task.py --maps-dir` threads it
through). `validate_variant.py` proves completability: static checks over
a graph/walkability dump of the variant (`cargo run -p pokered-agent
--bin dump_world_data` — key routes BFS, warp-pair integrity, no orphan
towns, item grabbability) plus in-game smoke runs of the reach tasks.
Generate/validate: `python3 scripts/openpokered/variants.py <profile>
--seed N` then `python3 scripts/openpokered/validate_variant.py
target/agent/variants/<name>`; unit tests: `python3 -m unittest
scripts.test_openpokered_variants`.
TypeSafe semantic judgments (`scripts/openpokered/typesafe.py` +
`semantics.py`) add an opt-in layer for the two places that need meaning
rather than a lookup: goal→entity targeting in `LocalExplorer`
(`judge=SemanticJudge.from_env()`, off by default so RQ1 baselines are
untouched) and semantic dialogue steps in `bdd_steps.py`
(`python3 scripts/bdd.py --dir scripts/features_semantic`; needs a key in
`.env`). Unit tests: `python3 -m unittest scripts.test_openpokered_typesafe`;
live probe: `python3 scripts/openpokered/typesafe_probe.py --compare-dialogue`.
The same layer backs a judgment-driven policy, `judgment_agent.py` (T2J):
`python3 scripts/openpokered/run_judgment.py all --compare` runs every
task spec with it plus the `LocalExplorer` and `Oracle` references.
Ablation switches on the same runner: `--no-place-facts`, `--thin-state`,
`--act-margin`. `--explore` drops the task goal entirely and lets the
judgment pick which story objective to pursue (from
`crates/pokered-data/story/objectives.json`, filtered to unset flags). **The judgment is stochastic** — identical requests differ
by ~3 probability points, which flips near-tie decisions, so compare
policies with `--runs N` rather than a single run. Unit tests:
`python3 -m unittest scripts.test_openpokered_judgment`.
See `docs/typesafe-semantics.md`.

### Autonomous story exploration

Autonomous two-layer story exploration: build with
`cargo build --bin pokered-app --features debug-server`, then run
`python3 scripts/openpokered/run_autonomous.py --until become-champion --max-calls 4000 --max-actions 4000 --wall-budget 10800`.
Jev selects strategic subgoals and concrete actions separately; the default
pins `jev-1.13.0`. The runner starts a real NEW GAME, isolates its executable
and saves, and reuses generic skills without calling milestone handlers or
following the old playthrough route. Completion requires the Hall of Fame,
credits, ending autosave, and an independent-process CONTINUE. `--checkpoint`
saves a development checkpoint after verification; `--resume` is development
evidence only. The 2026-09-20 seed-42 run completed in 82 minutes 6 seconds;
see `docs/jev-autonomous-progress.md` for its audit and remaining limitations.
The earlier `run_story.py` supports independent `--strategy jev|code` and
`--action jev|code` ablations from a fresh overworld; its explicit `--assisted`
option seeds a level-100 Charizard and is not evidence of a fresh playthrough.
Tests: `PYTHONPATH=scripts python3 -m unittest test_openpokered_autonomous test_openpokered_story test_openpokered_judgment test_playthrough_navigation test_openpokered_typesafe test_openpokered_planner`.

## Tooling outside Cargo

- `tools/pokered-editor/` — Pokémon-specific Vue 3/Vite editor suite (`pnpm install && pnpm dev`, http://localhost:5173): map editor, save editor, trainer/Pokémon/move data editors, UI layout editor (WASM-backed WYSIWYG preview, understands `.gui` DSL), map script editor, pixel editor. Also includes an **AI assistant** (chat with read/propose tools, reviewable change proposals, scene/gui/data generation, AI sprite generation) with **loadable task skills** — playbooks under `tools/pokered-editor/skills/` (new map / new trainer / new Pokémon / save construction) that the agent pulls via its `read_skill` tool; drop a `<projectRoot>/skills/` dir in to add project-local ones — and an **Electron shell** (`pnpm electron:dev`, `pnpm electron:pack`).
  - The layout-preview WASM bridge is the in-repo `crates/pokered-layout-preview` crate, built by `pnpm build:wasm` (wasm-pack → `crates/pokered-layout-preview/pkg`).
  - **Game publish** (static hosting): the "🚀 Publish game" action (static-mode banner) assembles one self-contained playable HTML — the deploy-bundled runner wasm + the local edit set (IndexedDB deltas) replayed at boot — no `/api` backend or CLI involved (`src/publish/`, adapted from the engine's `dotzuki export --web`; binary `gfx/` deltas are skipped, same limitation as the playtest).
  - **Game publish** (backend hosting, dev/Electron): the same action goes through `POST /api/publish` (`server/publishRoute.ts`) — the server collects the FULL replayable data set from `crates/pokered-data` into `data.json`, copies the prebuilt runner pkg, writes the multi-file web export to `<repo>/dist/publish` and serves it at `/published/` for instant play; the directory is plain static hosting (zip/rehost friendly) and always matches the edited repo even if the runner wasm predates the edits.
- `tools/asm2music.py` / `tools/asm2sfx.py` — convert pokered `audio/music|sfx/*.asm` to Rust byte tables.
- `tools/dsl_migration/` — historical scripts that converted legacy `script.js` map scripts to `.scene` DSL.
- `scripts/verify_battle_anim_data.py` / `verify_move_sfx_data.py` / `verify_cry_data.py` — byte-exact auditors that diff the battle-animation tables, the move SFX table, and the cry table against a local pret/pokered disassembly checkout (path is a CLI arg). Run them after touching any of these data files; all must report 0 diffs.

## Visual PR evidence

Every PR that changes on-screen output must attach **before/after comparison
screenshots** to the PR description. This applies to all contributors, human
or agent. A change counts as visual if a player would see anything different
in a frame.

**In scope** — screenshots required:

- Menu, dialogue, textbox, and HUD layout (including `.gui` layout changes)
- Fonts, glyphs, and text rendering; tile/GFX assets
- Palettes, colors, fades, and flashes
- Battle and overworld rendering, animations, transitions
- Any renderer/frontend code whose behavior shows up on screen

**Out of scope** — no screenshots needed: pure game logic (damage calc, AI,
scripting, save format), tooling, docs, tests, audio.

**How to capture:**

1. Capture the "before" frame from the base branch (`master`); use a separate
   worktree when the current checkout has unrelated work.
2. Capture the **same screen and frame** from the PR branch as "after",
   so the diff is attributable to the PR alone.
3. Prefer the headless screenshot CLI (no window, deterministic):
   ```bash
   cargo run --release --bin pokered-app -- screenshot --screen battle -o before.png -f 10
   cargo run --release --bin pokered-app -- screenshot-all -o shots/
   ```
   Screen targets are listed under [Debug CLI](#debug-cli)
   (`overworld`, `battle`, `start-menu`, `town-map`, `pokedex`, `hof`, …).
   For saved or input-dependent states, use `run --save/--snapshot/--warp
   --screenshot <png>` (renders the startup state and exits), or drive with the
   debug server (`run --headless --debug-port` + `press_sequence` /
   `step_frames`, then `capture_frame`; see
   [pokered-debug](../.agents/skills/pokered-debug/SKILL.md)).
4. Commit the captures under `docs/screenshots/` (existing convention) and
   embed both images in the PR body, labeled `前` / `后` (before / after).
   For regression fixes, the "before" shot doubles as the bug evidence.
5. **Embed the images with absolute raw URLs — never relative paths.**
   GitHub does **not** resolve relative image paths in a PR body against the
   PR branch: while the PNG only exists on the PR (not yet on `master`),
   `![前](docs/screenshots/x.png)` renders as a broken image in the PR
   conversation. Reference the raw URL pinned to your branch instead:

   ```markdown
   ![前](https://raw.githubusercontent.com/liuyanghejerry/open-pokered/<branch>/docs/screenshots/x-before.png)
   ```

   When drafting the body with `gh pr create --body`, rewrite the paths
   mechanically before submitting (and re-check after any `gh pr edit`):

   ```bash
   BRANCH=$(git branch --show-current)
   perl -pe "s{\]\(docs/screenshots/}{](https://raw.githubusercontent.com/liuyanghejerry/open-pokered/$BRANCH/docs/screenshots/}g" body.draft.md > body.md
   gh pr create --body-file body.md
   ```

   Branch-pinned links are the review-time source of truth; the merged
   copies under `docs/screenshots/` on `master` remain the long-term
   archive even if the branch (and its pinned URLs) is later deleted.

If a changed surface genuinely cannot be captured headless, say so explicitly
in the PR description instead of skipping the rule silently.
