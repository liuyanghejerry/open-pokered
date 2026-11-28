//! # P6 production runtime — drive a real battle through the stack engine.
//!
//! The PRODUCTION-side glue the live battle loop uses to route a turn through
//! [`StackDriver`](dotzuki_engine::battle::stack::StackDriver): a `rand`-backed
//! [`RandBattleRng`], the [`TurnEvent`] → battle-text translator, and the
//! legacy `Pokemon` → engine `BattlerState` adapter.
//!
//! The translator here is the canonical, production copy; the differential
//! `translate_*` tests in [`tests`](super) exercise the same logic test-side.

use crate::alloc_prelude::*;
use dotzuki_engine::battle::rng::BattleRng;
use dotzuki_engine::battle::stack::{HpChangeCause, TurnEvent, TurnLog};
use dotzuki_engine::battle::{
    BattlerState as EngineBattler, BattlerRef, EnumMap, BattleState as EngineState,
};

use pokered_data::lang_data::{move_name, species_name};
use pokered_data::move_data::MoveData;
use pokered_data::moves::MoveId;
use pokered_data::pokemon_data::get_base_stats;
use pokered_data::species::Species;
use pokered_data::types::{Effectiveness, PokemonType};

use dotzuki_engine::battle::stack::{EffectId, EffectState};

use crate::battle::stat_stages::StatIndex;
use crate::battle::state::{
    status1, status2, status3, BattleState as LegacyBattleState, BattlerState as LegacyParty, Pokemon,
    StatusCondition as LegacyStatus,
};

use super::{PokeVolatile, PokeredRules};

/// A `rand`-backed [`BattleRng`] for live play (the engine never links `rand`, so
/// the game supplies it). Each draw is a fresh `crate::rng::random::<u8>()`; the stack's
/// lazy draws are still correct Gen-1 distributions (byte-exact replay vs the
/// legacy pre-roll only mattered for the differential parity tests).
pub struct RandBattleRng;

impl BattleRng for RandBattleRng {
    fn next_u8(&mut self) -> u8 {
        crate::rng::random::<u8>()
    }
}

/// A persistent, seedable battle RNG stream (agent M5). Held on
/// [`BattleScreen`](crate::battle::BattleScreen) so every draw in every
/// turn comes from one continuing stream: seeding it makes battle
/// outcomes reproducible, and its state round-trips through frame-level
/// save/restore. Draws are `gen::<u8>()` from the underlying
/// [`crate::rng::SeededRng`] (SmallRng on every target) — same byte
/// distribution as [`RandBattleRng`], so unseeded behavior (constructed
/// from entropy) is unchanged. Serde is derived on hosted targets only
/// (the snapshot layer it round-trips through is compiled out on bare
/// metal, and the serde-capable RNG is unavailable there).
#[derive(Debug, Clone)]
#[cfg_attr(not(target_os = "none"), derive(serde::Serialize, serde::Deserialize))]
pub struct StdBattleRng(pub crate::rng::SeededRng);

impl StdBattleRng {
    pub fn from_entropy() -> Self {
        use rand::SeedableRng;
        Self(crate::rng::SeededRng::from_entropy())
    }

    pub fn from_seed(seed: u64) -> Self {
        use rand::SeedableRng;
        Self(crate::rng::SeededRng::seed_from_u64(seed))
    }
}

impl BattleRng for StdBattleRng {
    fn next_u8(&mut self) -> u8 {
        use rand::Rng;
        self.0.gen()
    }
}

/// The `MoveData` for a move logged in a `MoveUsed` event (always a real move).
fn move_data(m: MoveId) -> MoveData {
    *MoveData::get(m).unwrap_or_else(|| MoveData::get(MoveId::Tackle).unwrap())
}

/// Build an engine battler from a leveled, stat-computed legacy `Pokemon` (a fresh
/// battler — no mid-battle volatiles; the stack maintains its own arena).
pub fn engine_from_pokemon(p: &Pokemon) -> EngineBattler<PokeredRules> {
    let mut stats = EnumMap::new();
    stats.set(StatIndex::Attack, p.attack);
    stats.set(StatIndex::Defense, p.defense);
    stats.set(StatIndex::Speed, p.speed);
    stats.set(StatIndex::Special, p.special);
    // Move IDs, PP resources and selected/disabled slots share physical indices.
    // SELECT after Transform can leave leading/interior empty slots in the
    // persistent party; compacting those would attach PP and effects to another move.
    let moves = p.moves.to_vec();
    EngineBattler::new(p.species, p.hp, p.max_hp, stats, moves).with_level(p.level)
}

// ── translator (canonical production copy) ──────────────────────────────────

/// The combined type-effectiveness category of `move_type` vs a (possibly
/// dual-type) defender, via the chart's integer discriminants (×10 units; exact,
/// float-free; a single-type mon has `def2 == def1`).
pub fn effectiveness_category(move_type: PokemonType, def1: PokemonType, def2: PokemonType) -> Effectiveness {
    use pokered_data::type_chart::get_effectiveness;
    let e1 = get_effectiveness(move_type, def1) as u32;
    let e2 = if def2 == def1 { 10 } else { get_effectiveness(move_type, def2) as u32 };
    match e1 * e2 / 10 {
        0 => Effectiveness::NoEffect,
        10 => Effectiveness::Normal,
        x if x > 10 => Effectiveness::SuperEffective,
        _ => Effectiveness::NotVeryEffective,
    }
}

/// DisplayEffectiveness reads the last matching TypeEffects row. The damage
/// calculation still multiplies both defending types; Gen I's message byte is
/// overwritten for each match, so opposing weaknesses can yield neutral damage
/// with a non-neutral message. TYPE_CHART retains the original ROM row order.
pub(super) fn displayed_effectiveness(move_type: PokemonType, def1: PokemonType, def2: PokemonType) -> Effectiveness {
    pokered_data::type_chart::TYPE_CHART.iter().rev()
        .find(|row| row.attacker == move_type && (row.defender == def1 || row.defender == def2))
        .map_or(Effectiveness::Normal, |row| row.effectiveness)
}

/// Move announcement and original failure-text selection with both party names.
pub fn move_announcement(
    side_name: &str,
    target_name: &str,
    move_name: &str,
    crit: bool,
    missed: bool,
    eff: Effectiveness,
    blocked_reason: Option<&str>,
) -> Vec<String> {
    if let Some(reason) = blocked_reason {
        return vec![format!("{} {}", side_name, reason)];
    }
    let mut msgs = vec![format!("{} used {}!", side_name, move_name)];
    // PrintMoveFailureText selects zero effectiveness before its critical/OHKO
    // branch. This outcome also precedes generic accuracy-miss narration.
    if eff == Effectiveness::NoEffect {
        msgs.push(format!("It doesn't affect\n{target_name}!"));
        return msgs;
    }
    if missed {
        msgs.push(format!("{}'s attack missed!", side_name));
        return msgs;
    }
    if crit {
        msgs.push("Critical hit!".to_string());
    }
    match eff {
        Effectiveness::SuperEffective => msgs.push("It's super effective!".to_string()),
        Effectiveness::NotVeryEffective => msgs.push("It's not very effective...".to_string()),
        Effectiveness::NoEffect | Effectiveness::Normal => {}
    }
    msgs
}

/// The action's first caption also identifies its typed animation handoff.
pub(crate) fn move_action_caption(
    state: &EngineState<PokeredRules>, actor: BattlerRef, move_id: MoveId,
    names: Option<&BattleNameContext>,
) -> String {
    let name = display_name_named(state, actor, names);
    if super::trapping_continued(actor.side == 0, move_id) {
        format!("{name}'s\nattack continues!")
    } else {
        format!("{name} used {}!", move_name(move_id, false))
    }
}

fn battler_at<'a>(state: &'a EngineState<PokeredRules>, who: BattlerRef) -> &'a EngineBattler<PokeredRules> {
    if who.side == 0 {
        &state.player_battlers[who.slot as usize]
    } else {
        &state.opponent_battlers[who.slot as usize]
    }
}

pub(in crate::battle) fn transformed_result(state: &EngineState<PokeredRules>, actor: BattlerRef, names: Option<&BattleNameContext>) -> (String, Species) {
    let species = battler_at(state, actor).species;
    let copied = species_name(species, false).to_uppercase();
    (format!("{} transformed into\n{copied}!", display_name_named(state, actor, names)), species)
}

pub(in crate::battle) fn rest_sleep_caption(state: &EngineState<PokeredRules>, actor: BattlerRef, names: Option<&BattleNameContext>) -> String {
    let name = display_name_named(state, actor, names);
    if super::rest_had_status(actor.side == 0) == Some(true) {
        format!("{name}\nfell asleep and\nbecame healthy!")
    } else {
        format!("{name}\nstarted sleeping!")
    }
}

/// Display name: UPPERCASE species, "Enemy "-prefixed on side 1.
pub fn display_name(state: &EngineState<PokeredRules>, who: BattlerRef) -> String {
    let up = species_name(battler_at(state, who).species, false).to_uppercase();
    if who.side == 0 {
        up
    } else {
        format!("Enemy {}", up)
    }
}

/// Names belong to the original party identity, even while Transform replaces
/// the battle copy. Keep them separate from the mechanics engine's species.
pub struct BattleNameContext {
    player: String,
    opponent: String,
}

