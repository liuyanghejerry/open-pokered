# pokered on the battle engine — a case study

How **pokered** maps Gen-1 Pokémon battles onto the generic `dotzuki-engine`
effect stack (consumed as a pinned Git dependency). The engine itself is
documented in the dotzuki repository (`workspace/docs/explanation/effect-stack.md`,
`workspace/docs/how-to/battles.md`, `workspace/docs/reference/battle-rules.md`);
this page shows a real game *using* it, with file pointers.

> **Status.** Production battles run through `StackDriver` on the
> `PokeredRules` provider: the live `BattleScreen` turn loop
> (`crates/pokered-core/src/battle/mod.rs`) adapts the legacy `BattleState` to
> the engine state, runs `StackDriver::execute_turn_logged_with_before_action`,
> and narrates the returned `TurnLog` with the production translator in
> [`pokered_rules/runtime.rs`](../crates/pokered-core/src/battle/pokered_rules/runtime.rs).
> The legacy `apply_move_effect` / `execute_turn` dispatcher is kept only as a
> test oracle for the differential parity harness (§6); do not add behavior there.

All paths are under `crates/pokered-core/src/battle/`.

---

## 1. The provider — `PokeredRules`

A game tells the engine about itself by implementing three traits on one type,
`PokeredRules` (in [`pokered_rules/mod.rs`](../crates/pokered-core/src/battle/pokered_rules/mod.rs)):

| Trait | What pokered binds | Notes |
|---|---|---|
| `BattleProvider` | `Move=MoveId`, `Status=StatusCondition`, `Stat=StatIndex`, `Species`, `Type=PokemonType` … + `calculate_damage` | `calculate_damage` stays the **single damage authority** — the real Gen-1 formula (STAB + chart + ×roll/255) in `battle::damage`. The stack path precomputes that number into `ctx.mv.damage` (`prepare_ordinary_damage`, right after the critical test and before accuracy); the move's `DealMoveDamage` op is only the `ModifyDamage` subscription marker. |
| `EffectProvider` | `EffectStateKind=PokeVolatile`; `effect_for_move` / `effect_for_status` / `effect_for_volatile`; `turn_order_rank`; `forced_action` | `PokeVolatile` is the typed arena state (FocusEnergy, Substitute, LeechSeed, Toxic{counter}, Confused{turns}, Disable{slot,turns}, the lock-in markers …). `turn_order_rank` re-homes the priority table + paralysis ÷4 speed. `forced_action` re-issues a locked move (Thrash/Fly/Hyper-Beam recharge/Bide). |
| `RulesProvider` | `Bindings=PokeredBindings`; `compiled()` / `bindings()` | The bridge to the `dotzuki-rules` RON loader (§3). |

The engine learns **no Pokémon concepts** from this — only a table of hooks and a
damage function. `PokeVolatile` is opaque to it.

---

## 2. The four move tiers (how each kind of move is expressed)

The 165 moves split by *how much* is data vs. native Rust:

1. **Pure RON data** (~48) — pure damage, self-Boost, Recover, Drain, Recoil, Splash.
   A `rules.ron` record with closed-`Op` hooks; nothing pokered-specific in Rust.
2. **RON shell + reusable primitive** (~98) — side-status, foe stat-down, multi-hit,
   special/fixed damage. The declarative skeleton is RON; the rider uses a generic
   primitive (`HasVolatile`, `MoveTypeIsDefenderType`, `RepeatHits`, `SetDamage`,
   the nested-veto `TryBoost` driver).
3. **Native `&'static Effect`** (~14) — turn-spanning / cross-effect state
   (Bide/Charge/Fly/Trapping/Thrash/HyperBeam, Substitute/LeechSeed/Rage, field
   flags, Haze, Disable, Counter). Hand-written handlers + an arena slot.
4. **Native data-reach** (~5, kept native by decision, *not* script) —
   Transform / Metronome / Mimic / Mirror Move / Conversion: arbitrary logic over
   the species / move table.

The native handlers live in
[`pokered_rules/p5_native.rs`](../crates/pokered-core/src/battle/pokered_rules/p5_native.rs).

---

