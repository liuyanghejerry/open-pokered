# GBA performance investigation

Measured on the release ROM in mGBA with GBA timer 2 at CPU/64. One timer
tick is about 3.815 µs and one video frame is exactly 4,389 ticks. Enable the
instrumentation with:

```bash
cd crates/pokered-gba
cargo +nightly-2025-12-07 build --release --features profiling
agb-gbafix target/thumbv4t-none-eabi/release/pokered-gba
mgba -1 -C logToStdout=1 -C logLevel.gba.debug=127 \
  target/thumbv4t-none-eabi/release/pokered-gba.gba
```

## CI regression baseline

Pull requests that affect the GBA build run `perf-benchmark`, which replays seven
deterministic windows through the production update/render paths:

- intro/title animation;
- Oak dialogue;
- stable Overworld frame reuse;
- Overworld movement/redraw;
- wild-Battle entry through the HUD;
- trainer-Battle entry;
- a populated Pokédex entry.

Each window reports Timer 2 cycle counts for game update, software drawing, and
Mode 4 presentation. The stable Overworld window gates update time only because
zero redraws is the intended result; all visual windows must contain at least
one render. The checked-in
[`perf-baseline.json`](../crates/pokered-gba/perf-baseline.json) is the
reviewed baseline. CI fails if any gated metric regresses by more than 15% (or
25 timer ticks for small metrics), and uploads the candidate JSON, emulator
log, and benchmark ROM as an artifact. The log and ROM are retained even when
the emulator crashes or the benchmark times out.

Both the release-ROM workflow and benchmark use `nightly-2025-12-07`.
Thumbv4t code generation is therefore part of the reviewed baseline instead of
silently changing whenever a new nightly is published. Upgrade the pinned
nightly only in a PR that runs the full mGBA suite and reviews the new metrics.

To refresh the baseline deliberately after a reviewed performance-affecting
change, build with `--features perf-benchmark`, fix the ELF with `agb-gbafix`,
then run `scripts/gba_performance.py record` against the `.gba` file. Commit
the resulting JSON in the same PR and explain the expected regression or
improvement; do not update it merely to bypass the gate.

## Architecture follow-up (2026-09-12)

The sections below preserve the early investigation's measurements. They are
historical, not a claim that the current moving Overworld still runs at 20 FPS.
PR #77 contains the subsequent incremental-rendering A/B measurements.

This follow-up retains those optimizations while restoring shared contracts:

| Concern | Shared source / owner | Retained optimization |
| --- | --- | --- |
| Battle hook topology | All targets install hooks from the same compiled RON definitions, including ordering and event routing | Equal complete hook slices share one allocation; no GBA-only subscription list |
| Hot menu layouts | `battle_main.gui`, `battle_safari.gui`, `options.gui`, `save.gui` feed both editor JSON and build-generated static layouts | No JSON parsing or layout-tree allocation in the static draw path; bindings may still format dynamic strings |
| Frame reuse and damage | `pokered-app::render::RenderSession` owns visual keys, caches and redraw decisions | GBA consumes `Reuse` / `Full` / `Damage` and retains MMIO, DMA and page presentation |
| Framebuffer representation | Dotzuki's explicit packed/linear types have the same contracts on every target | The GBA adapter selects word-aligned linear indices; packed remains the default |
| Map metadata lifetime | The build-generated map table owns canonical names and embedded payloads; `MapJsonHandle` retains borrowed hosted data or shared embedded data | Four-entry recent-map cache; embedded queries borrow the table name and block bytes from ROM instead of formatting a new `String`; evicted maps are released after the last live handle |
| Runtime data overrides | Editor injection APIs exclusively own lazy override-table creation; ordinary readers only inspect an already-installed table | Baseline game reads neither initialize global override state nor take a lock when no editor override exists |
| Boot/save state | `Game::new_with_options` constructs one `GameState` from the loaded `SaveData` and `SaveFileSummary` | Normal boot preserves the CONTINUE source of truth instead of shadowing it with a second empty state |
| Platform synchronization | `pokered-platform` owns the hosted/bare-metal synchronization contract | Four game crates share one implementation; recursive bare-metal locks/initializers fail instead of creating mutable aliases |
| Native script command parsing | Dotzuki's native-AST `core_host` owns the generic async `game.*` catalog, argument validation and `ScriptCommand` construction | Pokered's host keeps only stateful queries/RNG and Pokémon-specific extensions; no second engine protocol table in the game |
| Script capability contract | Dotzuki walks structured scene ASTs; `pokered-data` owns the Pokémon-specific capability catalog | Every scene is validated during the data build, and tests require both Boa registration and the native GBA host to cover that catalog |