pub fn party_display_name(party: &LegacyParty, is_zh: bool) -> String {
    pokemon_display_name(party.party_mon(party.active_pokemon_index), is_zh)
}

pub fn pokemon_display_name(mon: &Pokemon, is_zh: bool) -> String {
    if mon.has_nickname() {
        let mut buffer = [0; crate::battle::state::NAME_TEXT_BUF];
        mon.display_name(&mut buffer).to_string()
    } else if is_zh {
        species_name(mon.species, true).to_string()
    } else {
        species_name(mon.species, false).to_uppercase()
    }
}

impl BattleNameContext {
    pub fn from_legacy(state: &LegacyBattleState) -> Self {
        Self {
            player: party_display_name(&state.player, false),
            opponent: format!("Enemy {}", party_display_name(&state.enemy, false)),
        }
    }
}

pub fn display_name_named(state: &EngineState<PokeredRules>, who: BattlerRef, names: Option<&BattleNameContext>) -> String {
    match names {
        Some(names) if who.side == 0 => names.player.clone(),
        Some(names) => names.opponent.clone(),
        None => display_name(state, who),
    }
}

fn opp_ref(who: BattlerRef) -> BattlerRef {
    BattlerRef::new(if who.side == 0 { 1 } else { 0 }, who.slot)
}

fn blocked_action_reason(effects: &[EffectState<PokeredRules>], who: BattlerRef) -> Option<crate::battle::CannotMoveReason> {
    effects.iter().find_map(|entry| match entry.kind {
        PokeVolatile::BlockedAction { reason } if entry.host == who => reason,
        _ => None,
    })
}

fn blocked_action_is_silent(effects: &[EffectState<PokeredRules>], who: BattlerRef) -> bool {
    effects.iter().any(|entry| {
        entry.host == who && matches!(entry.kind, PokeVolatile::BlockedAction { reason: None })
    })
}

fn blocked_reason(state: &EngineState<PokeredRules>, effects: &[EffectState<PokeredRules>], who: BattlerRef) -> &'static str {
    if let Some(reason) = blocked_action_reason(effects, who) {
        return crate::battle::format_cannot_move(&reason);
    }
    match battler_at(state, who).status {
        Some(LegacyStatus::Sleep(_)) => "is fast asleep!",
        Some(LegacyStatus::Freeze) => "is frozen solid!",
        Some(LegacyStatus::Paralysis) => "is fully paralyzed!",
        _ => "can't move!",
    }
}

fn blocked_messages(
    state: &EngineState<PokeredRules>,
    effects: &[EffectState<PokeredRules>],
    who: BattlerRef,
    names: Option<&BattleNameContext>,
) -> Vec<String> {
    let name = display_name_named(state, who, names);
    match blocked_action_reason(effects, who) {
        Some(crate::battle::CannotMoveReason::IgnoredOrders) => {
            vec![format!("{name}\nignored orders!")]
        }
        Some(crate::battle::CannotMoveReason::WontObeySelfHit) => vec![
            format!("{name} won't\nobey!"),
            "It hurt itself in\nits confusion!".to_string(),
        ],
        _ => vec![format!("{name} {}", blocked_reason(state, effects, who))],
    }
}

/// The defender's EFFECTIVE types for the narration effectiveness line: a live
/// Conversion `TypeOverride` on `who` if present (so the "super effective!" text
/// agrees with the override-aware damage), else the species types. Mirrors
/// [`super::effective_types`] but off the raw `effects` slice (the narration layer
/// holds no `BattleCtx`).
fn narration_types(
    effects: &[EffectState<PokeredRules>],
    state: &EngineState<PokeredRules>,
    who: BattlerRef,
) -> (PokemonType, PokemonType) {
    if let Some(t) = effects.iter().find_map(|e| match &e.kind {
        PokeVolatile::TypeOverride { type1, type2 } if e.host == who => Some((*type1, *type2)),
        _ => None,
    }) {
        return t;
    }
    get_base_stats(battler_at(state, who).species)
        .map(|b| (b.type1, b.type2))
        .unwrap_or((PokemonType::Normal, PokemonType::Normal))
}

/// Walk the whole `TurnLog` → production text. Actual-action receipts retain
/// type display bytes across later Conversion. `effects` supplies the fallback
/// for synthetic logs and other narration about the post-turn arena.
pub fn translate_turn(
    log: &TurnLog<PokeredRules>,
    state: &EngineState<PokeredRules>,
    effects: &[EffectState<PokeredRules>],
) -> Vec<String> {
    translate_turn_named(log, state, effects, None)
}

pub fn translate_turn_named(
    log: &TurnLog<PokeredRules>,
    state: &EngineState<PokeredRules>,
    effects: &[EffectState<PokeredRules>],
    names: Option<&BattleNameContext>,
) -> Vec<String> {
    translate_turn_named_with_faints(log, state, effects, names, None)
}