## 3. No-code moves — `rules.ron`

[`pokered_rules/rules.ron`](../crates/pokered-core/src/battle/pokered_rules/rules.ron)
authors the data-tier moves as `EffectRecord`s whose hooks carry a list of closed
primitive `Op`s (`DealMoveDamage`, `Boost`, `HealFraction`, `InflictStatus`,
`VetoIf`, `ApplyTypeChart`, `RepeatHits`, `SetDamage`, …) plus a `chance:[n,d]`
secondary gate. The `dotzuki-rules` loader parses it (baked via `include_str!` by
default; hot-reload from disk under pokered-core's `hot-reload` feature) and
registers each record as a runtime `Effect` that calls `interpret()` keyed by
`EffectId` — **zero engine change**. `PokeredBindings` resolves the game-specific
lookups the ops need (stat indices, type chart → `(1,1)` because the chart already
rode the damage authority).

---

## 4. Status residual & pre-move gates

The non-damage Gen-1 status mechanics on the stack:

- **Residual chips** — `effect_for_status(Burn|Poison)` returns a `Residual`-hooked
  effect chipping `(max/16).max(1)`; `effect_for_volatile(Toxic|LeechSeed)` ticks the
  ramp / drain. The driver's per-mover residual fires status **then** volatiles in
  arena order. Poison's flat chip **skips** when a `Toxic` volatile is live (one chip,
  not two). (`p5_native.rs` `burn_residual` / `poison_residual` / `toxic_residual` /
  `leech_residual`.)
- **Pre-move gates** — `sleep_gate` (#8 wake-loses-turn), `freeze_gate` (#10), the
  `confusion_gate` (50% typeless 40-power self-hit), `paralysis_gate` (25% full-para).
  Attached as `BeforeMove` hooks on every move effect at orders `10/20/70/90` — the
  ASM `MoveRandoms` draw order (confusion byte before paralysis, both before crit);
  `run_event` short-circuits on the first `Fail`. Each is inert (no rng) when the
  mover has no status, so non-status turns are byte-identical.

Every one preserves its deliberate Gen-1 bug (the parity tests encode the numbers).

---

## 5. Turn narration — the `TurnLog` → battle text

The production loop translates each `TurnLog` with the canonical translator in
[`pokered_rules/runtime.rs`](../crates/pokered-core/src/battle/pokered_rules/runtime.rs)
(`translate_turn` / `translate_turn_named`; the battle loop uses the faint-plan
aware variant):

- `move_announcement(...)` → the used / Critical hit! / effectiveness / missed /
  cannot-move block. **Effectiveness is re-derived game-side** (via the type chart,
  reproducing Gen I's `DisplayEffectiveness` last-matching-row quirk) — the engine
  log carries the damage amount, not the category.
- The translator walks the whole log: each `MoveUsed` → the announcement plus the
  effect-specific captions (stat changes, Rest, Reflect/Light Screen/Mist,
  Transform, …); `Blocked` → the cannot-move reason; residual damage → the
  original poison / burn / Leech Seed lines; `Fainted` → "{name} fainted!".
- Names come from `BattleNameContext` (party nicknames or UPPERCASE species,
  "Enemy "-prefixed on side 1); `display_name` (UPPERCASE species) is the fallback
  for synthetic logs.

The test-side `translate_*` tests in `pokered_rules/tests.rs` exercise the same logic.

---

## 6. How it's proven — the differential harness

The mapping's correctness rests on a **differential parity** harness
(`pokered_rules/tests.rs`, `p5_tests.rs`): for each scenario it runs the SAME setup
through (a) the legacy oracle (`execute_turn` / `apply_move_effect`) and (b) the
stack (`StackDriver` on `PokeredRules`), and asserts an **identical `BattleState`**
(hp + status + every stat stage, both sides) **and an identical `rng.consumed()`**
(byte count + draw order). `build_stream` predicts the stack's lazy draw order so a
drift fails loudly. The engine stays game-agnostic — no `rand`, no `if gen==1`, no
Pokémon types; live play supplies the RNG through `RandBattleRng` / `StdBattleRng`
in `runtime.rs`.
