# Fidelity

open-pokered targets **Pokémon Red only** and follows the
[pret/pokered](https://github.com/pret/pokered) disassembly. Game behaviour
matches the original, including its deliberate bugs. Before you change battle,
field or menu behaviour, read the core tests that pin it.

## Gen-I bugs and quirks we keep

| Behaviour | Where |
|-----------|-------|
| 1/256 miss: a 100% move can still miss | `battle/accuracy.rs` `accuracy_check` |
| Focus Energy **divides** the crit rate by 4 instead of raising it | `battle/damage.rs` `crit_chance` |
| Crit chance uses the attacker's base Speed | `battle/damage.rs` |
| Ghost-type moves do nothing to Psychic types; Gen-I type chart (e.g. Bug is super effective on Poison) | `pokered-data/src/type_chart.rs` |
| Freeze never thaws on its own | `battle/status_checks.rs` |
| OHKO moves check Speed (with stat stages), not level | `battle/pokered_rules/ohko.rs`; `ohko_speed_gate_ignores_level` |
| Substitute succeeds when HP equals the cost and leaves the user at 0 HP | `battle/pokered_rules/mod.rs` `substitute_install` |
| A transformed wild Pokémon is caught as Ditto | `battle/transform_capture_tests.rs` |
| Stat stages clamp at ±6; catch-rate short-circuits as in the original | battle stat and catch tests |

## Known deviations from the original

- **Text:** all text renders with Fusion Pixel fonts, not the original font
  tiles ([font policy](../crates/pokered-renderer/fonts/POKERED.md)).
- **Credits:** the copyright screen shows no scrolling Pokémon (the original's
  16th `DisplayCreditsMon` reads past `CreditsMons`), and the per-scanline mon
  scroll is modelled as 8 px steps. See the module docs in
  `pokered-core/src/credits.rs`.
- **Hall of Fame PC:** loading a HoF picture is a fixed whiteout
  (`LEAGUE_HOF_LOAD_FRAMES` in `pokered-core/src/pc_screen.rs`).
- Smaller, documented battle edge cases (Disable reads the pre-turn last move;
  Conversion does not change status-move type immunity) are explained next to
  the code in `battle/pokered_rules/`.

## Evidence

- `cargo test -p pokered-core` and the other crate tests, including the
  legacy-oracle stack-parity suites.
- `scripts/playthrough.py` (m01–m52): fresh NEW GAME → Hall of Fame → credits →
  CONTINUE, then the post-game legendaries.
- `scripts/scenarios.py` (s01–s16) and `scripts/bdd.py`: subsystems and all
  side quests.
- Audio timing provenance and replay generators: [docs/audits/hof-pc-load/](audits/hof-pc-load/README.md).