The static GUI compiler is generic dotzuki functionality, not a Pokemon-specific
layout table. It lowers the normal GUI compiler output (after component expansion),
and rejects unsupported properties or expressions at build time. Static and
dynamic rendering share text/cursor primitives and menu bindings. Battle, Safari
and save cursor positions/glyphs are read from the generated layout as well.

The follow-up commit also moved every English/Chinese Options cursor coordinate
into `options.gui`. Runtime bindings now expose only semantic state (active row,
language and selected value), and both full rendering and incremental cursor
updates resolve position and glyph from the generated layout. The UI crate owns
the cursor damage footprint for all four compiled menus; `RenderSession` only
converts that frontend-neutral rectangle to its presentation type.

Validation:

- Core: 2,572 unit tests passed after merging master `4bb79d9`. UI: all 8 tests
  passed, including static/dynamic
  parity for the four menus, both languages and all enumerated states.
- App: 95 unit tests passed, including loaded-save constructor coverage,
  incremental options rendering versus a full
  draw, changed-pixel damage coverage, reuse and black-screen invalidation.
- Dotzuki renderer: 474 default-feature unit tests passed. Packed/linear storage
  is checked pixel-for-pixel across odd dimensions, fills, overlapping copies,
  scrolling, clipped/flipped/transparent blits; direct binding semantics are
  checked against the dynamic context. Static compiler rejection/source tests pass.
- Embedded metadata test visits every generated map, checks the four-entry bound,
  and proves an evicted live handle remains valid and is freed after release.
- Native app, TUI and web-crate checks and the production GBA release build pass
  with the pinned remote dependency and no local patch configuration (the web
  check is not a wasm-target test).
- Dotzuki's native dispatcher, capability validator and `return` control-flow
  semantics pass all 295 DSL crate unit tests. Pokered data passes 251 native
  and 260 Boa-feature tests; both script backends are checked against the same
  Pokémon-specific capability catalog.
- Fresh-start playthrough m01–m49 passes from NEW GAME through the Champion,
  Hall of Fame and credits. The game writes a 32,768-byte SRAM save; a separate
  normally booted process selects CONTINUE and restores PalletTown `(5,6)`, all
  eight badges and one Hall of Fame team. The focused
  `s07-save-roundtrip` scenario also passes; the complete seeded scenario suite
  passes 11/11 and the Gherkin BDD suite passes 15/15. This validation exposed
  and fixed a duplicate constructor state that discarded the loaded save summary.
- Post-merge platform checks pass against one pinned dotzuki revision: app 95/95,
  mobile runtime 2/2, TUI compile, navigation 22/22, embedded data 253/253,
  native data 251/251 and Boa data 260/260. The GBA release build with
  `autopilot,profiling` also passes `agb-gbafix`.
- The full run exposed three driver recovery gaps rather than game-runtime
  failures: long held movement could drift after a battle handoff, Route 10
  recovery ended before the lower trainers, and precomputed Strength batches
  assumed every push completed. The driver now re-observes movement at most
  every three tiles, keeps the entire Rock Tunnel-to-Lavender leg in its
  recovery loop, and replans from live boulder state after every push.
- Release GBA autopilot/profiling ROM runs through 159,396 simulated frames without
  panic, allocation failure or invalid-address crash. This exercises boot, Oak,
  scripted bedroom movement and then a long idle period, not 159k frames of broad
  gameplay. Idle still reports zero draw/present work at hardware cadence.
- The shared-dispatcher integration was additionally soaked through 99,456
  simulated frames without a capability error, panic or invalid-address jump.
- Representative movement draw windows remain around 1.8k–2.1k ticks in both the
  `383c82c` baseline and this follow-up. Profiling mark 3 now includes damage-list
  assembly, and window phases/render counts differ; these are smoke measurements,
  not a controlled percentage improvement or proof of no regression in every scene.

Visual comparisons under `docs/screenshots/gba-architecture-*` use master
`bb6df8b` as before and the refactor as after, at screenshot frame 10. Options EN
and save ZH PNGs are byte-identical. The battle target is a transition frame;
its difference from master already exists at `383c82c`, whose PNG is byte-identical
to the refactor's battle image. It is not a battle action-menu screenshot.