pub(crate) fn translate_turn_named_with_faints(
    log: &TurnLog<PokeredRules>,
    state: &EngineState<PokeredRules>,
    effects: &[EffectState<PokeredRules>],
    names: Option<&BattleNameContext>,
    faint_plan: Option<&crate::battle::faint::FaintPlan>,
) -> Vec<String> {
    let evs = &log.events;
    let mut msgs = Vec::new();
    // The move whose effect events are currently being walked — Haze's own
    // cure/stat events narrate through its single "eliminated" line.
    let mut current_move: Option<MoveId> = None;
    let mut current_actor = None;
    let mut current_block = None;
    let mut multi_hit_stats_published = false;
    for (i, e) in evs.iter().enumerate() {
        match e {
            TurnEvent::MoveUsed { actor, move_ } => {
                current_block = None;
                current_move = Some(*move_);
                let actor = *actor;
                current_actor = Some(actor);
                let (mut crit, mut missed) = (false, false);
                for follow in &evs[i + 1..] {
                    match follow {
                        TurnEvent::MoveUsed { .. } | TurnEvent::Blocked { .. } => break,
                        TurnEvent::Crit { actor: a } if *a == actor => crit = true,
                        TurnEvent::Missed { actor: a } if *a == actor => missed = true,
                        _ => {}
                    }
                }
                missed |= super::presented_move_missed(actor.side == 0, *move_) == Some(true);
                let md = move_data(*move_);
                let (d1, d2) = narration_types(effects, state, opp_ref(actor));
                // A failed ordinary attack also uses its captured display byte:
                // zero names the immune target, nonzero prints an attack miss.
                let dealt_damage = evs[i + 1..].iter()
                    .take_while(|event| !matches!(event, TurnEvent::MoveUsed { .. } | TurnEvent::Blocked { .. }))
                    .any(|event| matches!(event, TurnEvent::Damaged { target, cause: None, .. } if *target == opp_ref(actor)));
                let eff = if dealt_damage || missed {
                    if super::is_special_damage_effect(md.effect) || matches!(move_, MoveId::Counter | MoveId::Psywave) {
                        Effectiveness::Normal
                    } else {
                        super::presented_effectiveness(actor.side == 0, *move_)
                            .unwrap_or_else(|| displayed_effectiveness(md.move_type, d1, d2))
                    }
                } else { Effectiveness::Normal };
                if super::is_primary_stat_down(md.effect) {
                    // StatModifierDownEffect's MoveMissed/CantLowerAnymore
                    // captions differ from an ordinary damaging attack miss.
                    msgs.push(format!("{} used {}!", display_name_named(state, actor, names), move_name(*move_, false)));
                    if missed {
                        msgs.push("But, it failed!".to_string());
                    } else if super::primary_stat_floor(actor.side == 0, *move_) {
                        msgs.push("Nothing happened!".to_string());
                    }
                } else if super::is_self_protection(md.effect) {
                    let name = display_name_named(state, actor, names);
                    msgs.push(format!("{name} used {}!", move_name(*move_, false)));
                    msgs.push(if missed {
                        "But, it failed!".to_string()
                    } else {
                        match md.effect {
                            pokered_data::moves::MoveEffect::ReflectEffect => format!("{name}\ngained armor!"),
                            pokered_data::moves::MoveEffect::LightScreenEffect => format!("{name}'s\nprotected against\nspecial attacks!"),
                            pokered_data::moves::MoveEffect::MistEffect => format!("{name}'s\nshrouded in mist!"),
                            _ => format!("{name}'s\ngetting pumped!"),
                        }
                    });
                } else if md.effect == pokered_data::moves::MoveEffect::HealEffect {
                    let name = display_name_named(state, actor, names);
                    msgs.push(format!("{name} used {}!", move_name(*move_, false)));
                    if missed {
                        msgs.push("But, it failed!".to_string());
                    } else {
                        // HealEffect prints Rest's sleep text before animation,
                        // then RegainedHealthText after the HP bar refill.
                        if *move_ == MoveId::Rest {
                            msgs.push(rest_sleep_caption(state, actor, names));
                        }
                        msgs.push(format!("{name}\nregained health!"));
                    }
                } else if matches!(md.effect, pokered_data::moves::MoveEffect::ConversionEffect
                    | pokered_data::moves::MoveEffect::TransformEffect) {
                    msgs.push(format!("{} used {}!", display_name_named(state, actor, names), move_name(*move_, false)));
                    if missed {
                        msgs.push("But, it failed!".to_string());
                    } else if md.effect == pokered_data::moves::MoveEffect::ConversionEffect {
                        msgs.push(format!("Converted type to\n{}'s!",
                            display_name_named(state, opp_ref(actor), names)));
                    }
                } else if md.effect == pokered_data::moves::MoveEffect::OhkoEffect {
                    let target_name = display_name_named(state, opp_ref(actor), names);
                    if super::ohko::speed_failed(actor, *move_) {
                        msgs.push(format!("{} used {}!", display_name_named(state, actor, names), move_name(*move_, false)));
                        msgs.push(format!("{target_name}'s\nunaffected!"));
                    } else {
                        let eff = super::presented_effectiveness(actor.side == 0, *move_)
                            .unwrap_or(Effectiveness::Normal);
                        let mut announcement = move_announcement(&display_name_named(state, actor, names), &target_name,
                            move_name(*move_, false), false, missed, eff, None);
                        if !missed { announcement.insert(1, "One-hit KO!".to_string()); }
                        msgs.extend(announcement);
                    }
                } else if md.effect == pokered_data::moves::MoveEffect::SwitchAndTeleportEffect {
                    msgs.push(format!("{} used {}!", display_name_named(state, actor, names), move_name(*move_, false)));
                    let target_name = display_name_named(state, opp_ref(actor), names);
                    if missed {
                        msgs.push(if *move_ == MoveId::Teleport { "But it failed!".to_string() }
                            else { format!("{target_name} is unaffected!") });
                    } else {
                        msgs.push(match *move_ {
                            MoveId::Teleport => format!("{} ran from battle!", display_name_named(state, actor, names)),
                            MoveId::Roar => format!("{target_name} ran away scared!"),
                            _ => format!("{target_name} was blown away!"),
                        });
                    }
                } else {
                    let mut announcement = move_announcement(&display_name_named(state, actor, names), &display_name_named(state, opp_ref(actor), names), move_name(*move_, false), crit, missed, eff, None);
                    if super::trapping_continued(actor.side == 0, *move_) {
                        announcement[0] = move_action_caption(state, actor, *move_, names);
                    }
                    msgs.extend(announcement);
                }
                // A 999-capped attempt has no StatChanged event, but still
                // prints BuildingRageText followed by NothingHappenedText.
                if let Some((gains, limited)) = super::rage_outcome(actor.side == 0, *move_) {
                    let name = display_name_named(state, opp_ref(actor), names);
                    for attempt in 0..gains + limited {
                        msgs.push(format!("{name}'s\nRAGE is building!"));
                        msgs.push(if attempt < gains { format!("{name}'s ATTACK rose!") }
                            else { "Nothing happened!".to_string() });
                    }
                }
                let hit_count = if missed { None } else { super::completed_multi_hit_count(actor.side == 0, *move_) };
                multi_hit_stats_published = hit_count.is_some();
                if let Some(count) = hit_count {
                    // HandleBuildingRage precedes MultiHitText; Twineedle's
                    // poison follows it. The engine's action diff lists status
                    // before stages, so publish this action's stage lines here.
                    for event in evs[i + 1..].iter().take_while(|event| !matches!(event,
                        TurnEvent::MoveUsed { .. } | TurnEvent::Blocked { .. }
                        | TurnEvent::Damaged { cause: Some(_), .. } | TurnEvent::Healed { cause: Some(_), .. })) {
                        append_stat_change(&mut msgs, event, state, names, Some((actor, *move_)));
                    }
                    msgs.push(if actor.side == 0 { format!("Hit the enemy\n{count} times!") }
                        else { format!("Hit {count} times!") });
                }
                // SplashEffect prints this result after its animation. Blocked
                // actions have no MoveUsed event and never enter the handler.
                if md.effect == pokered_data::moves::MoveEffect::SplashEffect {
                    msgs.push("No effect!".to_string());
                }
                // TransformEffect prints TransformedText after copying the
                // species. <USER> keeps its party name; wNameBuffer contains
                // the copied species name, not the target's nickname.
                if md.effect == pokered_data::moves::MoveEffect::TransformEffect
                    && !missed && effects.iter().any(|entry|
                        entry.host == actor && matches!(entry.kind, PokeVolatile::Transformed)) {
                    msgs.push(transformed_result(state, actor, names).0);
                }
                // The actual hit receipt orders Substitute break/Pay Day text
                // before faint handling. A broken doll cancels the coin effect.
                if md.effect == pokered_data::moves::MoveEffect::PayDayEffect {
                    if let Some((coins, substitute_broke)) = super::payday_scatter(effects, actor) {
                        if substitute_broke {
                            msgs.push(format!("{}'s SUBSTITUTE broke!",
                                display_name_named(state, opp_ref(actor), names)));
                        }
                        if coins != 0 {
                            msgs.push("Coins scattered\neverywhere!".to_string());
                        }
                    }
                }
                // HazeEffect (haze.asm:1-49): a landed Haze narrates ONLY
                // StatusChangesEliminatedText ("All STATUS changes are
                // eliminated!", text_3.asm:269-271) — no per-stat or
                // per-status-cure lines follow.
                if *move_ == MoveId::Haze && !missed {
                    msgs.push("All STATUS changes\nare eliminated!".to_string());
                }
            }
            TurnEvent::Blocked { actor } => {
                multi_hit_stats_published = false;
                current_actor = None;
                current_block = Some(*actor);
                if !blocked_action_is_silent(effects, *actor) {
                    msgs.extend(blocked_messages(state, effects, *actor, names));
                }
            }
            TurnEvent::Fainted { who } => {
                if let Some(plan) = faint_plan {
                    if let Some(cue) = plan.at(i) {
                        // A silent typed action still occupies the existing page
                        // sequence; it never prints or waits for a text ACK.
                        msgs.push(faint_caption(cue, state, names));
                    }
                } else {
                    msgs.push(format!("{} fainted!", display_name_named(state, *who, names)));
                }
            },
            TurnEvent::StatusInflicted { target, status } => {
                if current_move == Some(MoveId::Rest) && current_actor == Some(*target)
                    && super::rest_had_status(target.side == 0).is_some() {
                    continue; // Rest already published its distinct sleep result.
                }
                // The engine also reports Sleep(n) -> Sleep(n-1) and disobedience
                // Nap's None -> Sleep(n). Those belong to the blocked action itself,
                // not a fresh sleep inflicted by an opponent's move.
                if matches!(status, LegacyStatus::Sleep(_)) && current_block == Some(*target)
                    && matches!(
                        blocked_action_reason(effects, *target),
                        Some(
                            crate::battle::CannotMoveReason::Asleep
                                | crate::battle::CannotMoveReason::BeganToNap
                        )
                    )
                {
                    continue;
                }
                let name = display_name_named(state, *target, names);
                let line = match status {
                    LegacyStatus::Poison => format!("{name} was poisoned!"),
                    LegacyStatus::Burn => format!("{name} was burned!"),
                    LegacyStatus::Paralysis => {
                        format!("{name} is paralyzed!\nIt may be unable\nto move!")
                    }
                    LegacyStatus::Freeze => format!("{name} was frozen solid!"),
                    LegacyStatus::Sleep(_) => format!("{name} fell asleep!"),
                    LegacyStatus::None => continue,
                };
                msgs.push(line);
            }
            TurnEvent::StatusCured { target, status } => {
                // Haze's cure narrates through its own "eliminated" line
                // (haze.asm prints StatusChangesEliminatedText — NOT
                // CheckDefrost's "Fire defrosted <TARGET>!", text_3.asm:91).
                if current_move == Some(MoveId::Haze) {
                    continue;
                }
                // Gen-1 narrates waking from sleep mid-turn, and CheckDefrost's
                // "Fire defrosted <TARGET>!" when a Fire-type burn-family move
                // thaws a frozen target.
                if matches!(status, LegacyStatus::Sleep(_)) {
                    // The wake gate already published this action's one caption.
                    // A later real sleep/cure starts under its own MoveUsed event.
                    if current_block == Some(*target)
                        && matches!(blocked_action_reason(effects, *target), Some(crate::battle::CannotMoveReason::WokeUpButLostTurn)) {
                        continue;
                    }
                    msgs.push(format!("{} woke up!", display_name_named(state, *target, names)));
                } else if matches!(status, LegacyStatus::Freeze) {
                    msgs.push(format!("Fire defrosted\n{}!", display_name_named(state, *target, names)));
                }
            }
            TurnEvent::StatChanged { .. } => {
                // Haze's stat reset draws no per-stat lines (the original
                // prints only StatusChangesEliminatedText).
                if current_move == Some(MoveId::Haze) || multi_hit_stats_published {
                    continue;
                }
                append_stat_change(&mut msgs, e, state, names, current_actor.zip(current_move));
            }
            TurnEvent::Damaged { .. } => {
                if let Some(line) = presentation_hp_message_named(e, state, effects, names) { msgs.push(line); }
            }
            _ => {}
        }
    }
    msgs
}

fn append_stat_change(msgs: &mut Vec<String>, event: &TurnEvent<PokeredRules>, state: &EngineState<PokeredRules>, names: Option<&BattleNameContext>, action: Option<(BattlerRef, MoveId)>) {
    if let (Some((actor, move_id)), TurnEvent::StatChanged { target, stat: StatIndex::Attack, .. }) = (action, event) {
        if *target == opp_ref(actor) && super::rage_outcome(actor.side == 0, move_id).is_some() {
            return; // individual attempts were published with the move
        }
    }
    if let Some(line) = stat_change_message(event, state, names) { msgs.push(line); }
}