The resource catalog is now target-independent: asset categories, canonical path
parsing, Pokémon sprite dimensions and the typed named-loader API have one source
of truth. A small compile-time macro emits that API for both resource managers;
only the filesystem/PNG provider and the preconverted ROM registry/cache remain
platform-specific. Script representation APIs are also feature-gated now: native
builds expose scene-AST loading, while Boa builds expose raw-JavaScript loading;
unsupported engine/custom commands produce an observable error effect instead of
silently succeeding as `Void`. Incremental-menu damage footprints now live beside
their UI/renderer implementations (including Town Map's layered regions), while
`RenderSession` only chooses between reuse, full redraw and those declared regions.
Pokémon-specific script extensions now cross the engine boundary through one typed
`PokemonScriptCommand` catalog: Boa and native producers construct typed values,
the bridge decodes and validates the same schema, and malformed payloads become
observable capability errors. Generic async commands are now parsed by dotzuki's
shared no_std native-host dispatcher. Its exported static command catalog can also
be consumed by build-time capability validation; pokered no longer copies movement,
audio, object, shop or scene command schemas into its native host. The build now
walks every structured scene AST and rejects undeclared `game.*` calls with source
locations. Introducing that check exposed and fixed two dormant semantic gaps:
bare `return` had been compiled as a host call, and a structured Viridian City
command incorrectly used the raw-JS-style `game.` prefix. The same contract audit
also exposed the native backend's missing `getGameVersion` query, which is now
implemented and guarded by catalog-coverage tests for both native and Boa engines.
The cursor erasure fast paths still assume the current arrow's 8×9 ink footprint
and plain background; this is now an explicit UI-owned damage contract, but it
is not inferred from glyph metrics. Changing those authored shapes requires
updating that contract and its parity coverage. `RenderSession` is desktop-testable but desktop presentation
does not yet opt into it, and the deferred-transition protocol remains separate.
Embedded map lookup now resolves names from the same generated `MAP_TABLE` that
owns the map payloads, removing a per-query enum-debug formatting allocation
without introducing a second ID/name table. Read-only override probes likewise
use `OnceLock::get`; only editor writes initialize their corresponding tables.
The full-playthrough driver now rechecks failed plans against live state, waits
for temporary destination occupancy, and retries interrupted directional warps.
Shared Pokémon Tower recovery removes a duplicated floor sequence while keeping
all recovery as ordinary player input.

## Historical findings

The original startup frame averaged 29,500 ticks (about 112.5 ms, or 8.9
FPS). Game update took only 13 ticks; almost all time was spent redrawing the
software framebuffer and converting/copying it to Mode 3 VRAM:

| Stage | Original | Optimized representative frame |
| --- | ---: | ---: |
| Game update | 0.05 ms | 0.05 ms at boot; about 5.4 ms per Overworld step |
| Software draw | 76.7 ms | 11–15k ticks for a changed Title/Oak frame; 26–28 ms moving Overworld |
| Present | 35.4 ms | 3.1–3.2 ms |
| Changed Overworld outer loop | not reachable (allocation failure) | 50.1 ms / about 20 FPS |
| Unchanged ordinary Overworld | not reachable (allocation failure) | 4,351 ticks / about 59.7 Hz |

The old presenter also decoded the planar 2bpp framebuffer as four adjacent
chunky pixels. Besides being slow, that produced repeated/garbled glyphs in
the actual GBA output. The replacement uses Mode 4 palette indices and two
pages, with the completed page flipped at VBlank.

## Changes made

- Added opt-in hardware-timer profiling. The normal ROM no longer writes a
  framebuffer snapshot to SRAM every 60 frames; `framebuffer-dump` retains
  that diagnostic when explicitly requested.
- Added an exact O(1) path for the standard four-shade grayscale quantizer.
- Added a generated 128-entry ASCII glyph-offset table, avoiding a binary
  search through roughly 25,000 glyphs for every Latin character.
- Optimized packed planar clears and rectangle fills.
- On bare-metal ARM only, traded the 5,760-byte planar framebuffer for a
  23,040-byte, 32-bit-aligned index buffer. This costs 17,280 bytes of EWRAM
  but allows direct Mode 4 DMA.
- Replaced per-pixel VRAM conversion with one DMA3 transfer per viewport row.
  Presentation fell from 35.4 ms to about 3.05 ms (roughly 91%).
- Removed duplicate full-screen clears from the Game Freak and language
  selection render paths.
- Added a tile blit API that quantizes a four-entry palette once per tile.
  Identity-palette GB backgrounds use a GBA-specific row-copy path that writes
  decoded 2-bit indices directly to the Mode 4 staging buffer. Title and Oak
  tiles now use the same path automatically; transparent sprites only test and
  skip source index zero.
- Word-aligned decoded tiles keep their original 64-byte size. On GBA, the
  opaque row-copy path now emits two 32-bit writes for word-aligned targets or
  four 16-bit writes for halfword-aligned targets, with a byte-copy fallback
  for incompatible row strides or addresses. The copy shape is selected once
  per tile, and framebuffer widths other than 160 remain safe.
- The Overworld renderer now culls off-screen margin tiles, reuses the current
  map metadata instead of formatting and looking it up for every out-of-bounds
  tile, and indexes the selected blockset directly. Its background pass fell
  from about 52,000 to 5,700 ticks (roughly 90%).
- Embedded map queries borrow their canonical name from the generated map table,
  eliminating the remaining `format!("{:?}", map_id)` allocation in ordinary
  map and block lookup. Baseline override reads avoid initializing or locking an
  editor-only global table.
- The GBA resource manager checks its decoded cache before scanning the asset
  registry and remembers immutable misses. Boot assets are released before
  entering the Overworld.
- The Battle renderer releases its full-screen Overworld transition snapshot
  and decoded map resources before allocating the combined battle tileset. This
  removes the EWRAM peak that previously crashed when the first Battle HUD was
  displayed; leaving Battle also releases its GBA-only render caches before a
  Pokédex or Overworld screen allocates.
- Fully opaque Normal layer stacks composite directly into the destination,
  avoiding the 92 KiB RGBA scratch allocation that cannot fit in GBA EWRAM.
- Kept game simulation tied to the 59.7 Hz hardware clock. When a dynamic
  redraw exceeds one video frame, cheap update steps catch up independently
  instead of slowing the whole game. Fully static splash and language-select
  frames reuse the displayed page and therefore remain at VBlank rate. Title,
  Main Menu and Oak also retain the last page until their visual state changes,
  so pauses and typewriter delay frames no longer rerasterize an identical
  screen.
- Added a conservative visual key for the ordinary Overworld view. When the
  map blocks, player/camera state, and visible NPC state are unchanged, the GBA
  skips both software drawing and presentation. Dialogues, menus, scripted
  movement, fades, and other complex overlays deliberately bypass this cache
  and continue to redraw every frame.
- Removed the remaining duplicate clears from Intro, Title, Oak and Overworld.

In the measured boot sequence, static phases now advance at about 59.7 Hz.
Dynamic splash frames now fit close to one video frame. A changed Title/Oak
frame fell from roughly 19,000–22,000 draw ticks to roughly 11,000–15,000,
while unchanged frames perform no draw or present work. A steady software-
rendered Overworld frame now costs about 6,904–7,270 draw ticks (26.3–27.7 ms),
with an outer loop rate around 20 FPS once simulation catch-up and VBlank
synchronization are included. Before the aligned row-write change, the same
movement windows cost 7,722 and 8,158 ticks respectively, so the final tile
write optimization reduces changed-frame draw time by 10.6%–10.9%. An unchanged
ordinary Overworld view performs no draw or present work and completes in about
4,351 ticks (16.6 ms), sustaining the hardware's 59.7 Hz cadence. The same
changed-frame path previously spent about 55,000 draw ticks and could not enter
the Overworld before the layer allocation was removed.

## Invalid-address crash

The `Jumped to invalid address: F901F900` failure was a corrupted return
address, not a deliberate jump. Selecting NEW GAME constructed a complete
`SaveData` temporary inside the already-large update state machine; the next
transition then constructed a second `OverworldScreen`, and the renderer tried
to allocate a full 160×144 RGBA layer buffer. Together these exceeded the GBA
stack/EWRAM budget.

The GBA path now clears the large save arrays in place, reuses an Overworld
screen prebuilt for the new-game map, performs screen transitions after the
update stack has unwound, and renders opaque layers without an RGBA scratch
buffer.

A second occurrence at the bottom edge of Pallet Town had a separate allocation
trigger: the first connection lookup lazily built all 248 map-connection entries
and a string-keyed map-name index. On GBA, connection data is now built only for
the requested map and map names are resolved by scanning the generated ROM
table, avoiding both heap structures. The movement regression crosses that map
edge in two directions, and the emulator soak continued through more than 8,000
simulated frames without another crash.

## Trainer-battle freeze (2026-09-25)

The first rival battle in Oak's Lab froze on real hardware. mGBA reproduction
(`--features repro-rival`, which drives `debug_start_trainer_battle` through
the production `start_trainer_battle` path) froze non-deterministically inside
battle render or the first overworld updates after the battle ended — the
moving hang site indicates heap-state corruption rather than a fixed logic
loop. The trainer path's unique cost: `get_trainer_party` materialized the
entire generated trainer table on first use — 47 classes, 391 parties, 994
Pokémon as ~440 nested `Vec` allocations (~10–15 KB plus fragmentation,
retained forever) — landing exactly on the battle-entry allocation peak
(snapshot + trainer/enemy sprites + leaked battle rules) with only ~64 KiB
largest-free-block headroom.

Trainer parties are now generated as ROM-resident static slices
(`trainer_parties(class)` in `trainer_data_gen.rs`); `get_trainer_party_mons`
returns `&'static [TrainerMon]` with zero heap involvement, and the owned
`Vec` form remains available for editors/benches via `trainer_data()`. Heap
probes in the repro build measured 64 KiB largest free block before battle
and a stable 52 KiB after the battle and return to the overworld. The
`trainer-battle-entry-v1` perf scenario now exercises this path in CI.

## Overworld query-seed gating (2026-09-25)

Walking judder on real hardware came from frames exceeding the video-frame
budget, and the largest single per-frame cost was not simulation at all: the
app re-seeded the script/day-care query state unconditionally before every
overworld frame — rebuilding hash-map sets with `String` keys, cloning
`Vec<String>` bag/party name lists, cloning the whole party twice, and running
`format!` per party member. Host sampling attributed 54% of the idle update to
`seed_script_query_state` + `seed_daycare_query_state`; on GBA's block
allocator the churn cost ~1,150 timer ticks per frame (measured with the new
`update_core_avg_ticks` split in the perf report).

The app now fingerprints every seeding input into a fixed-size POD snapshot
(scalars plus FNV-1a hashes of the bag, party — species/level/moves/display
names — and day-care mon) and re-seeds only when it changes. The script-side
RNG mix moved to a separate allocation-free `mix_script_rng()` that still runs
every frame, so `showRandomText` entropy is unchanged.

Measured (mGBA, `perf-benchmark`): overworld idle update 1424 → 271 ticks,
movement update 1506 → 284 ticks (−81%); movement-window worst-frame totals
fell from ~10.3k ticks to 4.5–6.4k (budget 4389). Remaining walking-frame cost
is render-side: ~2,000 ticks draw plus ~700 ticks full-page present. Scroll
frames still return `FrameUpdate::Full` (partial presentation is only armed
when `BackgroundDamage::None`), so every scrolling frame pays a full
23 KB VRAM copy — extending damage presentation to scrolled frames is the
next optimization.

## Boot stack, rival battle, and water-map frames (2026-09-25)

Three real-hardware failures shared one theme: work that fit an emulator but
not the Supercard/GBA envelope.

**Boot stack.** `game_main`'s prologue reserved ~55 KiB of the 64 KiB EWRAM
stack for its frame locals; with a fat-LTO-inlined constructor's 29 KiB
`SaveData` return slot the whole boot path ran with ~10 KiB of headroom, and
any deeper call (the new SRAM save import, script decodes) walked past the
stack base straight into the `GAME` static below it — `Jumped to invalid
address: F901F900` and the non-deterministic Oak's-lab rival battle freeze
were the same failure. Fixes: `#[inline(never)]` on `new_for_gba` plus a
`construct_game` shim (frame 55 KiB → 0.5 KiB), the framebuffer and render
session on the heap, a boot-time scratch stack for deep work (later removed
once the smaller constructor frame let the SRAM import run on the main stack;
see [the memory audit](gba-memory-audit.md#fixed-in-this-audit)), and byte-wise `read_volatile`/`write_volatile` SRAM access (wide accesses to
the 8-bit SRAM bus do not carry faithfully — `copy_from_slice` left ~100
bytes stale and wide reads produced `DataTooShort`/panics at random).

**Saving at the lab peak.** Saving right after the starter sequence in
Oak's Lab froze on hardware: the largest free block there is ~30 KiB (script
decodes + Pokémon state + resource caches), and the original save exported a
single 32 KiB image via `export_sram` — the failed allocation is an invisible
halt on hardware. The bare-metal save now streams four 8 KiB banks
(`export_sram_bank_into` + byte-wise SRAM writes), so it only needs small
buffers; a lab-save reproduction (`debug_save_now` under `repro-rival`)
pins it.

**Rival battle.** The real scripted path (starter ball → exit-row coord
trigger → split `battle_before` decode → battle → continuation decode) is
exercised by the new `--features repro-rival` driver, which warps into Oak's
Lab with the starter flags set and A-mashes through the battle. Before the
stack fix it froze; after, it completes battle entry, the fight, the
continuation decode, and 700k+ subsequent frames without a fault.

**Pallet Town south beach.** Two compounding costs, both fixed:
neighbouring-map block resolution ran three 248-entry ROM-table string scans
per out-of-map block (24+ lookups per full redraw at the south edge; now
memoized per source map, bare metal only), and every water/flower animation
tick (~3-5x/s) forced a full-screen background redraw plus a full 23 KiB
present. Animation ticks now take a new `BackgroundDamage::Animated` path:
a block-level scan marks the tile rows that hold animated tiles, redraws
only those rows, and partial-presents just those bands. A pixel-exact
desktop test (`water_tick_redraws_only_animated_rows`) pins the incremental
redraw against a from-scratch render and checks damage coverage.

## Platform feature boundary

Renderer backend selection belongs to the application composition root. Shared
data, UI, renderer, and session crates therefore request only framebuffer/value-
type features by default; the explicit `desktop` feature is the sole owner of
GPU windowing. Mobile selects embedded resources without inheriting
`winit`/`android-activity`, while GBA remains framebuffer-only. This prevents a
hosted-target shortcut (`not(target_os = "none")`) from silently treating
Android and iOS as desktop platforms.

The boundary is checked with native desktop/mobile builds, direct
`aarch64-linux-android` and `aarch64-apple-ios` checks, and an Android dependency
tree assertion that contains neither `winit` nor `android-activity`. The GBA
release ROM is rebuilt with `autopilot,profiling` and passed through
`agb-gbafix` after the feature split.

## Dotzuki dependency

The reusable no_std and renderer work was upstreamed to the dotzuki engine
(originally dotzuki PR #63). The root and GBA workspaces pin every `dotzuki-*`
crate to the same remote Git revision (see their manifests and lockfiles), so
CI and independent checkouts do not require the sibling repository or new
vendor changes.

## Historical remaining bottleneck (before incremental rendering)

Full-scene software rasterization remains dominant when pixels actually
change. Overworld motion is still about 20 FPS and cannot produce one fresh
frame per VBlank. The next large improvement should reduce the work within a
changed frame:

1. retain a static Overworld background and redraw only scrolling edges,
   animated tiles, objects, and damaged regions;
2. batch remaining monochrome glyph writes and transparent sprite spans;
3. ultimately map backgrounds and sprites to native GBA tile/OAM hardware
   instead of treating the device as a software framebuffer.

The before/after captures used for visual verification are
`docs/screenshots/gba-performance-before.png` and
`docs/screenshots/gba-performance-after.png`.


## 2026-09-28 真机慢速卡回归

开场、Oak 的 Red 平移、进出家门的前后截图见
`docs/screenshots/gba-hardware-fps/`。新增 `hardware-timing`
及 `scripts/gba_frame_timing.py --suite hardware --slow-cart`，模拟烧录卡取消
WAITCNT 启动写入的慢速 ROM 路径。IWRAM 链接布局保留 8 KiB 启动/IRQ 栈，
地图淡入淡出复用像素、只在实际调色板阶段改变时重新呈现。

普通卡 `perf-baseline.json` 已更新为启用 PSG 音频后的实测基线；仍使用原来的
15% / 25 ticks 回归门槛。慢速卡结果不代表已完成真机复测，也不保证所有场景达到 60 FPS。

## 完整开场与战斗顺序补充

前后截图（`docs/screenshots/gba-opening-battle-order/`）覆盖未跳过的耿鬼开场、
Logo 入场和版本文字侧滑。新增 `opening-timing` 与 `--suite opening`；慢速卡模拟下
耿鬼段约 29.47 → 58.62 FPS，版本侧滑约 27.40 → 59.73 FPS，794 帧像素保持一致。
首次素材载入及 Logo 入场仍有长帧。战斗展示改为逐次动画完成后再扣血，避免整回合
HP 提前显示及分页后敌方招式动画丢失。