fn stat_change_message(event: &TurnEvent<PokeredRules>, state: &EngineState<PokeredRules>, names: Option<&BattleNameContext>) -> Option<String> {
    let TurnEvent::StatChanged { target, stat, delta } = event else { return None; };
    if *delta == 0 { return None; }
    let name = display_name_named(state, *target, names);
    let verb = match *delta { d if d >= 2 => "greatly rose", 1 => "rose", -1 => "fell", _ => "greatly fell" };
    Some(format!("{name}'s {} {verb}!", stat_display(*stat)))
}

/// Narration boundaries for HP changes outside an executed move.
pub(crate) fn presentation_hp_message(event: &TurnEvent<PokeredRules>, state: &EngineState<PokeredRules>, effects: &[EffectState<PokeredRules>]) -> Option<String> {
    presentation_hp_message_named(event, state, effects, None)
}

pub(crate) fn presentation_hp_message_named(event: &TurnEvent<PokeredRules>, state: &EngineState<PokeredRules>, effects: &[EffectState<PokeredRules>], names: Option<&BattleNameContext>) -> Option<String> {
    match event {
        TurnEvent::Blocked { actor } if blocked_action_is_silent(effects, *actor) => None,
        TurnEvent::Blocked { actor } => match blocked_action_reason(effects, *actor) {
            Some(crate::battle::CannotMoveReason::WontObeySelfHit) => {
                Some("It hurt itself in\nits confusion!".to_string())
            }
            Some(crate::battle::CannotMoveReason::IgnoredOrders) => {
                Some(format!("{}\nignored orders!", display_name_named(state, *actor, names)))
            }
            _ => Some(format!("{} {}",display_name_named(state,*actor,names),blocked_reason(state,effects,*actor))),
        },
        TurnEvent::Damaged { target, cause: Some(cause), .. } => {
            let name=display_name_named(state,*target,names);
            match cause {
                HpChangeCause::Status(LegacyStatus::Poison) | HpChangeCause::Volatile(PokeVolatile::Toxic { .. }) => Some(format!("{name} is hurt by POISON!")),
                HpChangeCause::Status(LegacyStatus::Burn) => Some(format!("{name} is hurt by its BURN!")),
                HpChangeCause::Volatile(PokeVolatile::LeechSeed) => Some(format!("{name}'s\nHEALTH is sapped\nby LEECH SEED!")),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Gen-1 battle-text name for a stat stage.
fn stat_display(stat: StatIndex) -> &'static str {
    match stat {
        StatIndex::Attack => "ATTACK",
        StatIndex::Defense => "DEFENSE",
        StatIndex::Speed => "SPEED",
        StatIndex::Special => "SPECIAL",
        StatIndex::Accuracy => "ACCURACY",
        StatIndex::Evasion => "EVASIVENESS",
    }
}

// ── legacy BattleState ↔ engine EngineState adapter ─────────────────────────
//
// The live loop's source of truth is the legacy `BattleState` (active mons +
// status1/2/3 flags). Each turn it is converted to an `EngineState` + the volatile
// arena, run through `StackDriver`, then written back. Lock-in state
// (Bide/Thrash/Fly/Rage/trapping/recharge) is rebuilt from the legacy flags into
// `PokeVolatile` by `build_volatiles` and persisted again by `write_party`.

const ADAPTER_ID_BASE: u32 = 0x70_000;

fn legacy_status_opt(p: &Pokemon) -> Option<LegacyStatus> {
    match p.status {
        LegacyStatus::None => None,
        s => Some(s),
    }
}

/// One side's active mon → an engine battler (hp/max_hp/level/stats/moves + status
/// + stat stages).
fn engine_active(party: &LegacyParty) -> EngineBattler<PokeredRules> {
    let mon = party.active_mon();
    let mut b = engine_from_pokemon(mon);
    b.status = legacy_status_opt(mon);
    b.resources.set(super::RES_SELECTED_SLOT, party.selected_move_index as u16, 4);
    b.resources.set(super::RES_DV0, mon.dv_bytes[0] as u16, 255);
    b.resources.set(super::RES_DV1, mon.dv_bytes[1] as u16, 255);
    let catch_rate = party.transform_catch_rate.unwrap_or_else(|| mon.effective_catch_rate());
    b.resources.set(super::RES_CATCH_RATE, catch_rate as u16, 255);
    super::bind_types(&mut b, (party.conversion_type1.unwrap_or(mon.type1), party.conversion_type2.unwrap_or(mon.type2)));
    bind_working_pp(&mut b, mon);
    let ss = &party.stat_stages;
    b.stat_stages.set(StatIndex::Attack, ss.attack);
    b.stat_stages.set(StatIndex::Defense, ss.defense);
    b.stat_stages.set(StatIndex::Speed, ss.speed);
    b.stat_stages.set(StatIndex::Special, ss.special);
    b.stat_stages.set(StatIndex::Accuracy, ss.accuracy);
    b.stat_stages.set(StatIndex::Evasion, ss.evasion);
    b
}

/// Refresh Disable's packed working view from the canonical active Pokemon.
/// These bytes never replace the engine's ordinary PP quantities or its costs.
pub(in crate::battle) fn bind_working_pp(b: &mut EngineBattler<PokeredRules>, mon: &Pokemon) {
    for slot in 0..4 {
        let packed = (mon.pp[slot] & 0x3f) | ((mon.pp_ups[slot] & 3) << 6);
        b.resources.set(super::RES_PP_BASE + slot as u16, packed as u16, 255);
    }
}

/// Legacy status1/2/3 flags + counters → `PokeVolatile` arena entries on `host`.
fn build_volatiles(party: &LegacyParty, host: BattlerRef, out: &mut Vec<EffectState<PokeredRules>>, next: &mut u32) {
    let mut push = |out: &mut Vec<EffectState<PokeredRules>>, kind: PokeVolatile| {
        out.push(EffectState { id: EffectId(*next), host, effect_order: *next as u64, kind });
        *next += 1;
    };
    push(out, PokeVolatile::UsedMove { move_: party.last_move_used });
    if party.has_status2(status2::GETTING_PUMPED) { push(out, PokeVolatile::FocusEnergy); }
    if party.has_status2(status2::USING_X_ACCURACY) { push(out, PokeVolatile::XAccuracy); }
    if party.has_status1(status1::INVULNERABLE) && !party.has_status1(status1::CHARGING_UP) {
        push(out, PokeVolatile::Invulnerable);
    }
    if party.has_status2(status2::HAS_SUBSTITUTE_UP) { push(out, PokeVolatile::SubstituteHp { hp: party.substitute_hp as u16 }); }
    if party.has_status3(status3::HAS_LIGHT_SCREEN_UP) { push(out, PokeVolatile::LightScreen); }
    if party.has_status3(status3::HAS_REFLECT_UP) { push(out, PokeVolatile::Reflect); }
    if party.has_status2(status2::PROTECTED_BY_MIST) { push(out, PokeVolatile::Mist); }
    if party.has_status2(status2::SEEDED) { push(out, PokeVolatile::LeechSeed); }
    if party.has_status1(status1::CONFUSED) { push(out, PokeVolatile::Confused { turns: party.confused_turns_left }); }
    if party.has_status1(status1::FLINCHED) { push(out, PokeVolatile::Flinched); }
    if party.has_status3(status3::BADLY_POISONED) { push(out, PokeVolatile::Toxic { counter: party.toxic_counter }); }
    if party.has_status2(status2::NEEDS_TO_RECHARGE) { push(out, PokeVolatile::Recharge); }
    if party.has_status1(status1::CHARGING_UP) {
        // The charging move is recovered from the persisted `selected_move` (the flag
        // itself stores no move); invulnerability from the INVULNERABLE bit.
        push(out, PokeVolatile::Charging {
            move_: party.selected_move,
            invulnerable: party.has_status1(status1::INVULNERABLE),
        });
    }
    if party.has_status1(status1::THRASHING_ABOUT) {
        // Rampage move recovered from `selected_move`; remaining uses from num_attacks_left.
        push(out, PokeVolatile::LockedMove {
            move_: party.selected_move,
            turns_left: party.num_attacks_left,
            confuse_on_end: true,
        });
    }
    if party.has_status2(status2::USING_RAGE) { push(out, PokeVolatile::Rage); }
    if party.has_status1(status1::USING_TRAPPING_MOVE) {
        push(out, PokeVolatile::Trapping {
            move_: party.selected_move,
            turns_left: party.num_attacks_left,
        });
    }
    if party.has_status1(status1::STORING_ENERGY) {
        push(out, PokeVolatile::Bide {
            turns_left: party.num_attacks_left,
            accumulated: party.bide_accumulated_damage,
        });
    }
    // Conversion: the battle-only type override (never on the persistent Pokémon).
    if let (Some(type1), Some(type2)) = (party.conversion_type1, party.conversion_type2) {
        push(out, PokeVolatile::TypeOverride { type1, type2 });
    }
    // Disable: the disabled move slot (1-based, mirrors the compacted engine `moves`
    // for a gapless moveset — the Gen-1 norm) + its countdown.
    if party.disabled_move > 0 {
        push(out, PokeVolatile::Disable {
            slot: party.disabled_move,
            turns: party.disabled_turns_left,
        });
    }
}

/// Build a fresh engine state + volatile arena FROM the legacy battle state.
pub fn engine_state_from_legacy(
    ls: &LegacyBattleState,
) -> (EngineState<PokeredRules>, Vec<EffectState<PokeredRules>>) {
    let mut player_b = engine_active(&ls.player);
    player_b.resources.set(super::RES_WILD_BATTLE,
        (ls.battle_type == crate::battle::state::BattleType::Wild) as u16, 1);
    let original = ls.player.party_mon(ls.player.active_pokemon_index);
    super::bind_critical_stats(&mut player_b, [original.attack,original.defense,original.speed,original.special]);
    // Badge stat boosts: the player battler's working stats are the boosted
    // `wBattleMon*` copy persisted on the legacy side (see badge_boosts), and
    // the badge context (bits + unmodified stats) rides the battler's resource
    // pool so the stat-stage funnel can re-apply the stat-up glitch in-turn.
    if let Some(boosted) = ls.player.badge_boosted_stats {
        crate::battle::badge_boosts::engine_stats_overlay(&mut player_b, boosted);
    }
    crate::battle::badge_boosts::seed_badge_context(
        &mut player_b,
        if ls.link_battle { 0 } else { ls.player_badges },
        [
            ls.player.unmodified_attack,
            ls.player.unmodified_defense,
            ls.player.unmodified_speed,
            ls.player.unmodified_special,
        ],
    );
    if let Some(working) = ls.player.staged_badge_stats {
        crate::battle::badge_boosts::set_staged_stats(&mut player_b, working);
    } else {
        let stages = [ls.player.stat_stages.attack, ls.player.stat_stages.defense,
            ls.player.stat_stages.speed, ls.player.stat_stages.special];
        let mon = ls.player.active_mon();
        let raw = [mon.attack, mon.defense, mon.speed, mon.special];
        let badges = if ls.link_battle { 0 } else { ls.player_badges };
        let working = crate::battle::badge_boosts::initial_working_stats(raw, stages,
            ls.player.active_mon().status, badges);
        crate::battle::badge_boosts::set_staged_stats(&mut player_b, working);
    }
    let mut enemy_b = engine_active(&ls.enemy);
    let enemy_original = ls.enemy.party_mon(ls.enemy.active_pokemon_index);
    let critical = if ls.link_battle || !ls.enemy.has_status3(status3::TRANSFORMED) {
        [enemy_original.attack,enemy_original.defense,enemy_original.speed,enemy_original.special]
    } else { super::enemy_critical_stats(&enemy_b) };
    super::bind_critical_stats(&mut enemy_b, critical);
    crate::battle::badge_boosts::set_unmodified_stats(&mut enemy_b,
        [ls.enemy.unmodified_attack,ls.enemy.unmodified_defense,ls.enemy.unmodified_speed,ls.enemy.unmodified_special]);
    if let Some(working) = ls.enemy.staged_badge_stats {
        crate::battle::badge_boosts::set_staged_stats(&mut enemy_b, working);
    } else {
        let stages = [ls.enemy.stat_stages.attack, ls.enemy.stat_stages.defense,
            ls.enemy.stat_stages.speed, ls.enemy.stat_stages.special];
        let mon = ls.enemy.active_mon();
        let raw = [mon.attack, mon.defense, mon.speed, mon.special];
        let working = crate::battle::badge_boosts::initial_working_stats(raw, stages,
            ls.enemy.active_mon().status, 0);
        crate::battle::badge_boosts::set_staged_stats(&mut enemy_b, working);
    }
    enemy_b.resources.set(super::RES_FINITE_PP, ls.link_battle as u16, 1);
    enemy_b.resources.set(super::RES_NPC_STAT_DOWN_MISS, (!ls.link_battle) as u16, 1);
    enemy_b.resources.set(super::RES_HELD_AT_ENTRY,
        (ls.player.has_status1(status1::USING_TRAPPING_MOVE) && ls.player.num_attacks_left > 0) as u16, 1);
    let state = EngineState::new(vec![player_b], vec![enemy_b]);
    let mut effects = Vec::new();
    let mut next = ADAPTER_ID_BASE;
    build_volatiles(&ls.player, BattlerRef::PLAYER, &mut effects, &mut next);
    build_volatiles(&ls.enemy, BattlerRef::OPPONENT, &mut effects, &mut next);
    effects.push(EffectState { id: EffectId(next), host: BattlerRef::PLAYER,
        effect_order: next as u64, kind: PokeVolatile::SharedDamage { amount: ls.damage } });
    (state, effects)
}

fn write_party(party: &mut LegacyParty, b: &EngineBattler<PokeredRules>, effects: &[EffectState<PokeredRules>], host: BattlerRef) {
    party.staged_badge_stats = crate::battle::badge_boosts::staged_stats(b);
    {
        let mon = party.active_mon_mut();
        mon.hp = b.hp.min(mon.max_hp);
        mon.status = b.status.unwrap_or(LegacyStatus::None);
    }
    // Persist the player's working stats (with any in-turn stat-up-glitch
    // re-applications) back onto the legacy badge-boost copy (badge_boosts).
    if host == BattlerRef::PLAYER {
        party.badge_boosted_stats = Some(crate::battle::badge_boosts::engine_stats_snapshot(b));
    }
    let g = |s: StatIndex| b.stat_stages.get(s).copied().unwrap_or(0);
    let ss = &mut party.stat_stages;
    ss.attack = g(StatIndex::Attack);
    ss.defense = g(StatIndex::Defense);
    ss.speed = g(StatIndex::Speed);
    ss.special = g(StatIndex::Special);
    ss.accuracy = g(StatIndex::Accuracy);
    ss.evasion = g(StatIndex::Evasion);
    // Transform: persist the copied identity into the legacy Pokémon exactly ONCE
    // (the Transformed marker is present only on the Transform turn — it is never
    // re-created by build_volatiles). Keep the original party identity separately
    // for switching, experience and settlement. On later turns the battle copy's
    // moves/PP remain intact until the original party identity is restored.
    if effects.iter().any(|e| e.host == host && matches!(e.kind, PokeVolatile::Transformed)) {
        party.preserve_original_identity();
        let (t1, t2) = get_base_stats(b.species)
            .map(|bs| (bs.type1, bs.type2))
            .unwrap_or((PokemonType::Normal, PokemonType::Normal));
        let mut moves4 = [MoveId::None; 4];
        for (i, m) in b.moves.iter().take(4).enumerate() {
            moves4[i] = *m;
        }
        let mon = party.active_mon_mut();
        mon.species = b.species;
        mon.dv_bytes = [b.resources.current(super::RES_DV0).unwrap_or(255) as u8, b.resources.current(super::RES_DV1).unwrap_or(255) as u8];
        mon.attack = b.stats.get(StatIndex::Attack).copied().unwrap_or(mon.attack);
        mon.defense = b.stats.get(StatIndex::Defense).copied().unwrap_or(mon.defense);
        mon.speed = b.stats.get(StatIndex::Speed).copied().unwrap_or(mon.speed);
        mon.special = b.stats.get(StatIndex::Special).copied().unwrap_or(mon.special);
        mon.type1 = t1;
        mon.type2 = t2;
        mon.moves = moves4;
        // Use the same copy that in-turn Disable already observed.
        mon.pp = core::array::from_fn(|i| {
            (b.resources.current(super::RES_PP_BASE + i as u16).unwrap_or(0) as u8) & 0x3f
        });
        // Transform writes packed PP byte 5: the copied working slots have no PP Ups.
        mon.pp_ups = [0; 4];
        let raw = crate::battle::badge_boosts::unmodified_stats(b);
        party.unmodified_attack = raw[0]; party.unmodified_defense = raw[1];
        party.unmodified_speed = raw[2]; party.unmodified_special = raw[3];
        party.transform_catch_rate = b.resources.current(super::RES_CATCH_RATE).map(|v| v as u8);
        party.set_status3(status3::TRANSFORMED);
    }
    if effects.iter().any(|e| e.host == host && matches!(e.kind, PokeVolatile::Mimicked)) {
        party.preserve_original_identity();
        let mon = party.active_mon_mut();
        for (slot, m) in b.moves.iter().take(4).enumerate() { mon.moves[slot] = *m; }
    }
    // Volatiles → flags: clear the adapter-managed flags, then re-derive from the arena.
    party.clear_status1(status1::CONFUSED | status1::FLINCHED | status1::CHARGING_UP | status1::INVULNERABLE | status1::THRASHING_ABOUT | status1::USING_TRAPPING_MOVE | status1::STORING_ENERGY);
    party.clear_status2(status2::USING_X_ACCURACY | status2::GETTING_PUMPED | status2::HAS_SUBSTITUTE_UP | status2::PROTECTED_BY_MIST | status2::SEEDED | status2::NEEDS_TO_RECHARGE | status2::USING_RAGE);
    party.clear_status3(status3::HAS_LIGHT_SCREEN_UP | status3::HAS_REFLECT_UP | status3::BADLY_POISONED);
    // Conversion + Disable ride scalar fields, not status bits, so clear them here and
    // re-derive from the arena below — a removed/expired volatile then clears its field.
    party.conversion_type1 = None;
    party.conversion_type2 = None;
    party.disabled_move = 0;
    party.disabled_turns_left = 0;
    for e in effects.iter().filter(|e| e.host == host) {
        match e.kind {
            PokeVolatile::UsedMove { move_ } => party.last_move_used = move_,
            PokeVolatile::DisobeyedMove { resolved, slot } => {
                party.selected_move = resolved;
                party.selected_move_index = slot;
            }
            PokeVolatile::CalledMove { resolved, .. } => party.selected_move = resolved,
            PokeVolatile::FocusEnergy => party.set_status2(status2::GETTING_PUMPED),
            PokeVolatile::XAccuracy => party.set_status2(status2::USING_X_ACCURACY),
            PokeVolatile::Invulnerable => party.set_status1(status1::INVULNERABLE),
            PokeVolatile::Substitute => party.set_status2(status2::HAS_SUBSTITUTE_UP),
            PokeVolatile::SubstituteHp { hp } => {
                party.set_status2(status2::HAS_SUBSTITUTE_UP);
                party.substitute_hp = hp.min(255) as u8;
            }
            PokeVolatile::LightScreen => party.set_status3(status3::HAS_LIGHT_SCREEN_UP),
            PokeVolatile::Reflect => party.set_status3(status3::HAS_REFLECT_UP),
            PokeVolatile::Mist => party.set_status2(status2::PROTECTED_BY_MIST),
            PokeVolatile::LeechSeed => party.set_status2(status2::SEEDED),
            PokeVolatile::Confused { turns } => {
                party.set_status1(status1::CONFUSED);
                party.confused_turns_left = turns;
            }
            PokeVolatile::Flinched => party.set_status1(status1::FLINCHED),
            PokeVolatile::Toxic { counter } => {
                party.set_status3(status3::BADLY_POISONED);
                party.toxic_counter = counter;
            }
            PokeVolatile::Recharge => party.set_status2(status2::NEEDS_TO_RECHARGE),
            PokeVolatile::Charging { invulnerable, .. } => {
                party.set_status1(status1::CHARGING_UP);
                if invulnerable {
                    party.set_status1(status1::INVULNERABLE);
                }
            }
            PokeVolatile::LockedMove { turns_left, .. } => {
                party.set_status1(status1::THRASHING_ABOUT);
                party.num_attacks_left = turns_left;
            }
            PokeVolatile::LockEnded => party.num_attacks_left = 0,
            PokeVolatile::BideEnded { .. } => {
                party.num_attacks_left = 0;
                party.bide_accumulated_damage = 0;
            }
            PokeVolatile::Rage => party.set_status2(status2::USING_RAGE),
            PokeVolatile::Trapping { turns_left, .. } => {
                // CheckNumAttacksLeft clears trapping after both actors finish.
                if turns_left > 0 { party.set_status1(status1::USING_TRAPPING_MOVE); }
                party.num_attacks_left = turns_left;
            }
            PokeVolatile::Bide { turns_left, accumulated } => {
                party.set_status1(status1::STORING_ENERGY);
                party.num_attacks_left = turns_left;
                party.bide_accumulated_damage = accumulated;
            }
            PokeVolatile::TypeOverride { type1, type2 } => {
                party.conversion_type1 = Some(type1);
                party.conversion_type2 = Some(type2);
            }
            PokeVolatile::Disable { slot, turns } => {
                party.disabled_move = slot;
                party.disabled_turns_left = turns;
            }
            _ => {}
        }
    }
}

/// Write the post-turn engine state (hp / status / stat stages / volatiles) back to
/// the legacy battle state (the loop's source of truth for the UI + faint checks).
pub fn apply_engine_to_legacy(
    ls: &mut LegacyBattleState,
    state: &EngineState<PokeredRules>,
    effects: &[EffectState<PokeredRules>],
) {
    ls.escaped = super::escape_succeeded(effects);
    write_party(&mut ls.player, &state.player_battlers[0], effects, BattlerRef::PLAYER);
    write_party(&mut ls.enemy, &state.opponent_battlers[0], effects, BattlerRef::OPPONENT);
    if let Some(amount) = effects.iter().find_map(|entry| match entry.kind {
        PokeVolatile::SharedDamage { amount } => Some(amount), _ => None,
    }) { ls.damage = amount; }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rng_and_effectiveness_work() {
        let mut r = RandBattleRng;
        let _ = r.next_u8(); // does not panic
        use PokemonType as T;
        assert_eq!(effectiveness_category(T::Ground, T::Electric, T::Electric), Effectiveness::SuperEffective);
        assert_eq!(effectiveness_category(T::Normal, T::Normal, T::Normal), Effectiveness::Normal);
    }

    #[test]
    fn dual_type_narration_uses_original_last_matching_chart_entry() {
        use crate::battle::state::{new_battle_state, BattleType};
        use crate::pokemon::stats::create_pokemon_with_moves;
        use pokered_data::species::Species;
        for (move_id, defender, expected) in [
            (MoveId::IceBeam, Species::Gyarados, "It's super effective!"),
            (MoveId::Flamethrower, Species::Dewgong, "It's not very effective..."),
            (MoveId::Sludge, Species::Venusaur, "It's not very effective..."),
            (MoveId::Earthquake, Species::Venomoth, "It's super effective!"),
        ] {
            let mon = |species| create_pokemon_with_moves(species, 30, [0x99, 0x88],
                [move_id, MoveId::None, MoveId::None, MoveId::None]).unwrap();
            let legacy = new_battle_state(BattleType::Wild, vec![mon(Species::Mew)], vec![mon(defender)]);
            let (state, effects) = engine_state_from_legacy(&legacy);
            let stats = get_base_stats(defender).unwrap();
            assert_eq!(effectiveness_category(move_data(move_id).move_type, stats.type1, stats.type2),
                Effectiveness::Normal, "these examples deal neutral damage");
            let mut log = TurnLog::new();
            log.push(TurnEvent::MoveUsed {actor: BattlerRef::PLAYER, move_: move_id});
            log.push(TurnEvent::Damaged {target: BattlerRef::OPPONENT, amount: 1, cause: None});
            let text = translate_turn(&log, &state, &effects);
            assert!(text.iter().any(|line| line == expected), "{move_id:?} vs {defender:?}: {text:?}");
        }
    }

    #[test]
    fn fixed_damage_does_not_gain_a_type_effectiveness_caption() {
        use crate::battle::state::{new_battle_state, BattleType};
        use crate::pokemon::stats::create_pokemon_with_moves;
        use pokered_data::species::Species;
        let mon=|species| create_pokemon_with_moves(species,30,[0x99,0x88],
            [MoveId::SeismicToss,MoveId::None,MoveId::None,MoveId::None]).unwrap();
        let legacy=new_battle_state(BattleType::Wild,vec![mon(Species::Mew)],vec![mon(Species::Snorlax)]);
        let (state,effects)=engine_state_from_legacy(&legacy);
        let mut log=TurnLog::new();
        log.push(TurnEvent::MoveUsed {actor:BattlerRef::PLAYER,move_:MoveId::SeismicToss});
        log.push(TurnEvent::Damaged {target:BattlerRef::OPPONENT,amount:30,cause:None});
        let text=translate_turn(&log,&state,&effects);
        assert!(!text.iter().any(|line|line.contains("effective")),"{text:?}");
    }

    #[test]
    fn move_announcement_wording() {
        assert_eq!(
            move_announcement("PIKACHU", "Enemy RATTATA", "TACKLE", true, false, Effectiveness::SuperEffective, None),
            vec!["PIKACHU used TACKLE!", "Critical hit!", "It's super effective!"]
        );
        assert_eq!(
            move_announcement("SNORLAX", "Enemy RATTATA", "TACKLE", false, false, Effectiveness::Normal, Some("is fast asleep!")),
            vec!["SNORLAX is fast asleep!"]
        );
    }

    #[test]
    fn zero_effectiveness_failure_precedes_miss_and_critical_text() {
        assert_eq!(
            move_announcement("PIKACHU", "MOLE", "THUNDERSHOCK", true, true, Effectiveness::NoEffect, None),
            vec!["PIKACHU used THUNDERSHOCK!", "It doesn't affect\nMOLE!"]
        );
    }

    #[test]
    fn secondary_effect_text_lines() {
        use crate::battle::state::{new_battle_state, BattleType};
        use pokered_data::species::Species;
        let mk = |sp| {
            crate::pokemon::stats::create_pokemon_with_moves(
                sp,
                30,
                [0xFF, 0xFF],
                [MoveId::Tackle, MoveId::None, MoveId::None, MoveId::None],
            )
            .unwrap()
        };
        let ls =
            new_battle_state(BattleType::Wild, vec![mk(Species::Pikachu)], vec![mk(Species::Snorlax)]);
        let (state, _fx) = engine_state_from_legacy(&ls);

        let mut log = TurnLog::new();
        log.push(TurnEvent::StatusInflicted {
            target: BattlerRef::OPPONENT,
            status: LegacyStatus::Poison,
        });
        log.push(TurnEvent::StatChanged {
            target: BattlerRef::PLAYER,
            stat: StatIndex::Attack,
            delta: 2,
        });
        log.push(TurnEvent::StatChanged {
            target: BattlerRef::OPPONENT,
            stat: StatIndex::Speed,
            delta: -1,
        });
        log.push(TurnEvent::StatusCured {
            target: BattlerRef::PLAYER,
            status: LegacyStatus::Sleep(0),
        });

        let text = translate_turn(&log, &state, &[]);
        assert!(text.iter().any(|l| l.contains("was poisoned!")), "{text:?}");
        assert!(text.iter().any(|l| l.contains("ATTACK greatly rose!")), "{text:?}");
        assert!(text.iter().any(|l| l.contains("SPEED fell!")), "{text:?}");
        assert!(text.iter().any(|l| l.contains("woke up!")), "{text:?}");
    }

    #[test]
    fn adapter_round_trips_state_and_volatiles() {
        use crate::battle::state::{new_battle_state, BattleType};
        use pokered_data::species::Species;
        let mk = |sp| {
            crate::pokemon::stats::create_pokemon_with_moves(
                sp, 30, [0xFF, 0xFF],
                [MoveId::Tackle, MoveId::None, MoveId::None, MoveId::None],
            ).unwrap()
        };
        let mut ls = new_battle_state(BattleType::Wild, vec![mk(Species::Pikachu)], vec![mk(Species::Snorlax)]);
        ls.player.active_mon_mut().hp = 40;
        ls.player.active_mon_mut().status = LegacyStatus::Burn;
        ls.player.stat_stages.attack = 2;
        ls.player.set_status1(status1::CONFUSED);
        ls.player.confused_turns_left = 3;
        ls.player.set_status2(status2::GETTING_PUMPED);
        ls.player.set_status2(status2::NEEDS_TO_RECHARGE);
        ls.enemy.set_status2(status2::HAS_SUBSTITUTE_UP);
        ls.enemy.substitute_hp = 22;
        ls.enemy.set_status3(status3::BADLY_POISONED);
        ls.enemy.toxic_counter = 2;
        ls.enemy.set_status1(status1::CHARGING_UP);
        ls.enemy.set_status1(status1::INVULNERABLE);
        ls.enemy.selected_move = MoveId::Fly;

        // legacy → engine reflects hp/status/stage + volatiles.
        let (state, effects) = engine_state_from_legacy(&ls);
        assert_eq!(state.player_battlers[0].hp, 40);
        assert_eq!(state.player_battlers[0].status, Some(LegacyStatus::Burn));
        assert_eq!(state.player_battlers[0].stat_stages.get(StatIndex::Attack).copied(), Some(2));
        assert!(effects.iter().any(|e| e.host == BattlerRef::PLAYER && matches!(e.kind, PokeVolatile::Confused { turns: 3 })));
        assert!(effects.iter().any(|e| e.host == BattlerRef::PLAYER && matches!(e.kind, PokeVolatile::FocusEnergy)));
        assert!(effects.iter().any(|e| e.host == BattlerRef::PLAYER && matches!(e.kind, PokeVolatile::Recharge)));
        assert!(effects.iter().any(|e| e.host == BattlerRef::OPPONENT && matches!(e.kind, PokeVolatile::SubstituteHp { hp: 22 })));
        assert!(effects.iter().any(|e| e.host == BattlerRef::OPPONENT && matches!(e.kind, PokeVolatile::Toxic { counter: 2 })));
        assert!(effects.iter().any(|e| e.host == BattlerRef::OPPONENT && matches!(e.kind, PokeVolatile::Charging { move_: MoveId::Fly, invulnerable: true })));

        // engine → a FRESH legacy state preserves everything (the round-trip).
        let mut ls2 = new_battle_state(BattleType::Wild, vec![mk(Species::Pikachu)], vec![mk(Species::Snorlax)]);
        apply_engine_to_legacy(&mut ls2, &state, &effects);
        assert_eq!(ls2.player.active_mon().hp, 40);
        assert_eq!(ls2.player.active_mon().status, LegacyStatus::Burn);
        assert_eq!(ls2.player.stat_stages.attack, 2);
        assert!(ls2.player.has_status1(status1::CONFUSED) && ls2.player.confused_turns_left == 3);
        assert!(ls2.player.has_status2(status2::GETTING_PUMPED));
        assert!(ls2.player.has_status2(status2::NEEDS_TO_RECHARGE));
        assert!(ls2.enemy.has_status2(status2::HAS_SUBSTITUTE_UP) && ls2.enemy.substitute_hp == 22);
        assert!(ls2.enemy.has_status3(status3::BADLY_POISONED) && ls2.enemy.toxic_counter == 2);
        assert!(ls2.enemy.has_status1(status1::CHARGING_UP) && ls2.enemy.has_status1(status1::INVULNERABLE));
    }

    /// Transform persists the copied identity into the legacy Pokémon exactly ONCE:
    /// species/moves/PP land on the Transform turn, and a later no-marker turn leaves
    /// them alone (PP depletes normally — the PP-reset trap is avoided).
    #[test]
    fn transform_persists_identity_once() {
        use super::super::{clear_current_moves, install_canonical, set_current_move};
        use crate::battle::state::{new_battle_state, status3, BattleType};
        use dotzuki_engine::battle::{rng::ScriptedRng, stack::StackDriver, BattleAction};
        use pokered_data::species::Species;
        let mk = |sp, move_| {
            crate::pokemon::stats::create_pokemon_with_moves(
                sp, 30, [0xFF, 0xFF],
                [move_, MoveId::None, MoveId::None, MoveId::None],
            ).unwrap()
        };
        let mut ls = new_battle_state(
            BattleType::Wild,
            vec![mk(Species::Ditto, MoveId::Transform)],
            vec![mk(Species::Tauros, MoveId::Tackle)],
        );

        // Obtain the complete poststate, including packed PP, from the actual
        // Transform handler rather than fabricating only its identity/marker.
        let (mut state, mut effects) = engine_state_from_legacy(&ls);
        install_canonical();
        clear_current_moves();
        set_current_move(BattlerRef::PLAYER, *MoveData::get(MoveId::Transform).unwrap());
        let mut rng = ScriptedRng::new(vec![0]);
        StackDriver::execute_turn_logged(
            &PokeredRules,
            &mut state,
            &mut effects,
            [BattleAction::Fight { move_: MoveId::Transform }, BattleAction::Nothing],
            &mut rng,
        );
        apply_engine_to_legacy(&mut ls, &state, &effects);
        assert_eq!(ls.player.active_mon().species, Species::Tauros, "species copied");
        assert_eq!(ls.player.active_mon().pp, [5, 0, 0, 0], "only copied known slots get 5 PP");
        assert!(ls.player.has_status3(status3::TRANSFORMED), "TRANSFORMED bit set");

        // Deplete a PP; a later turn WITHOUT the marker must NOT reset it or the copy.
        ls.player.active_mon_mut().pp[0] = 3;
        let (state2, _fx) = engine_state_from_legacy(&ls);
        apply_engine_to_legacy(&mut ls, &state2, &[]);
        assert_eq!(ls.player.active_mon().pp[0], 3, "PP not reset on a later (no-marker) turn");
        assert_eq!(ls.player.active_mon().species, Species::Tauros, "transformed species persists");
    }
}

#[cfg(test)]
mod catch_byte_tests {
    use super::*;
    use pokered_data::species::Species;
    use crate::battle::state::{new_battle_state, BattleType};
    use dotzuki_engine::battle::stack::StackDriver;
    use dotzuki_engine::battle::BattleAction;
    #[test]
    fn catch_byte_actual_transform_copies_target_saved_value_and_keeps_party_identity() {
        for value in [0, 173] {
            super::super::install_canonical();
            super::super::set_current_move(BattlerRef::PLAYER, *MoveData::get(MoveId::Transform).unwrap());
            super::super::set_current_move(BattlerRef::OPPONENT, *MoveData::get(MoveId::Splash).unwrap());
            let mut target = crate::pokemon::stats::create_pokemon_with_moves(
                Species::Magikarp,
                30,
                [255, 255],
                [MoveId::Splash, MoveId::None, MoveId::None, MoveId::None],
            )
            .unwrap();
            target.catch_rate = Some(value);
            let ditto = crate::pokemon::stats::create_pokemon_with_moves(
                Species::Ditto,
                30,
                [255, 255],
                [MoveId::Transform, MoveId::None, MoveId::None, MoveId::None],
            )
            .unwrap();
            let mut legacy = new_battle_state(BattleType::Wild, vec![ditto], vec![target]);
            let (mut engine, mut effects) = engine_state_from_legacy(&legacy);
            let mut rng = StdBattleRng::from_seed(42);
            StackDriver::execute_turn_logged(
                &PokeredRules,
                &mut engine,
                &mut effects,
                [
                    BattleAction::Fight {
                        move_: MoveId::Transform,
                    },
                    BattleAction::Fight {
                        move_: MoveId::Splash,
                    },
                ],
                &mut rng,
            );
            apply_engine_to_legacy(&mut legacy, &engine, &effects);
            assert_eq!(legacy.player.transform_catch_rate, Some(value));
            assert_eq!(legacy.player.party_mon(0).catch_rate, Some(35));
        }
    }
}

/// Typed producer used both for the page metadata and the text, before localization.
pub(crate) fn faint_caption(
    cue: crate::battle::FaintCue,
    state: &EngineState<PokeredRules>,
    names: Option<&BattleNameContext>,
) -> String {
    use crate::battle::FaintSide;
    cue.text.map(|side| {
        let who = if side == FaintSide::Player { BattlerRef::PLAYER } else { BattlerRef::OPPONENT };
        format!("{} fainted!", display_name_named(state, who, names))
    }).unwrap_or_default()
}

#[cfg(test)]
mod physical_slot_tests {
    use super::*;
    use crate::battle::state::{new_battle_state, BattleType};
    use dotzuki_engine::battle::rng::ScriptedRng;
    use dotzuki_engine::battle::stack::StackDriver;
    use dotzuki_engine::battle::{BattleAction, BattleProvider};
    use pokered_data::species::Species;

    fn mon(species: Species, moves: [MoveId; 4]) -> Pokemon {
        crate::pokemon::stats::create_pokemon_with_moves(species, 40, [0x9a, 0x78], moves)
            .unwrap()
    }

    fn resolve(
        legacy: &mut LegacyBattleState,
        player_move: MoveId,
        enemy_move: MoveId,
        bytes: Vec<u8>,
    ) -> (EngineState<PokeredRules>, Vec<EffectState<PokeredRules>>, usize) {
        super::super::install_canonical();
        super::super::clear_current_moves();
        super::super::clear_last_move_live();
        super::super::set_current_move(BattlerRef::PLAYER, *MoveData::get(player_move).unwrap());
        super::super::set_current_move(BattlerRef::OPPONENT, *MoveData::get(enemy_move).unwrap());
        let (mut engine, mut effects) = engine_state_from_legacy(legacy);
        let mut rng = ScriptedRng::new(bytes);
        StackDriver::execute_turn_logged(
            &PokeredRules,
            &mut engine,
            &mut effects,
            [
                BattleAction::Fight { move_: player_move },
                BattleAction::Fight { move_: enemy_move },
            ],
            &mut rng,
        );
        apply_engine_to_legacy(legacy, &engine, &effects);
        (engine, effects, rng.consumed())
    }

    #[test]
    fn physical_slot_adapter_preserves_four_entries_and_packed_pp() {
        use MoveId::*;
        for moves in [
            [Growl, None, None, None],
            [Growl, Tackle, None, None],
            [Growl, Tackle, Splash, Mimic],
            [None, None, None, Transform],
            [Growl, None, Mimic, None],
            [None; 4],
        ] {
            let mut player = mon(Species::Pikachu, moves);
            player.pp = core::array::from_fn(|i| if moves[i] == None { 0 } else { 7 + i as u8 });
            player.pp_ups = core::array::from_fn(|i| if moves[i] == None { 0 } else { i as u8 });
            let mut legacy = new_battle_state(
                BattleType::Wild,
                vec![player.clone()],
                vec![mon(Species::Magikarp, [Splash, None, None, None])],
            );
            legacy.player.selected_move_index = 3;
            let (engine, effects) = engine_state_from_legacy(&legacy);
            let active = &engine.player_battlers[0];
            assert_eq!(active.moves.as_slice(), &moves, "physical layout {moves:?}");
            assert_eq!(active.resources.current(super::super::RES_SELECTED_SLOT), Some(3));
            for i in 0..4 {
                let expected = ((player.pp[i] & 0x3f) | ((player.pp_ups[i] & 3) << 6)) as u16;
                assert_eq!(
                    active.resources.current(super::super::RES_PP_BASE + i as u16),
                    Some(expected),
                    "slot {i} packed working PP",
                );
            }
            apply_engine_to_legacy(&mut legacy, &engine, &effects);
            let roundtrip = legacy.player.active_mon();
            assert_eq!(roundtrip.moves, player.moves);
            assert_eq!(roundtrip.pp, player.pp);
            assert_eq!(roundtrip.pp_ups, player.pp_ups);
            assert_eq!(roundtrip.dv_bytes, player.dv_bytes);
        }
    }

    #[test]
    fn physical_slot_generic_fallback_selects_first_known_or_tackle() {
        use MoveId::*;
        for (moves, expected) in [
            ([Growl, None, None, None], Growl),
            ([None, None, None, Transform], Transform),
            ([None, Growl, None, Tackle], Growl),
            ([None; 4], Tackle),
        ] {
            let player = engine_from_pokemon(&mon(Species::Pikachu, moves));
            let state = EngineState::new(vec![], vec![]);
            assert_eq!(PokeredRules.select_move(&player, &state), expected);
        }
    }

    #[test]
    fn physical_slot_disable_rejects_blank_draws_and_keeps_fourth_slot() {
        use MoveId::*;
        let mut player = mon(Species::Pikachu, [None, None, None, Growl]);
        player.pp = [0, 0, 0, 7];
        player.pp_ups = [0, 0, 0, 3];
        let original = player.clone();
        let mut legacy = new_battle_state(
            BattleType::Wild,
            vec![player],
            vec![mon(Species::Slowpoke, [Disable, None, None, None])],
        );
        legacy.player.selected_move_index = 3;
        let (_, effects, draws) = resolve(&mut legacy, Growl, Disable, vec![0, 0, 0, 3, 5]);
        assert!(effects.iter().any(|e| e.host == BattlerRef::PLAYER
            && matches!(e.kind, PokeVolatile::Disable { slot: 4, turns: 6 })));
        assert_eq!(draws, 5, "blank rejection draws cannot be compacted away");
        assert_eq!(legacy.player.disabled_move, 4);
        assert_eq!(legacy.player.active_mon().moves, original.moves);
        assert_eq!(legacy.player.active_mon().pp, original.pp);
        assert_eq!(legacy.player.active_mon().pp_ups, original.pp_ups);
    }

    #[test]
    fn physical_slot_mimic_uses_selected_duplicate_slot_and_preserves_identity() {
        use MoveId::*;
        let mut player = mon(Species::Pikachu, [Mimic, None, Mimic, None]);
        player.pp = [7, 0, 9, 0];
        player.pp_ups = [1, 0, 2, 0];
        let original = player.clone();
        let mut legacy = new_battle_state(
            BattleType::Wild,
            vec![player],
            vec![mon(Species::MrMime, [Tackle, Growl, Splash, DefenseCurl])],
        );
        legacy.player.selected_move_index = 2;
        super::super::set_mimic_choice(Some(3), true);
        let (_, effects, _) = resolve(&mut legacy, Mimic, Splash, vec![0; 32]);
        super::super::set_mimic_choice(core::option::Option::None, false);
        assert!(effects.iter().any(|e| e.host == BattlerRef::PLAYER
            && matches!(e.kind, PokeVolatile::Mimicked)));
        assert_eq!(legacy.player.active_mon().moves, [Mimic, None, DefenseCurl, None]);
        assert_eq!(legacy.player.active_mon().pp, original.pp);
        assert_eq!(legacy.player.active_mon().pp_ups, original.pp_ups);
        assert_eq!(legacy.player.party_mon(0), &original);
        legacy.player.restore_original_identity();
        assert_eq!(legacy.player.active_mon(), &original);
    }

    #[test]
    fn physical_slot_transform_keeps_holes_and_initializes_only_known_prefix_pp() {
        use MoveId::*;
        for moves in [
            [Growl, None, None, None],
            [Growl, Splash, None, None],
            [Growl, Tackle, Splash, DefenseCurl],
            [Growl, None, Splash, None],
            [None, Growl, None, Tackle],
        ] {
            let original = mon(Species::Ditto, [Transform, None, None, None]);
            let target = mon(Species::Pikachu, moves);
            let mut legacy = new_battle_state(BattleType::Wild, vec![original.clone()], vec![target]);
            resolve(&mut legacy, Transform, Growl, vec![0; 32]);
            assert_eq!(legacy.player.active_mon().moves, moves, "never slide a later move forward");
            let prefix = moves.iter().take_while(|m| **m != None).count();
            let expected = core::array::from_fn(|i| if i < prefix { 5 } else { 0 });
            assert_eq!(legacy.player.active_mon().pp, expected, "transform.asm stops PP at first None");
            assert_eq!(legacy.player.active_mon().pp_ups, [0; 4]);
            assert_eq!(legacy.player.party_mon(0), &original);
            let (engine, effects) = engine_state_from_legacy(&legacy);
            assert_eq!(engine.player_battlers[0].moves.as_slice(), &moves);
            apply_engine_to_legacy(&mut legacy, &engine, &effects);
            assert_eq!(legacy.player.active_mon().pp, expected, "later adapter passes do not refill PP");
            legacy.player.restore_original_identity();
            assert_eq!(legacy.player.active_mon(), &original);
        }
    }

    #[test]
    fn physical_slot_real_turn_spends_selected_duplicate_pp_only() {
        use crate::battle::{BattlePhase, BattleScreen};
        use MoveId::*;
        let mut player = mon(Species::Pikachu, [Growl, None, Growl, None]);
        player.pp = [7, 0, 9, 0];
        player.pp_ups = [2, 0, 1, 0];
        let original = player.clone();
        let mut screen = BattleScreen::new(true);
        screen.battle_state = Some(new_battle_state(
            BattleType::Wild,
            vec![player],
            vec![mon(Species::Magikarp, [Splash, None, None, None])],
        ));
        screen.phase = BattlePhase::PlayerMenu;
        screen.rng = StdBattleRng::from_seed(42);
        screen.sync_display_from_state();
        screen.execute_turn_with_move(2);
        let state = screen.battle_state.as_ref().unwrap();
        assert_eq!(state.player.selected_move_index, 2);
        assert_eq!(state.player.active_mon().moves, original.moves);
        assert_eq!(state.player.active_mon().pp, [7, 0, 8, 0]);
        assert_eq!(state.player.active_mon().pp_ups, original.pp_ups);
        assert_eq!(state.player.active_mon().dv_bytes, original.dv_bytes);
    }
}
