//! OverworldScreen struct definition, constructors, property methods, and
//! supporting type definitions.
//!
//! The game-loop (`update_frame`) and its helpers live in `update.rs`.

use crate::alloc_prelude::*;
#[cfg(not(target_os = "none"))]
use crate::hash_compat::HashMap;
#[cfg(target_os = "none")]
use crate::hash_compat::HashMap;
use dotzuki_engine::overworld::map_transitions::{
    ConnectionTransition as EngineConnectionTransition,
};
use dotzuki_engine::overworld::{
    MapData as EngineMapData, OverworldState as EngineOverworldState,
    Direction, MovementState, NpcDefinition,
};
use dotzuki_engine::overworld::types::TransportMode;
use dotzuki_engine::trigger_manager::TriggerManager;
use dotzuki_engine::GameData;
use dotzuki_engine::tileset::TilesetTrait;
use dotzuki_engine::overworld::collision::CollisionProvider;
use dotzuki_engine_script::{CutsceneManager, MapScriptConfig, ScriptLoader};
use pokered_data::map_flags::is_city_map;
use pokered_data::maps::MapId;
use pokered_data::music::MusicId;
#[cfg(feature = "script-boa")]
use pokered_data::script_api::PokemonScriptApi;
use pokered_data::tilesets::TilesetId;
use rand::SeedableRng;
use alloc::collections::VecDeque;

use super::forced_bike;
use super::hm_effects;

// Re-export engine types for submodules and tests.
pub use dotzuki_engine::overworld::{
    MapConnection, MapConnections, NpcMovementType, Sign, WarpPoint,
};

// ── Pokémon-specific NPC data ─────────────────────────────────────

/// Pokémon-specific NPC data stored alongside the engine's generic [`NpcDefinition`].
///
/// The engine's `NpcDefinition` contains only generic fields (sprite, position,
/// movement, facing). Game-specific fields like trainer info and item drops
/// are stored here so they can be referenced during NPC interaction and
/// runtime state construction.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PokemonNpcData {
    pub is_trainer: bool,
    pub trainer_class: u8,
    pub trainer_set: u8,
    pub item_id: u8,
    #[serde(default)]
    pub movement_byte2: Option<u8>,
    /// One-shot victory quip shown after this trainer is beaten in a sight or
    /// talk battle (original per-map `TrainerHeader` `TextEndBattle`). `None`
    /// for non-trainers or trainers with no converted text. Sight/talk battles
    /// only — script-driven gym leaders handle their own reward text.
    pub end_battle_text: Option<String>,
}

// ── Type aliases ──────────────────────────────────────────────────

/// Pokémon-specific runtime map data wrapper.
pub type MapData<T = TilesetId> = EngineMapData<MapId, T, MusicId>;

/// Pokémon-specific overworld state wrapper.
pub type OverworldState = EngineOverworldState<MapId>;

/// Resolve the current map's script bindings. The bare-metal
/// `dotzuki-engine-script` loader is intentionally a zero-storage shim, so
/// GBA builds must deserialize the one embedded config they need on entry.
/// Keeping only the current map's config also avoids retaining all 248 JSON
/// configs in EWRAM.
pub(super) fn load_map_script_config(
    script_loader: &ScriptLoader,
    map_key: &str,
) -> MapScriptConfig {
    if let Some(config) = script_loader.get_config(map_key) {
        return config.clone();
    }

    #[cfg(target_os = "none")]
    return pokered_data::embedded_scenes::create_scene_config(map_key).unwrap_or_default();

    #[cfg(not(target_os = "none"))]
    pokered_data::embedded_scenes::get_scene_config(map_key)
        .and_then(|json| match serde_json::from_str(json) {
            Ok(config) => Some(config),
            Err(error) => {
                log::warn!(
                    target: "pokered::overworld",
                    "[SceneLoader] embedded config parse error for {}: {}",
                    map_key,
                    error
                );
                None
            }
        })
        .unwrap_or_default()
}

// ── Overworld SFX Events ──────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverworldSfxEvent {
    None,
    /// SFX_GO_INSIDE — standing on door tile ($0b). home/overworld.asm:PlayMapChangeSound
    GoInside,
    /// SFX_GO_OUTSIDE — non-door warp (stairs, cave). home/overworld.asm:PlayMapChangeSound
    GoOutside,
    /// SFX_COLLISION — bumped into wall. home/overworld.asm:1246,1923
    Collision,
    /// SFX_LEDGE — jumped a ledge. engine/overworld/ledges.asm:53
    Ledge,
    /// SFX_ARROW_TILES — stepped onto a spinner pad (the RLE table trigger,
    /// scripts/RocketHideoutB2F.asm:30 / ViridianGym.asm).
    ArrowTiles,
    /// SFX_PRESS_AB — advance dialogue page. Matches Oak's speech behavior.
    TextAdvance,
}

/// ItemUse's return status separates consumption from menu disposition.
/// Successful REPEL consumes an item but returns to the bag; successful
/// BICYCLE closes the bag without consuming anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldItemUseResult {
    pub consumed: bool,
    pub closes_bag: bool,
}

// ── Overworld Audio Requests (script-driven music/SFX) ────────────

/// Audio requests produced by script effects and map transitions.
/// The app layer reads and drains this queue each frame to dispatch
/// to pokered-audio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverworldAudioRequest {
    /// Play a music track by string ID (e.g. "MUSIC_PALLET_TOWN").
    PlayMusic { music_id: String },
    /// Play an SFX by string ID (e.g. "SFX_STOP_ALL_MUSIC").
    PlaySound { sound_id: String },
    /// Stop all music.
    StopMusic,
    /// Fade out the current music.
    FadeOutMusic,
    /// Play the default map music for the given map (used on warp).
    PlayMapMusic { map: MapId },
    /// Nurse routine restores map music immediately after the healing hold.
    RestoreMapMusic { map: MapId },
    /// PlayDefaultMusic clears the remembered ID and restarts from the beginning.
    RestartMapMusic { map: MapId },
    /// Play a Pokémon cry by species name (script `game.playCry(...)`).
    PlayCry { species: String },
    /// DisplayPokedex dims music to $33 and restores $77 on leaving.
    SetMasterVolume { volume: u8 },
    /// ItemUsePokeFlute: stop map music, play the full channel-3 jingle, then
    /// resume the current transport/map theme only after it finishes.
    PlayPokeFlute { map: MapId },
}

// ── Overworld Game-Data Requests (script-driven bag/money mutations) ─

/// Mutations to the player's persistent game data (bag, money) requested by
/// script effects. `pokered-core` (the overworld) is pure logic and cannot
/// reach `SaveData`, so it enqueues these and the app layer drains + applies
/// them each frame — mirroring the `audio_requests` pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverworldGameDataRequest {
    /// Add `quantity` of the item with the given constant name to the bag.
    GiveItem { item: String, quantity: u8 },
    /// Remove `quantity` of the item with the given constant name from the bag.
    TakeItem { item: String, quantity: u8 },
    /// Add money (capped at the game's maximum).
    GiveMoney { amount: u32 },
    /// Subtract money (saturating at zero).
    TakeMoney { amount: u32 },
    /// Set the badge bit (0..7) in the player's badge bitfield.
    GiveBadge { badge: u8 },
    /// In-game trade: if the party holds `offered`, remove it and add `received`
    /// (nicknamed) at the offered mon's level. No-op if `offered` isn't present.
    TradePokemon {
        offered: String,
        received: String,
        nickname: String,
    },
    /// Add casino coins (capped at the game's 9999 maximum).
    GiveCoins { amount: u16 },
    /// Subtract casino coins (saturating at zero).
    TakeCoins { amount: u16 },
    /// Deposit the party member at `index` into the Day Care (removes it from
    /// the party and stores it off-party in `game_data.daycare`).
    DepositDaycare { index: u8 },
    /// Withdraw the Day Care Pokémon back into the party at its grown level.
    WithdrawDaycare,
    /// Advance the deposited Day Care Pokémon's experience by one overworld
    /// step (no-op if nothing is deposited).
    TickDaycareExp,
    /// Run one out-of-battle poison-damage tick (every 4th overworld step —
    /// `ApplyOutOfBattlePoisonDamage`, engine/events/poison.asm). The frontend
    /// consumer calls `overworld::poison::apply_out_of_battle_poison_damage`.
    PoisonStep,
    /// Mark a city map as visited in `town_visited_flags` (gates the FLY
    /// destination list). Pushed on map load for maps below FIRST_ROUTE_MAP,
    /// mirroring MarkTownVisitedAndLoadToggleableObjects.
    MarkTownVisited { map: MapId },
    /// Record the map blackout/Teleport returns to (`wLastBlackoutMap`).
    /// Pushed on nurse menu acceptance before NeedYourPokemonText
    /// (`SetLastBlackoutMap`, engine/events/set_blackout_map.asm stores
    /// `wLastMap`, the outdoor map the player entered the center from).
    /// The app writes it to
    /// `game_data.last_blackout_map`.
    SetBlackoutMap { map: MapId },
    /// wStatusFlags4 BIT_USED_POKECENTER, set even when treatment is declined.
    MarkPokecenterUsed,
}

// ── Wild Encounter ─────────────────────────────────────────────────

/// Wild encounter data ready to be passed to BattleScreen.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PendingWildEncounter {
    pub species: pokered_data::species::Species,
    pub level: u8,
    /// The Viridian Old-Man catch tutorial (auto-play, guaranteed catch, not kept).
    pub old_man: bool,
    /// A fishing-rod hook (Gen-1 `wMoveMissed = 1` set by `RodResponse`,
    /// item_effects.asm:1872-1873): the battle intro shows "The hooked X
    /// attacked!" (HookedMonAttackedText) instead of "Wild X appeared!".
    pub hooked: bool,
}

/// The engage-intro state (CheckFightingMapTrainers, home/trainers.asm:
/// 129-159): "!" bubble + MEET_* music + the trainer's walk-up, before the
/// battle itself is pended. Same payload as [`PendingTrainerBattle`].
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TrainerEncounterIntro {
    pub trainer_id: String,
    pub npc_index: u8,
    pub end_battle_text: Option<String>,
    pub rival_triplet_base: Option<u8>,
}

/// Trainer battle data ready to be passed to BattleScreen.
/// trainer_id is a string like "OPP_RIVAL1" that maps to a trainer class and party.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PendingTrainerBattle {
    pub trainer_id: String,
    /// NPC index in the overworld npcs list (for marking defeated after win).
    /// May be u8::MAX for script-triggered battles.
    pub npc_index: u8,
    /// The trainer's one-shot post-battle victory quip, if any (see
    /// [`PokemonNpcData::end_battle_text`]). Shown inside the battle victory
    /// sequence, before the prize-money text.
    pub end_battle_text: Option<String>,
    /// For rival battles: the 0-based party index of the triplet's Squirtle
    /// slot (scripts/RivalX `StarterTable` bases). None = the base triplet.
    pub rival_triplet_base: Option<u8>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PendingGivePokemon {
    pub species: pokered_data::species::Species,
    pub level: u8,
    pub nickname: Option<String>,
}

// ── Warp Fade Transition ──────────────────────────────────────────
//
// Mirrors the original game's map transition:
//   1. PlayMapChangeSound → GBFadeOutToBlack (4 palette steps × 8 frames = 32 frames)
//   2. LoadMapData (while screen is black)
//   3. GBFadeInFromWhite (3 palette steps × 8 frames = 24 frames)
//
// During fade, player input is frozen (the original sets wJoyIgnore).

/// Number of frames per fade palette step (matches FADE_DELAY_FRAMES in transition.rs).
pub const WARP_FADE_DELAY: u8 = 8;
/// Fade-out: 4 palette steps (FadePal4→FadePal1).
pub const WARP_FADE_OUT_STEPS: u8 = 4;
/// Fade-in: 3 palette steps (FadePal7→FadePal5 for InFromWhite, or 4 for InFromBlack).
pub const WARP_FADE_IN_STEPS: u8 = 3;

/// Total frames for fade-out phase.
pub const WARP_FADE_OUT_FRAMES: u8 = WARP_FADE_OUT_STEPS * WARP_FADE_DELAY;
/// Total frames for fade-out-to-white phase (GBFadeOutToWhite: 3 steps × 8).
pub const WARP_FADE_OUT_WHITE_FRAMES: u8 = 3 * WARP_FADE_DELAY;
/// Total frames for fade-in phase.
pub const WARP_FADE_IN_FRAMES: u8 = WARP_FADE_IN_STEPS * WARP_FADE_DELAY;

/// Steps granted on entering the Safari Zone (`SAFARI_STEP_COUNT` in the original).
pub const SAFARI_ZONE_STEP_COUNT: u16 = 500;
/// Safari Balls granted on entering the Safari Zone.
pub const SAFARI_ZONE_BALL_COUNT: u8 = 30;
/// Tile the player is dropped on inside the gate after the game ends.
// SafariZoneGameOver selects destination warp index 3, the gate's fourth
// warp at (4, 0). Its LeavingSafariScript talks before the three exit steps.
pub const SAFARI_GATE_RETURN_X: u8 = 4;
pub const SAFARI_GATE_RETURN_Y: u8 = 0;

/// Warp transition visual state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum WarpFadeState {
    /// No warp transition in progress.
    Idle,
    /// Fading screen to black before loading new map.
    FadingOut { frames_remaining: u8 },
    /// Screen is fully black; map data is being swapped this frame.
    BlackScreen,
    /// Fading screen back in after loading new map.
    FadingIn { frames_remaining: u8 },
}

/// Pending warp destination, stored when a warp is detected during fade-out.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct PendingWarp {
    pub dest_map: MapId,
    pub dest_x: u8,
    pub dest_y: u8,
    pub save_last_map: bool,
    /// FLY / TELEPORT / DIG / ESCAPE ROPE / dungeon-warp arrivals play
    /// `EnterMapAnim`'s spin-in (BIT_FLY_WARP | BIT_DUNGEON_WARP in the
    /// original, home/overworld.asm:23-28); door and connection transitions
    /// fade in without it.
    pub arrival_spin: bool,
}

/// Pending map connection transition, stored when the player walks across a
/// map boundary. The actual map swap is deferred until the walk animation
/// completes, matching the original Game Boy's seamless scrolling behavior.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(crate) struct PendingConnection {
    pub(crate) transition: EngineConnectionTransition<MapId>,
    pub(crate) save_last_map: bool,
    pub(crate) old_map: MapId,
}

/// Pre-loaded NPCs from the destination map, rendered with a coordinate
/// offset during the connection walk so they scroll into view naturally
/// before the actual map swap occurs.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ConnectionNpcPreview {
    pub npcs: Vec<crate::overworld::npc_movement::NpcRuntimeState>,
    pub step_offset_x: i32,
    pub step_offset_y: i32,
}

// ── Bedroom Dialogue (new-game intro sequence) ────────────────────

use crate::overworld::event_flags;

const TYPEWRITER_CHARS_PER_FRAME: u16 = 1;

/// Default frames between revealed characters when no frontend has pushed a
/// configured text speed. 1 preserves the historical behavior (one character
/// per frame); the app layer pushes the configured `wOptions` text delay
/// (1/3/5) every frame via `set_text_delay_frames`.
const DEFAULT_TEXT_DELAY_FRAMES: u16 = 1;

/// State machine for the new-game bedroom dialogue sequence.
/// Mirrors the original "RED is playing the SNES!" hidden event text.
#[derive(Debug, Clone, serde::Serialize)]
pub struct DialoguePage {
    pub line1: Box<str>,
    pub line2: Box<str>,
}

/// Lines are owned (`Box<str>`) rather than `Box::leak`'d `&'static str`:
/// every dialogue used to leak its text permanently (hundreds of
/// conversations add up to tens of KiB on the GBA's ~30 KiB working
/// headroom). Pages now free their lines when the dialogue drops.
impl<'de> serde::Deserialize<'de> for DialoguePage {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        struct Page {
            line1: String,
            line2: String,
        }
        let page = Page::deserialize(deserializer)?;
        Ok(DialoguePage {
            line1: page.line1.into_boxed_str(),
            line2: page.line2.into_boxed_str(),
        })
    }
}

#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
enum SourceLetterWait {
    #[default]
    None,
    Polling(u16),
    HeldVBlank,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BedroomDialogue {
    pages: Vec<DialoguePage>,
    current_page: usize,
    char_index: u16,
    waiting_for_input: bool,
    holding_open: bool,
    /// Frames between revealed characters (original `wOptions` text delay:
    /// 1 = fast, 3 = medium, 5 = slow — `PrintLetterDelay` in
    /// home/print_text.asm waits this many frames per letter).
    text_delay_frames: u16,
    /// Countdown until the next character may be revealed.
    delay_counter: u16,
    /// Outer field display preparation, separate from per-letter waits.
    #[serde(default)]
    field_entry_frames: u8,
    /// Far DisplayTextID enters without inner PrintText's final Delay3.
    #[serde(default)]
    far_field_entry: bool,
    #[serde(default)]
    source_letter_wait: SourceLetterWait,
    #[serde(default)]
    source_prompt_remaining: Option<u8>,
    #[serde(skip)]
    char_counts: core::cell::Cell<Option<(usize, u16, u16)>>,
}

impl BedroomDialogue {
    const FIELD_BG_TRANSFER_FRAMES: u8 = super::display_text_init::DisplayTextInit::BACKGROUND_TRANSFERS;
    const FIELD_FONT_TILES: u8 = super::display_text_init::DisplayTextInit::FONT_TILES;
    const FIELD_FONT_AND_PRINT_FRAMES: u8 = Self::FIELD_FONT_TILES / 8 + 1 + 3;

    /// DisplayTextIDInit copies the background in thirds, loads the font
    /// with CopyVideoDataDouble, and PrintText then waits Delay3. A/B cannot
    /// skip these transfers; only the following per-letter waits accelerate.
    pub(crate) fn begin_field_display(&mut self, outer_display: bool) {
        self.far_field_entry = false;
        self.field_entry_frames = if outer_display {
            Self::FIELD_BG_TRANSFER_FRAMES + Self::FIELD_FONT_AND_PRINT_FRAMES
        } else { 3 }; // Inner PrintText still performs Delay3.
    }

    /// DisplayTextID calls PrintText_NoCreatingTextBox: background/font
    /// transfer only, without the inner PrintText Delay3.
    pub(crate) fn begin_far_field_display(&mut self) {
        self.far_field_entry = true;
        self.field_entry_frames = Self::FIELD_BG_TRANSFER_FRAMES
            + Self::FIELD_FONT_AND_PRINT_FRAMES - 3;
    }

    pub fn new(player_name: &str) -> Self {
        Self {
            pages: vec![
                DialoguePage {
                    line1: format!("{} is", player_name).into_boxed_str(),
                    line2: "playing the SNES!".into(),
                },
                DialoguePage {
                    line1: "...Okay!".into(),
                    line2: "It's time to go!".into(),
                },
            ],
            current_page: 0,
            char_index: 0,
            waiting_for_input: false,
            holding_open: false,
            text_delay_frames: DEFAULT_TEXT_DELAY_FRAMES,
            delay_counter: 0,
            field_entry_frames: 0,
            far_field_entry: false,
            source_letter_wait: SourceLetterWait::None,
            source_prompt_remaining: None,
            char_counts: core::cell::Cell::new(None),
        }
    }

    /// Build a one-off message box from `\n`-separated text, paginated two
    /// lines per box. Used for overworld item-use messages.
    pub fn from_message(text: &str) -> Self {
        if pokered_data::dialogue_layout::contains_chinese(text) {
            return Self::from_pages(crate::text::zh_dialogue::paginate(text, &[]));
        }
        let lines = pokered_data::text_layout::wrap_hard_lines(
            text, pokered_data::text_layout::DIALOGUE_LINE_WIDTH_PX,
        );
        let pages = lines.chunks(2).map(|c| DialoguePage {
            line1: c[0].as_str().into(),
            line2: c.get(1).map(String::as_str).unwrap_or("").into(),
        }).collect();
        Self {
            pages,
            current_page: 0,
            char_index: 0,
            waiting_for_input: false,
            holding_open: false,
            text_delay_frames: DEFAULT_TEXT_DELAY_FRAMES,
            delay_counter: 0,
            field_entry_frames: 0,
            far_field_entry: false,
            source_letter_wait: SourceLetterWait::None,
            source_prompt_remaining: None,
            char_counts: core::cell::Cell::new(None),
        }
    }

    pub fn from_text_pages(
        text_pages: &[pokered_data::map_json::TextPageJson],
        player_name: &str,
        rival_name: &str,
        starter_name: &str,
    ) -> Self {
        let pages: Vec<DialoguePage> = text_pages
            .iter()
            .map(|tp| {
                let l1 = resolve_placeholders(&tp.line1, player_name, rival_name, starter_name);
                let l2 = resolve_placeholders(&tp.line2, player_name, rival_name, starter_name);
                DialoguePage {
                    line1: l1.into_boxed_str(),
                    line2: l2.into_boxed_str(),
                }
            })
            .collect();
        if pages.iter().any(|p| {
            pokered_data::dialogue_layout::contains_chinese(&p.line1)
                || pokered_data::dialogue_layout::contains_chinese(&p.line2)
        }) {
            let text = pages.iter()
                .map(|p| format!("{}\n{}", p.line1, p.line2))
                .collect::<Vec<_>>()
                .join("\n");
            return Self::from_pages(crate::text::zh_dialogue::paginate(
                &text,
                &[player_name, rival_name, starter_name],
            ));
        }
        // Preserve authored page boundaries when expanded English rows wrap.
        let pages = pages.into_iter().flat_map(|page| {
            let text = format!("{}\n{}", page.line1, page.line2);
            let lines = pokered_data::text_layout::wrap_hard_lines(
                &text, pokered_data::text_layout::DIALOGUE_LINE_WIDTH_PX,
            );
            lines.chunks(2).map(|c| DialoguePage {
                line1: c[0].as_str().into(),
                line2: c.get(1).map(String::as_str).unwrap_or("").into(),
            }).collect::<Vec<_>>()
        }).collect();
        Self::from_pages(pages)
    }

    pub fn from_pages(pages: Vec<DialoguePage>) -> Self {
        Self {
            pages,
            current_page: 0,
            char_index: 0,
            waiting_for_input: false,
            holding_open: false,
            text_delay_frames: DEFAULT_TEXT_DELAY_FRAMES,
            delay_counter: 0,
            field_entry_frames: 0,
            far_field_entry: false,
            source_letter_wait: SourceLetterWait::None,
            source_prompt_remaining: None,
            char_counts: core::cell::Cell::new(None),
        }
    }

    pub fn current(&self) -> Option<&DialoguePage> {
        self.pages.get(self.current_page)
    }

    /// All pages (test/debug observability).
    pub fn pages(&self) -> &[DialoguePage] {
        &self.pages
    }

    pub fn char_index(&self) -> u16 {
        self.char_index
    }

    pub fn waiting_for_input(&self) -> bool {
        self.waiting_for_input
    }

    pub fn holding_open(&self) -> bool {
        self.holding_open
    }

    pub fn is_last_page(&self) -> bool {
        self.current_page + 1 >= self.pages.len()
    }

    /// 0-based index of the page currently being displayed.
    pub fn current_page(&self) -> usize {
        self.current_page
    }

    pub fn start_holding_open(&mut self) {
        self.holding_open = true;
    }

    pub fn stop_holding_open(&mut self) {
        self.holding_open = false;
    }

    fn line_char_counts(&self, page: &DialoguePage) -> (u16, u16) {
        if let Some((index, first, second)) = self.char_counts.get() {
            if index == self.current_page {
                return (first, second);
            }
        }
        let counts = (
            page.line1.chars().count() as u16,
            page.line2.chars().count() as u16,
        );
        self.char_counts
            .set(Some((self.current_page, counts.0, counts.1)));
        counts
    }

    pub fn display_state(&self) -> (usize, u16) {
        (self.current_page, self.char_index)
    }

    pub fn get_display_text(&self) -> Option<(String, String)> {
        // WY moves on-screen after the three background transfers.
        let font_frames = Self::FIELD_FONT_AND_PRINT_FRAMES - if self.far_field_entry { 3 } else { 0 };
        if self.field_entry_frames > font_frames { return None; }
        let page = self.pages.get(self.current_page)?;
        let idx = self.char_index as usize;
        let byte_index = |text: &str, chars: usize| {
            text.char_indices()
                .nth(chars)
                .map_or(text.len(), |(index, _)| index)
        };
        let line1_chars = usize::from(self.line_char_counts(page).0);
        if idx <= line1_chars {
            Some((
                page.line1[..byte_index(&page.line1, idx)].to_string(),
                String::new(),
            ))
        } else {
            let line2 = &page.line2[..byte_index(&page.line2, idx - line1_chars)];
            Some((page.line1.to_string(), line2.to_string()))
        }
    }

    pub fn total_chars(&self) -> u16 {
        self.pages.get(self.current_page).map_or(0, |page| {
            let (first, second) = self.line_char_counts(page);
            first + second
        })
    }

    /// Set the frames between revealed characters (the `wOptions` text delay,
    /// 1/3/5). The app layer pushes this from the configured text speed every
    /// frame; values below 1 are clamped to 1 (one character per frame).
    pub fn set_text_delay_frames(&mut self, frames: u16) {
        self.text_delay_frames = frames.max(1);
    }

    pub fn text_delay_frames(&self) -> u16 {
        self.text_delay_frames
    }

    /// Consume the existing PrintText prologue before an optional leading
    /// sound. The ordinary typewriter uses this same countdown.
    /// Source execution resumes on the VBlank that returns from Delay3.
    pub(crate) fn source_field_preparation_ready(&mut self) -> bool {
        if self.field_entry_frames > 0 { self.field_entry_frames -= 1; }
        self.field_entry_frames == 0
    }
    pub(crate) fn tick_field_preparation(&mut self) -> bool {
        if self.field_entry_frames == 0 { return false; }
        self.field_entry_frames -= 1;
        true
    }

    /// Advance the typewriter by one frame. Honors the configured text speed:
    /// after a character is revealed, `text_delay_frames - 1` frames pass
    /// before the next one (one character per `text_delay_frames` frames,
    /// matching `PrintLetterDelay`'s per-letter `DelayFrames` wait).
    pub fn reveal_next_char(&mut self) {
        self.reveal_next_char_with_buttons(false);
    }

    /// PrintLetterDelay polls held A/B without a menu sound. A press ends the
    /// current letter's wait after one hardware frame; it never reveals a page.
    pub fn reveal_next_char_with_buttons(&mut self, fast_held: bool) {
        if self.tick_field_preparation() { return; }
        if self.delay_counter > 0 {
            self.delay_counter = if fast_held { 0 } else { self.delay_counter - 1 };
            return;
        }
        let total = self.total_chars();
        if self.char_index < total {
            self.char_index += TYPEWRITER_CHARS_PER_FRAME;
            self.char_index = self.char_index.min(total);
            self.delay_counter = if fast_held { 0 } else { self.text_delay_frames - 1 };
        } else {
            // PrintLetterDelay runs after the final glyph too. Only then may
            // DONE return or a following scroll/outer display consume input.
            self.waiting_for_input = true;
        }
    }

    /// The same display cursor, driven by real PrintLetterDelay operations.
    /// NO_TEXT_DELAY returns before Joypad; options zero still polls. Raw is
    /// refreshed by the host and preparation never changes the last poll.
    pub(crate) fn reveal_next_char_with_source(
        &mut self,
        no_text_delay: bool,
        owner: &mut crate::foreground_input::ForegroundJoypad,
    ) {
        if !self.source_field_preparation_ready() { return; }
        if no_text_delay {
            self.char_index = self.total_chars();
            self.waiting_for_input = true;
            self.source_letter_wait = SourceLetterWait::None;
            return;
        }
        match self.source_letter_wait {
            SourceLetterWait::HeldVBlank => self.source_letter_wait = SourceLetterWait::None,
            SourceLetterWait::Polling(remaining) => {
                let poll = owner.poll();
                if poll.held & (crate::foreground_input::A | crate::foreground_input::B) != 0 {
                    self.source_letter_wait = SourceLetterWait::HeldVBlank;
                    return;
                }
                if remaining > 1 {
                    self.source_letter_wait = SourceLetterWait::Polling(remaining - 1);
                    return;
                }
                self.source_letter_wait = SourceLetterWait::None;
            }
            SourceLetterWait::None => {}
        }
        if self.char_index == self.total_chars() {
            self.waiting_for_input = true;
            return;
        }
        self.char_index += 1;
        let poll = owner.poll();
        self.source_letter_wait = if poll.held & (crate::foreground_input::A | crate::foreground_input::B) != 0 {
            SourceLetterWait::HeldVBlank
        } else {
            // The first real poll is on this glyph's writing update.
            SourceLetterWait::Polling(self.text_delay_frames.max(1))
        };
    }

    pub(crate) fn source_prompt_ready(&mut self, protected: bool) -> bool {
        if !protected { return true; }
        match self.source_prompt_remaining {
            None => { self.source_prompt_remaining = Some(3); false }
            Some(remaining) if remaining > 1 => {
                self.source_prompt_remaining = Some(remaining - 1); false
            }
            Some(_) => { self.source_prompt_remaining = Some(0); true }
        }
    }

    /// Authored CONT has moved the existing bottom row into the top slot.
    /// A fresh cursor prints only its new lower row, without a PrintText
    /// prologue or polling/rewriting the already displayed leading glyphs.
    pub(crate) fn retain_first_row_for_continuation(&mut self) {
        self.char_index = self.pages.first().map_or(0, |page| page.line1.chars().count() as u16);
    }

    pub fn skip_to_full_page(&mut self) {
        self.char_index = self.total_chars();
        self.waiting_for_input = true;
    }

    pub fn advance(&mut self) -> bool {
        self.current_page += 1;
        self.char_index = 0;
        self.waiting_for_input = false;
        self.delay_counter = 0;
        self.field_entry_frames = 0;
        self.source_letter_wait = SourceLetterWait::None;
        self.source_prompt_remaining = None;
        self.current_page < self.pages.len()
    }

    pub fn has_more_pages(&self) -> bool {
        self.current_page + 1 < self.pages.len()
    }

    pub fn is_done(&self) -> bool {
        self.current_page >= self.pages.len()
    }
}

fn resolve_placeholders(text: &str, player_name: &str, rival_name: &str, starter_name: &str) -> String {
    text.replace("<PLAYER>", player_name)
        .replace("<RIVAL>", rival_name)
        .replace("<STARTER>", starter_name)
}

// ── Misc state structs ────────────────────────────────────────────

use crate::overworld::presentation;
use crate::overworld::special_terrain;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PokedexEntryPresentation {
    White,
    CryHeader,
    PageClear,
    #[default]
    Data,
    ReturnMap,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PokedexEntryState {
    pub species: String,
    pub page: usize,
    /// The host projects the persistent Pokédex owned bit before drawing.
    /// An entry requested by a script does not itself grant ownership.
    #[serde(default)]
    pub owned: bool,
    /// Total description pages (set by renderer on first draw so input handler
    /// knows when A/B should close the screen rather than advance).
    pub total_pages: usize,
    #[serde(default)]
    pub presentation: PokedexEntryPresentation,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EmotionBubbleState {
    pub npc_id: String,
    pub emotion: String,
    pub frames_remaining: u16,
}

pub use crate::overworld::script_bridge::HealingMachinePhase;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct HealingMachineState {
    pub phase: HealingMachinePhase,
    pub frames_remaining: u16,
    pub pokeballs_visible: u8,
    pub flash_active: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct PendingCut {
    pub block_x: u8,
    pub block_y: u8,
    pub replacement_block: Option<u8>,
    pub kind: super::presentation::CutAnimKind,
}

// ── OverworldScreen struct ────────────────────────────────────────

use crate::overworld::collision;


#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct FieldInputSample(u8);

impl From<dotzuki_engine::overworld::OverworldInput> for FieldInputSample {
    fn from(i: dotzuki_engine::overworld::OverworldInput) -> Self {
        Self((i.up as u8) | ((i.down as u8) << 1) | ((i.left as u8) << 2)
            | ((i.right as u8) << 3) | ((i.a as u8) << 4) | ((i.b as u8) << 5)
            | ((i.start as u8) << 6) | ((i.select as u8) << 7))
    }
}

impl FieldInputSample {
    pub(crate) fn as_input(self) -> dotzuki_engine::overworld::OverworldInput {
        dotzuki_engine::overworld::OverworldInput::new(
            self.0 & 1 != 0, self.0 & 2 != 0, self.0 & 4 != 0, self.0 & 8 != 0,
            self.a(), self.0 & 32 != 0, self.start(), self.0 & 128 != 0,
        )
    }
    pub(crate) fn a(self) -> bool { self.0 & 16 != 0 }
    pub(crate) fn start(self) -> bool { self.0 & 64 != 0 }
    pub(crate) fn set_a(&mut self, value: bool) { self.0 = (self.0 & !16) | ((value as u8) << 4); }
    pub(crate) fn set_start(&mut self, value: bool) { self.0 = (self.0 & !64) | ((value as u8) << 6); }
}


pub struct OverworldScreen<G: GameData = pokered_data::impl_traits::PokemonRedData> {
    pub(crate) wild_data_state: super::wild_encounters::WildDataState,
    pub(crate) game_data: G,
    pub state: OverworldState,
    /// Original PLAYER_DIR_* masks, independent of the sprite's facing.
    pub player_last_stop_direction: u8,
    pub player_moving_direction: u8,
    pub map_data: Option<MapData<G::Tileset>>,
    pub npc_states: Vec<crate::overworld::npc_movement::NpcRuntimeState>,
    pub npc_saved_state: super::npc_saved_state::NpcSavedState,
    pub npc_presentation: super::npc_presentation::NpcPresentation,
    pub field_viewport: super::npc_presentation::FieldViewport,
    pub player_presentation: super::npc_presentation::PlayerPresentation,
    pub npc_pokemon_data: Vec<PokemonNpcData>,
    pub pending_dialogue: Option<BedroomDialogue>,
    /// Last completed script text, available to an explicit window owner.
    pub last_script_dialogue: Option<BedroomDialogue>,
    pub retain_healing_text: bool,
    /// An opt-in inner PrintText owns its window through the next commands.
    /// The next text owner, script exit, or map reload releases this ownership.
    pub retain_field_text: bool,
    /// Direct clerk-text closure; independent of START/submenu reloads.
    pub mart_text_restore: Option<presentation::MartTextRestoreState>,
    pub pending_choice: Option<crate::overworld::script_bridge::PendingChoice>,
    /// One foreground history, recorded only by real field/text/menu polls.
    /// Observed legacy boundaries do not certify an unmodeled edge consumer.
    pub(crate) source_foreground: Option<crate::foreground_input::ForegroundJoypad>,
    pub(crate) source_foreground_mode: crate::foreground_input::ForegroundMode,
    /// Live projection of original wStatusFlags5 BIT_NO_TEXT_DELAY. Canonical
    /// SRAM still owns the byte; save writeback changes this one bit only.
    pub(crate) no_text_delay: bool,
    pub(crate) source_foreground_error: Option<crate::foreground_input::ForegroundInputError>,
    pub pending_pokedex_entry: Option<PokedexEntryState>,
    pub pending_naming_screen: Option<crate::naming_screen::NamingScreenState>,
    /// Remaining frames of the white flash when the naming screen opens and
    /// after it submits (`GBPalWhiteOutWithDelay3`, naming_screen.asm:88/163):
    /// the renderer whites the screen while > 0 and gameplay stays frozen.
    pub naming_flash_frames: u8,
    /// Active party selector (Name Rater). Driven by the app via
    /// `update_party_select_input` while `is_party_select_active()` is true.
    pub pending_party_select: Option<crate::party_select::PartySelectState>,
    /// Set when a script requests a party selection; the app layer must call
    /// `begin_party_select(party)` to hand in the party members to choose from.
    pub party_select_requested: bool,
    /// Set when a Cable Club "gameboy" script calls `game.linkStart()`; the
    /// app layer drains it with `take_link_start_request()` and starts the
    /// link battle/trade flow (which owns the session).
    pub link_start_requested: bool,
    /// Overworld placement override for the remote player's avatar in the
    /// Cable Club rooms (Colosseum / TradeCenter). Set by the app while a
    /// link session is connected and the player is inside one of the rooms;
    /// applied every frame to the room's opponent NPC (index 1). `None`
    /// keeps the map's static NPC at its configured spot.
    pub link_opponent: Option<crate::link::LinkOpponentPresence>,
    /// A `(party_index, nickname)` write requested by a script (Name Rater),
    /// drained + applied by the app layer (which owns the party).
    pub pending_set_nickname: Option<(u8, String)>,
    pub pending_emotion_bubble: Option<EmotionBubbleState>,
    /// Frontend sequencer status for blocking script jingles.
    pub script_music_playing: bool,
    /// Actual JIGGLYPUFF_SONG track with either music CH1 or CH2 active.
    /// Separate from CH1-only waitMusic/healing; not an estimated duration.
    pub jigglypuff_song_playing: bool,
    pub pending_healing_machine: Option<HealingMachineState>,
    pub last_map: Option<MapId>,
    pub first_lock_trash_can: u8,
    pub second_lock_trash_can: u8,
    /// Position on `last_map` where the player stepped onto the entrance warp —
    /// the tile just outside a dungeon/building. Recorded alongside `last_map`
    /// and used as the ESCAPE ROPE return point.
    pub last_map_entry: Option<(u8, u8)>,
    pub warp_fade_state: WarpFadeState,
    pub pending_warp: Option<PendingWarp>,
    pub(crate) pending_connection: Option<PendingConnection>,
    pub connection_npc_preview: Option<ConnectionNpcPreview>,
    pub pending_wild_encounter: Option<PendingWildEncounter>,
    pub pending_trainer_battle: Option<PendingTrainerBattle>,
    /// Active engage-intro ("!" bubble + music + walk-up) — completes into
    /// `pending_trainer_battle`.
    pub(crate) trainer_encounter_intro: Option<TrainerEncounterIntro>,
    /// Engage-intro phase 2 (DisplayEnemyTrainerTextAndStartBattle,
    /// home/trainers.asm:141-158): the walk-up finished and the trainer's
    /// before-battle text is on screen; the battle is pended once the
    /// dialogue (and its storyline, if any) fully winds down. Also parked by
    /// the direct TalkToTrainer path (home/trainers.asm:107-123) so json-only
    /// trainers start their fight when the text closes; a scene that starts
    /// its own battle drops it.
    pub(crate) trainer_intro_text_pending: Option<TrainerEncounterIntro>,
    pub pending_give_pokemon: Option<PendingGivePokemon>,
    pub sfx_event: OverworldSfxEvent,
    pub bump_anim_counter: u8,
    /// Frame-exact two-tile ledge hop. Kept outside the generic engine because
    /// Pokémon's setup/arc/landing timing is game-specific.
    pub ledge_jump: Option<super::presentation::LedgeJumpState>,
    /// Active one-tile SURF mount/dismount movement after its text/white-out.
    pub field_move_step: Option<super::presentation::FieldMoveStepState>,
    /// A validated field-move step waiting for text dismissal and screen restoration.
    pub(crate) pending_field_move_step: Option<super::presentation::FieldMoveStepState>,
    pub(crate) field_move_step_needs_restore: bool,
    /// Blocking party-menu-to-map restoration before a SURF step. Public so
    /// renderers and frame manifests can reproduce/observe its two phases.
    pub field_move_restore: Option<super::presentation::FieldMoveRestoreState>,
    /// CUT map mutation queued behind UsedCutText.
    pub(crate) pending_cut: Option<PendingCut>,
    /// Active CUT OAM overlay; input and NPC updates are frozen while present.
    pub cut_anim: Option<super::presentation::CutAnimState>,
    /// Last fully-rendered UsedCutText page. The Game Boy leaves those BG tiles
    /// intact during AnimCut's nine-frame setup, until RedrawMapView replaces
    /// them as the tree rows begin to separate.
    pub cut_retained_dialogue: Option<BedroomDialogue>,
    pub player_name: String,
    pub rival_name: String,
    pub frame_counter: u32,
    /// Frames between revealed dialogue typewriter characters — the frontend
    /// pushes the configured text speed here every frame (original `wOptions`
    /// text delay: 1 = fast, 3 = medium, 5 = slow); applied to any active
    /// `pending_dialogue` at the top of `update_frame`.
    pub text_delay_frames: u16,
    pub(crate) prev_a_pressed: bool,
    pub(crate) sampled_player_input: FieldInputSample,
    /// Hardware-frame wait remaining before the next foreground field loop.
    pub(crate) field_loop_wait: u8,
    pub(crate) bike_redraw_advance: bool,
    /// NoDirection arms the source turn check until a changed direction consumes it.
    pub(crate) check_player_turn: bool,
    pub(crate) prev_movement_state: MovementState,
    pub(crate) prev_b_pressed: bool,
    pub(crate) prev_up_pressed: bool,
    pub(crate) prev_down_pressed: bool,
    pub(crate) script_engine: super::native_script::OverworldScriptEngine,
    pub(crate) script_loader: ScriptLoader,
    pub(crate) scene_script_provider: pokered_data::scene_loader::SceneScriptProvider,
    pub(crate) scene_ast_provider: pokered_data::scene_loader::SceneAstProvider,
    pub(crate) map_script_config: MapScriptConfig,
    pub(crate) cutscene_manager: CutsceneManager,
    pub(crate) trigger_manager: TriggerManager,
    pub(crate) active_script_effect: Option<crate::overworld::script_bridge::ScriptEffect>,
    /// Frontend sequencer status, sampled before each overworld update.
    pub script_sfx_playing: bool,
    pub(crate) joy_ignore_mask: u8,
    #[cfg(not(target_os = "none"))]
    pub(crate) scripts_dir: Option<std::path::PathBuf>,
    pub(crate) scripted_player_path: VecDeque<(u16, u16)>,
    pub audio_requests: Vec<OverworldAudioRequest>,
    /// A field item is dispatched while the bag screen owns the frame, so its
    /// first sound request must survive the next overworld update long enough
    /// for the frontend to drain it.
    pub(crate) preserve_audio_requests_next_frame: bool,
    /// Bag/money mutations requested by scripts, drained + applied by the app layer.
    pub game_data_requests: Vec<OverworldGameDataRequest>,
    /// True while a script is suspended on `await game.startBattle(...)`,
    /// waiting for the battle to end so it can be resumed with the outcome.
    pub script_awaiting_battle: bool,
    /// Snapshot of the player's bag (item const names), seeded each frame by the
    /// app layer alongside `seed_set("bag", ...)`. Lets `giveItem(...)` report
    /// bag-full success/failure synchronously (matching `hasItem`) so scenes'
    /// `@if (given = giveItem(...))` "no room" branches work correctly.
    pub(crate) script_bag_names: Vec<String>,
    /// Party/daycare display names, protected from Chinese dialogue wrapping.
    pub(crate) script_dialogue_names: Vec<String>,
    pub(crate) script_bag_snapshot: Option<crate::items::inventory::Inventory<{crate::items::inventory::BAG_ITEM_CAPACITY}>>,
    /// The app's input fingerprint cannot detect a replaced interpreter.
    /// New maps and restored snapshots must populate its query host again.
    pub(crate) script_queries_need_seed: bool,
    /// Snapshot of the party's species (UPPERCASE names), seeded each frame, so
    /// script queries (`@if` conditions over the party) can inspect it
    /// (mirrors `script_bag_names` / `hasItem`).
    pub(crate) script_party_species: Vec<String>,
    /// The player's chosen starter species id (`game_data.player_starter`),
    /// seeded each frame alongside `seed_script_query_state`. Used to resolve
    /// the `<STARTER>` placeholder; 0 means unset (old saves).
    pub(crate) player_starter: u8,
    pub pending_shop: Option<Vec<String>>,
    /// Set by `game.openSlots(lucky)`; the app opens the slot-machine screen.
    pub pending_slots: Option<bool>,
    /// Sign textId that fired the currently-running sign script, if any.
    /// `openSlots()` with no explicit argument resolves its lucky flag against
    /// this (only slot-machine signs play the minigame).
    pub(crate) active_sign_text_id: Option<u8>,
    /// Sign textId of this visit's lucky slot machine, rolled once per
    /// Game Corner map entry (`GameCornerSelectLuckySlotMachine`,
    /// scripts/GameCorner.asm:8-22). The roll covers hidden event indices
    /// 0..7; 0 means no lucky machine this visit, and the original's index 5
    /// ("Someone's keys" broken machine) has no script here, matching the
    /// original where it can never be played. `None` = no lucky machine.
    pub(crate) lucky_slot_machine_sign: Option<u8>,
    /// Set by `game.elevatorMenu(floors)`; the app opens the elevator floor
    /// menu. The script stays suspended until the app calls
    /// `resume_script_after_elevator` with the chosen floor index.
    pub pending_elevator: Option<Vec<String>>,
    /// True while the script is suspended on an `elevatorMenu` await, waiting
    /// for the app to return the chosen floor.
    pub script_awaiting_elevator: bool,
    /// Set by `game.filterBag(itemIds)`; the app opens a filtered-bag menu
    /// showing only the carried candidates. The script resumes via
    /// `resume_script_after_filter_bag` with the chosen item's const name.
    pub pending_filter_bag: Option<Vec<String>>,
    /// True while the script is suspended on a `filterBag` await.
    pub script_awaiting_filter_bag: bool,
    /// True while the script is suspended on a `tradePokemon(...)` await,
    /// waiting for the app to play the trade cutscene, apply the party
    /// mutation, and resume via `resume_script_after_trade`.
    pub script_awaiting_trade: bool,
    /// Set by `game.showDiploma()`; the app opens the full-screen diploma.
    pub pending_diploma: bool,
    /// Set by `game.openPC()` / `game.openItemPC()`; the app opens the PC
    /// storage screen ("center" / "items" / "bills"). Instant effect — the
    /// script has already run on, so no resume call is needed.
    pub pending_pc: Option<String>,
    /// The wall TOWN MAP (bookshelf table `House` $3D) was interacted with:
    /// after the "A TOWN MAP." text closes, the app opens the TownMap screen
    /// (the original's TownMapText → DisplayTownMap).
    pub pending_town_map: bool,
    /// Set by `game.enterHallOfFame()`; the app records the party in the
    /// Hall of Fame, plays the roll-call movie + credits, saves, and resets
    /// to the title screen. Instant effect — no resume call is needed.
    pub pending_hof_ceremony: bool,
    pub heal_requested: bool,
    pub party_count: u8,
    /// Count of the CURRENT PC box, seeded by the app layer alongside
    /// `party_count`. `givePokemon` reports success while either the party or
    /// this box has room (the original's _GivePokemon carry flag).
    pub box_count: u8,
    pub gift_box_number: u8,
    pub script_money_box: Option<u32>,
    pub script_coin_box: Option<u16>,
    /// Completed-step counter for the out-of-battle poison tick
    /// (`wStepCounter & 3` in ApplyOutOfBattlePoisonDamage — damage every
    /// fourth step).
    pub poison_step_counter: u32,
    /// Suspended field poison loop; the party remains in SaveData.
    pub poison_flow: Option<super::poison::FieldPoisonFlow>,
    pub poison_step_warp_sound: Option<super::poison::PoisonStepWarpSound>,
    /// Level of the lead (first) party Pokémon, kept in sync by the app layer.
    /// Used for the Gen-1 repel check, which blocks wild encounters whose level
    /// is below the lead party member's level. The OverworldScreen does not own
    /// the full party (only the app/save layer does), so the app threads this in
    /// wherever it syncs `party_count`.
    pub party_lead_level: u8,
    pub(crate) unified_flags: event_flags::EventFlags,
    pub(crate) toggleable_object_flags: [u8; pokered_data::toggleable_objects::TOGGLEABLE_OBJECT_FLAGS_SIZE],
    /// Runtime copy of the save's `obtained_hidden_items` bitfield
    /// (`wObtainedHiddenItemsFlags`), seeded by the app at load and read back
    /// at save — same pattern as `toggleable_object_flags`.
    pub(crate) hidden_item_flags: [u8; crate::save::game_data::HIDDEN_ITEMS_BYTES],
    /// `wObtainedHiddenCoinsFlags` — the 12 Game Corner floor-coin spots.
    pub(crate) hidden_coin_flags: [u8; crate::save::game_data::HIDDEN_COINS_BYTES],
    /// Cached casino-coin total (seeded by `seed_script_query_state`), used by
    /// the hidden-coin "dropped" text check (9999 cap).
    pub(crate) player_coins: u16,
    /// ITEMFINDER ding sequencer: `(sounds_remaining, current_sfx_frames)`. The
    /// original blocks on each SFX (PlaySoundWaitForCurrent, 4× HEALING_MACHINE
    /// + PURCHASE); exact lifetimes come from the shared audio sequencer.
    pub(crate) itemfinder_dings: Option<(u8, u8)>,
    pub(crate) rng: crate::rng::SeededRng,
    /// Remaining Safari Zone steps (of [`SAFARI_ZONE_STEP_COUNT`]). Counts down
    /// once per completed step while the player is inside the Safari Zone.
    pub(crate) safari_steps: u16,
    /// Remaining Safari Balls (of [`SAFARI_ZONE_BALL_COUNT`]). Decremented by the
    /// battle layer when a ball is thrown; the game ends when it (or the step
    /// counter) reaches zero.
    pub(crate) safari_balls: u8,
    /// True while a Safari Zone "game" is in progress (between paying at the
    /// gate and being ejected). Prevents the step counter from re-arming.
    pub(crate) safari_game_active: bool,
    /// Deferred eject warp, set when the Safari game ends. It fires (as a normal
    /// fade-warp to the gate) once the "SAFARI GAME is over!" message closes.
    pub(crate) safari_eject_pending: Option<PendingWarp>,
    /// wStatusFlags1 BIT_STRENGTH_ACTIVE — set by using STRENGTH in the field,
    /// cleared on every map change (ResetUsingStrengthOutOfBattleBit, called
    /// from EnterMap in home/overworld.asm).
    pub strength_active: bool,
    /// wMiscFlags BIT_TRIED_PUSH_BOULDER — the player must "push twice"
    /// (two consecutive frames) before a boulder moves
    /// (engine/overworld/push_boulder.asm).
    pub(crate) tried_push_boulder: bool,
    /// Frames remaining of the boulder-dust lockout after a successful push
    /// (wMiscFlags BIT_BOULDER_DUST — pushing is blocked while it plays).
    pub(crate) boulder_dust_frames: u8,
    /// The boulder-push smoke puff (`AnimateBoulderDust`, dust_smoke.asm) —
    /// a frame-stepped 2×2 smoke-tile block anchored to the push spot. The
    /// renderer draws it while [`BoulderDustState::is_active`]; `update.rs`
    /// ticks it every frame.
    pub boulder_dust: presentation::BoulderDustState,
    pub boulder_push: Option<presentation::BoulderPushState>,
    pub(crate) boulder_resume_input: Option<super::OverworldInput>,
    pub(crate) boulder_resume_poll: Option<(bool, bool)>,
    pub(crate) start_menu_entry: Option<super::display_text_init::DisplayTextInit>,
    /// Dark-cave palette state (wMapPalOffset): set on entering Rock Tunnel,
    /// cleared by FLASH or by leaving. This tracks the logic state; the
    /// pokered-app overworld renderer applies the darkened palette.
    pub dark_cave: special_terrain::DarkCaveState,
    /// wStatusFlags6 BIT_ALWAYS_ON_BIKE — the Cycling Road forced-bike lock
    /// (CheckForceBikeOrSurf on map entry; released by the gates, FLY/DIG/
    /// TELEPORT and blackout). While active the BICYCLE item is refused and
    /// SURF is blocked.
    pub forced_bike: forced_bike::ForcedBikeState,
    /// Remaining frames of the all-white screen flash after FIELD FLASH lit a
    /// dark cave (`GBPalWhiteOutWithDelay3`, home/palettes.asm). Started once
    /// the "blinding FLASH" text is dismissed.
    pub flash_lit_frames: u8,
    /// Set by field FLASH when it lights a cave; converted into
    /// `flash_lit_frames` when the message dialogue closes (the original
    /// whites out after PrintText returns).
    pub(crate) flash_pending_white: bool,
    /// True when the current warp fade-out goes to WHITE instead of black
    /// (escape warps / FLY: `_LeaveMapAnim` ends in `GBFadeOutToWhite`;
    /// normal tile warps use `GBFadeOutToBlack` via PlayMapChangeSound).
    pub warp_fade_to_white: bool,
    /// Active TELEPORT/DIG/ESCAPE ROPE leave-map spin animation
    /// (`_LeaveMapAnim`). While `Some`, the warp fade is deferred and player
    /// input is frozen.
    pub teleport_spin: Option<presentation::TeleportSpinState>,
    /// ItemUseEscapeRope reloads the field, then blocks for DelayFrames(30).
    /// The application consumes the rope only when this hold has completed.
    pub escape_rope_delay_frames: u8,
    pub(crate) escape_rope_consumption_pending: bool,
    /// Active FLY-specific `_LeaveMapAnim`: bird pickup, two flight paths and
    /// their blocking delays. The warp fade starts only after this completes.
    pub fly_departure: Option<presentation::LeaveMapFlyState>,
    /// Active `EnterMapAnim` arrival spin-in (FLY / TELEPORT / DIG / ESCAPE
    /// ROPE / dungeon-warp arrivals). Created when the warp commits; ticked
    /// once the fade-in-from-white completes. The player stays hidden during
    /// the fade (`Y=$ec`) and descends while this is active.
    pub enter_map_anim: Option<presentation::EnterMapSpinState>,
    /// FLY arrival bird animation (EnterMapAnim `.flyAnimation`) — replaces
    /// the spin-in for FLY-warp arrivals only. Mutually exclusive with
    /// `enter_map_anim`.
    pub enter_map_fly_anim: Option<presentation::EnterMapFlyState>,
    /// The pending warp was queued by the FLY field move: its arrival plays
    /// the bird animation instead of the spin-in (BIT_USED_FLY,
    /// player_animations.asm:55-70).
    pub pending_fly_arrival: bool,
    /// EnterMapAnim's blocking pre-bird work after the generic fade-in. Keeping
    /// this separate prevents the first coordinate from being held under the
    /// fade, which made the visible arrival path much slower than the original.
    pub fly_arrival_delay_frames: u8,
    /// Active `ShakeElevator` animation (screen BG shake after riding an
    /// elevator). While `Some`, player input is frozen.
    pub elevator_shake: Option<presentation::ElevatorShakeState>,
    /// Set when an elevator floor was chosen; the shake starts once the
    /// elevator warp has finished (the original runs ShakeElevator from the
    /// elevator map's script on re-entry after BIT_CUR_MAP_USED_ELEVATOR).
    pub(crate) elevator_shake_pending: bool,
    /// Frames remaining of the 80-frame pause between the rod's "You used the
    /// <ROD>!" text and `FishingAnim` (`FishingInit`'s `ld c, 80;
    /// call DelayFrames`, item_effects.asm:1910-1911). The pause freezes
    /// gameplay like the original's blocking DelayFrames.
    pub(crate) fishing_cast_delay: u16,
    /// Water/flower tile animation state (`UpdateMovingBgTiles`,
    /// home/vcopy.asm). Ticked every frame; the renderer derives the current
    /// water rotation and flower frame from it.
    pub tile_anim: presentation::TileAnimState,
    /// Deferred warp fired once the current dialogue closes — used by field
    /// TELEPORT, which prints "Warp to the last #MON CENTER." and warps only
    /// after the text is dismissed (start_sub_menus.asm .teleport).
    pub(crate) post_dialogue_warp: Option<PendingWarp>,
    /// Deferred wild battle fired once the current dialogue closes — used by
    /// the fishing rods, which print "Oh! It's a bite!" and start the hooked
    /// mon's battle only after the text is dismissed (home/overworld.asm's
    /// `.newBattle` on `wCurOpponent != 0` after the item menu closes).
    pub(crate) post_dialogue_battle: Option<PendingWildEncounter>,
    /// Active fishing rod animation (`FishingAnim`, player_animations.asm:
    /// 378-469). While `Some`, gameplay is frozen (the original runs the
    /// animation as blocking `DelayFrames` loops); on completion the result
    /// text (and, on a bite, `post_dialogue_battle`) is queued.
    pub fishing_anim: Option<presentation::FishingAnimState>,
    /// A rod use whose animation has not played yet: the response is rolled
    /// at item use time (`RodResponse`, item_effects.asm:1869-1877), the
    /// "You used the <ROD>!" text shows, and `fishing_anim` starts once that
    /// dialogue closes (the original prints the item-use text, then runs the
    /// blocking `FishingAnim`, then prints the result text).
    pub(crate) pending_fishing: Option<crate::overworld::fishing::PendingFishing>,
    /// Active S.S. Anne departure cutscene
    /// (`VermilionDockSSAnneLeavesScript` + `VermilionDock_EraseSSAnne`,
    /// scripts/VermilionDock.asm). Started by the dock scene's
    /// `playShipDeparture()` effect; while `Some`, gameplay is frozen
    /// (the original's blocking animation routine). `update.rs` applies
    /// the ship erase and the dock→ship warp removal when the erase phase
    /// begins; the renderers draw the scroll + smoke puffs from it.
    pub ship_departure: Option<presentation::ShipDepartureState>,
}

// ── Constructor + accessor methods ────────────────────────────────

impl<G: GameData<Tileset = TilesetId>> OverworldScreen<G> {
    /// Supply the live audio wait input only to the active healing effect.
    /// The existing effect counter snapshots this signal without a global
    /// audio-history field or extra arguments on every effect tick.
    pub fn set_healing_audio_fading(&mut self, fading: bool) {
        if let Some(super::script_bridge::ScriptEffect::AnimateHealingMachine {
            phase: super::script_bridge::HealingMachinePhase::WaitForFadeOut,
            frames_remaining,
        }) = self.active_script_effect.as_mut() {
            *frames_remaining = u16::from(fading);
            if let Some(machine) = self.pending_healing_machine.as_mut() {
                machine.frames_remaining = *frames_remaining;
            }
        }
    }

    pub fn new(
        start_map: MapId,
        #[cfg(not(target_os = "none"))] scripts_dir: Option<std::path::PathBuf>,
        game_data: G,
    ) -> Self {
        log::info!(target: "pokered::overworld", "[Overworld] Creating new OverworldScreen for {:?}", start_map);
        let (map, npc_pokemon_data) =
            crate::overworld::map_data_loading::load_full_map_data(start_map, game_data.tileset_provider());
        let map_data = Some(map);

        log::info!("gba:ow map data loaded");
        let mut scene_provider = pokered_data::scene_loader::SceneScriptProvider::new();
        // Native-interpreter disk provider: compiles .scene → AST at runtime
        // for `--scripts-dir` (the Boa path compiles .scene → JS instead).
        let mut scene_ast_provider = pokered_data::scene_loader::SceneAstProvider::new();
        let mut has_scenes = false;
        #[cfg(not(target_os = "none"))]
        if let Some(ref dir) = scripts_dir {
            match scene_provider.load_from_directory(dir) {
                Ok(count) if count > 0 => {
                    log::info!(target: "pokered::overworld", "[SceneLoader] loaded {} .scene files", count);
                    has_scenes = true;
                }
                Ok(_) => log::info!(target: "pokered::overworld", "[SceneLoader] no .scene files found, falling back to .js"),
                Err(e) => log::warn!(target: "pokered::overworld", "[SceneLoader] .scene load error: {}", e),
            }
            match scene_ast_provider.load_from_directory(dir) {
                Ok(count) => log::info!(target: "pokered::overworld", "[SceneLoader] compiled {} .scene files to ASTs", count),
                Err(e) => log::warn!(target: "pokered::overworld", "[SceneLoader] .scene AST load error: {}", e),
            }
        }

        log::info!("gba:ow scene providers");
        let mut script_loader = ScriptLoader::new();
        if has_scenes {
            for (map_id, js) in &scene_provider.scenes {
                script_loader.register_script(map_id, js);
                // Also load the map's `script_config.json` (npc/coord/sign
                // trigger bindings). Without it no triggers are built, so
                // disk-loaded (`--scripts-dir`) scenes would have no working
                // interactions — the embedded path already bakes these configs.
                #[cfg(not(target_os = "none"))]
                if let Some(ref dir) = scripts_dir {
                    let cfg_path = dir.join(map_id).join("script_config.json");
                    if let Ok(json) = std::fs::read_to_string(&cfg_path) {
                        if let Err(e) = script_loader.register_config_json(map_id, &json) {
                            log::warn!(target: "pokered::overworld", "[SceneLoader] config parse error for {}: {}", map_id, e);
                        }
                    }
                }
            }
        } else {
            // Default path (no --scripts-dir): compiled `.scene` JS and
            // `script_config.json` embedded into pokered-data at build time.
            // This serves every frontend (native, TUI, wasm) — the legacy
            // `load_auto` fallback below only covers setups that still ship
            // hand-written `script.js` files (none remain in this repo).
            let mut script_count = 0usize;
            for (map_id, js) in pokered_data::embedded_scenes::scene_scripts() {
                script_loader.register_script(map_id, js);
                script_count += 1;
            }
            let mut config_count = 0usize;
            for (map_id, json) in pokered_data::embedded_scenes::scene_configs() {
                match script_loader.register_config_json(map_id, json) {
                    Ok(()) => config_count += 1,
                    Err(e) => log::warn!(target: "pokered::overworld", "[SceneLoader] embedded config parse error for {}: {}", map_id, e),
                }
            }
            log::info!(target: "pokered::overworld", "[SceneLoader] registered {} embedded scenes, {} configs", script_count, config_count);
            if script_count == 0 {
                #[cfg(not(target_os = "none"))]
                match script_loader.load_auto(scripts_dir.as_deref()) {
                    Ok(count) => log::info!(target: "pokered::overworld", "[ScriptLoader] loaded {} .js files via load_auto", count),
                    Err(e) => log::warn!(target: "pokered::overworld", "[ScriptLoader] load_auto failed: {}", e),
                }
            }
        }

        let mut script_engine = super::native_script::OverworldScriptEngine::new();
        let map_key = crate::overworld::script_bridge::map_id_to_script_key(start_map);
        // Load the start map's script so its triggers work before the first
        // `load_map_script` (Boa: raw JS; native: shared module + scene AST).
        #[cfg(feature = "script-boa")]
        if let Some(source) = script_loader.get_script(&map_key) {
            let _ = script_engine.load_script(source);
        }
        #[cfg(not(feature = "script-boa"))]
        {
            let embedded_functions =
                pokered_data::embedded_scenes::scene_functions_for_map(&map_key);
            if let Some(scene) = scene_ast_provider.get_scene("shared/pokecenter") {
                script_engine.register_shared_scene_native(scene);
            } else if !scene_ast_provider.disk_mode {
                script_engine.register_embedded_shared_native(
                    "shared/pokecenter",
                    pokered_data::embedded_scenes::scene_functions_for_map("shared/pokecenter"),
                );
            }
            if let Some(scene) = scene_ast_provider.get_scene(&map_key) {
                script_engine.load_map_native(&map_key, scene);
            } else if scene_ast_provider.disk_mode {
                log::warn!(target: "pokered::overworld", "[SceneLoader] no disk scene AST found for start map '{}'", map_key);
            } else {
                let count = script_engine.load_embedded_map_native(&map_key, embedded_functions);
                if count == 0 {
                    log::warn!(target: "pokered::overworld", "[SceneLoader] no embedded functions found for start map '{}'", map_key);
                }
            }
        }
        let map_script_config = load_map_script_config(&script_loader, &map_key);

        let hidden_npc_ids = map_script_config.hidden_npc_ids();
        let npc_states = map_data
            .as_ref()
            .map(|md| build_npc_runtime_states(&md.npcs, &npc_pokemon_data, &hidden_npc_ids))
            .unwrap_or_default();

        log::info!("gba:ow script engine ready");
        let mut dark_cave = special_terrain::DarkCaveState::new();
        dark_cave.enter_map(start_map);
        // LoadTilesetHeader: hTileAnimations follows the start map's tileset.
        let mut tile_anim = presentation::TileAnimState::new();
        if let Some(ref md) = map_data {
            tile_anim.set_tileset(presentation::tile_anim_kind(
                pokered_data::tileset_data::get_tileset_header(md.tileset).animation,
            ));
        }
        let mut game_data_requests = Vec::new();
        if is_city_map(start_map) {
            game_data_requests.push(OverworldGameDataRequest::MarkTownVisited { map: start_map });
        }

        log::info!("gba:ow building struct");
        let mut screen = Self {
            wild_data_state: super::wild_encounters::WildDataState::default(),
            game_data,
            state: OverworldState::new(start_map),
            map_data,
            npc_states,
            npc_saved_state: Default::default(),
            npc_presentation: Default::default(),
            field_viewport: Default::default(),
            player_presentation: Default::default(),
            npc_pokemon_data,
            pending_dialogue: None,
            last_script_dialogue: None,
            retain_healing_text: false,
            retain_field_text: false,
            mart_text_restore: None,
            pending_choice: None,
            source_foreground: None,
            source_foreground_mode: crate::foreground_input::ForegroundMode::Observed,
            no_text_delay: false,
            source_foreground_error: None,
            pending_pokedex_entry: None,
            pending_naming_screen: None,
            naming_flash_frames: 0,
            pending_party_select: None,
            party_select_requested: false,
            link_start_requested: false,
            link_opponent: None,
            pending_set_nickname: None,
            pending_emotion_bubble: None,
            script_music_playing: false,
            jigglypuff_song_playing: false,
            pending_healing_machine: None,
            first_lock_trash_can: 0,
            second_lock_trash_can: 0,
            last_map: super::map_loading::scripted_last_map(start_map).or(Some(MapId::PalletTown)),
            last_map_entry: None,
            warp_fade_state: WarpFadeState::Idle,
            pending_warp: None,
            pending_connection: None,
            connection_npc_preview: None,
            pending_wild_encounter: None,
            pending_trainer_battle: None,
            trainer_encounter_intro: None,
            trainer_intro_text_pending: None,
            pending_give_pokemon: None,
            sfx_event: OverworldSfxEvent::None,
            bump_anim_counter: 0,
            ledge_jump: None,
            field_move_step: None,
            pending_field_move_step: None,
            field_move_step_needs_restore: false,
            field_move_restore: None,
            pending_cut: None,
            cut_anim: None,
            cut_retained_dialogue: None,
            player_name: "RED".to_string(),
            rival_name: "BLUE".to_string(),
            frame_counter: 0,
            text_delay_frames: DEFAULT_TEXT_DELAY_FRAMES,
            prev_a_pressed: false,
            sampled_player_input: FieldInputSample::default(),
            field_loop_wait: 0,
            bike_redraw_advance: false,
            check_player_turn: false,
            prev_movement_state: MovementState::Idle,
            player_last_stop_direction: 0,
            player_moving_direction: 0,
            prev_b_pressed: false,
            prev_up_pressed: false,
            prev_down_pressed: false,
            script_engine,
            script_loader,
            scene_script_provider: scene_provider,
            scene_ast_provider,
            map_script_config,
            cutscene_manager: CutsceneManager::new(),
            trigger_manager: TriggerManager::new(),
            active_script_effect: None,
            script_sfx_playing: false,
            joy_ignore_mask: 0,
            #[cfg(not(target_os = "none"))]
            scripts_dir,
            scripted_player_path: VecDeque::new(),
            audio_requests: Vec::new(),
            preserve_audio_requests_next_frame: false,
            game_data_requests,
            script_awaiting_battle: false,
            script_awaiting_elevator: false,
            script_awaiting_filter_bag: false,
            script_awaiting_trade: false,
            script_bag_names: Vec::new(),
            script_dialogue_names: Vec::new(),
            script_bag_snapshot: None,
            script_queries_need_seed: true,
            script_party_species: Vec::new(),
            player_starter: 0,
            pending_shop: None,
            pending_slots: None,
            active_sign_text_id: None,
            lucky_slot_machine_sign: None,
            pending_elevator: None,
            pending_filter_bag: None,
            pending_diploma: false,
            pending_pc: None,
            pending_town_map: false,
            pending_hof_ceremony: false,
            heal_requested: false,
            party_count: 0,
            box_count: 0,
            gift_box_number: 1,
            script_money_box: None,
            script_coin_box: None,
            poison_step_counter: 0,
            poison_flow: None,
            poison_step_warp_sound: None,
            party_lead_level: 0,
            unified_flags: event_flags::EventFlags::new(),
            toggleable_object_flags: [0u8;
                pokered_data::toggleable_objects::TOGGLEABLE_OBJECT_FLAGS_SIZE],
            hidden_item_flags: [0u8; crate::save::game_data::HIDDEN_ITEMS_BYTES],
            hidden_coin_flags: [0u8; crate::save::game_data::HIDDEN_COINS_BYTES],
            player_coins: 0,
            itemfinder_dings: None,
            rng: crate::rng::SeededRng::from_entropy(),
            safari_steps: 0,
            safari_balls: 0,
            safari_game_active: false,
            safari_eject_pending: None,
            strength_active: false,
            tried_push_boulder: false,
            boulder_dust_frames: 0,
            boulder_dust: presentation::BoulderDustState::inactive(),
            boulder_push: None,
            boulder_resume_input: None,
            boulder_resume_poll: None,
            start_menu_entry: None,
            dark_cave,
            forced_bike: forced_bike::ForcedBikeState::default(),
            flash_lit_frames: 0,
            flash_pending_white: false,
            warp_fade_to_white: false,
            teleport_spin: None,
            escape_rope_delay_frames: 0,
            escape_rope_consumption_pending: false,
            fly_departure: None,
            enter_map_anim: None,
            enter_map_fly_anim: None,
            pending_fly_arrival: false,
            fly_arrival_delay_frames: 0,
            elevator_shake: None,
            elevator_shake_pending: false,
            fishing_cast_delay: 0,
            tile_anim,
            post_dialogue_warp: None,
            post_dialogue_battle: None,
            fishing_anim: None,
            pending_fishing: None,
            ship_departure: None,
        };
        // EnterMap: CheckForceBikeOrSurf runs for the start map too — mount/
        // lock the bike if the screen starts on a Cycling Road tile.
        screen.wild_data_state.load_map(start_map);
        screen.apply_map_entry_transport(start_map, screen.state.player.x, screen.state.player.y);
        screen
    }

    /// `CheckForceBikeOrSurf` applied to the player transport: entering a
    /// Cycling Road tile mounts and locks the bike; a Seafoam current tile
    /// forces the surf state (e.g. falling through a floor hole into the
    /// water — `wWalkBikeSurfState = 2`); entering either gate (or leaving
    /// by FLY/DIG/TELEPORT / blackout) releases the lock and restores
    /// walking. Runs from `OverworldScreen::new`, `commit_pending_warp` and
    /// the connection-walk map swap.
    pub(crate) fn apply_map_entry_transport(&mut self, map: MapId, x: u16, y: u16) {
        match self.forced_bike.enter_map(map, x, y) {
            forced_bike::ForcedBikeMapEntry::Mount => {
                self.state.player.transport = TransportMode::Biking;
            }
            forced_bike::ForcedBikeMapEntry::ForceSurf => {
                self.state.player.transport = TransportMode::Surfing;
            }
            forced_bike::ForcedBikeMapEntry::Dismount => {
                self.state.player.transport = TransportMode::Walking;
            }
            forced_bike::ForcedBikeMapEntry::Keep => {}
        }
    }

    /// CollisionCheckOnWater .stopSurfing across a map connection: a surfer
    /// who crossed onto a passable land tile dismounts on arrival. The new
    /// map's music was already queued by the map swap, so no audio change is
    /// needed here.
    pub(crate) fn dismount_surf_if_on_land(&mut self) {
        if self.state.player.transport != TransportMode::Surfing {
            return;
        }
        let Some(ref md) = self.map_data else {
            return;
        };
        let provider =
            collision::PokemonCollisionProvider::new(self.state.current_map, md.tileset);
        let standing = provider.get_tile_at_position(
            md.tileset,
            &md.blocks,
            md.width,
            self.state.player.x,
            self.state.player.y,
        );
        if !provider.is_water_tile(md.tileset, standing) {
            self.state.player.transport = TransportMode::Walking;
        }
    }

    pub fn set_script_lang(&mut self, lang: &str) {
        self.script_engine.set_lang(lang);
    }

    /// The script engine's current language ("en" / "zh"), when the active
    /// engine exposes it. Drives `t()` dialogue selection in map scenes.
    pub fn script_lang(&self) -> Option<&str> {
        self.script_engine.script_lang()
    }

    /// Core-generated English overworld messages, localized to Chinese at
    /// dialogue construction when `set_script_lang("zh")` is active. Scene
    /// (`@t`) text already resolves upstream and passes through unchanged.
    pub(crate) fn localize_message(&self, text: &str) -> String {
        if self.script_lang() == Some("zh") {
            pokered_data::dialog_text::localize(text)
        } else {
            text.to_string()
        }
    }

    /// Localize raw map.json text pages (full-dialog English → Chinese)
    /// before placeholder resolution and the 2-line page split, so template
    /// matching sees whole dialogs rather than wrapped fragments.
    pub(crate) fn localize_text_pages(
        &self,
        pages: &[pokered_data::map_json::TextPageJson],
    ) -> Vec<pokered_data::map_json::TextPageJson> {
        if self.script_lang() != Some("zh") {
            return pages.to_vec();
        }
        let joined = pages
            .iter()
            .map(|p| format!("{}\n{}", p.line1, p.line2))
            .collect::<Vec<_>>()
            .join("\n");
        let localized = pokered_data::dialog_text::localize(&joined);
        let lines: Vec<String> = localized.split('\n').map(str::to_string).collect();
        let mut out: Vec<pokered_data::map_json::TextPageJson> = lines
            .chunks(2)
            .map(|c| pokered_data::map_json::TextPageJson {
                line1: c.first().cloned().unwrap_or_default(),
                line2: c.get(1).cloned().unwrap_or_default(),
            })
            .collect();
        while matches!(out.last(), Some(p) if p.line1.is_empty() && p.line2.is_empty()) {
            out.pop();
        }
        out
    }

    /// Resolve the scene AST for `map_key` (native interpreter path). In
    /// disk mode (`--scripts-dir`) the provider shadows the embedded ASTs
    /// entirely, mirroring the JS loader's all-or-nothing convention. In
    /// embedded mode the provider only carries runtime injections/overrides
    /// (editor hot reload, asset watcher), so a miss falls back to the
    /// embedded AST — one injected map must not shadow the other 247.
    pub(crate) fn map_scene_ast(&self, map_key: &str) -> Option<dotzuki_engine_dsl::ast::GameScene> {
        if self.scene_ast_provider.disk_mode {
            return self.scene_ast_provider.get_scene(map_key).cloned();
        }
        self.scene_ast_provider
            .get_scene(map_key)
            .cloned()
            .or_else(|| pokered_data::embedded_scenes::get_scene_ast(map_key))
    }

    /// Resolve the shared `shared/pokecenter` scene AST (native path). Same
    /// disk/embedded fallback rule as [`map_scene_ast`](Self::map_scene_ast).
    pub(crate) fn shared_scene_ast(&self) -> Option<dotzuki_engine_dsl::ast::GameScene> {
        if self.scene_ast_provider.disk_mode {
            return self
                .scene_ast_provider
                .get_scene("shared/pokecenter")
                .cloned();
        }
        self.scene_ast_provider
            .get_scene("shared/pokecenter")
            .cloned()
            .or_else(|| pokered_data::embedded_scenes::get_scene_ast("shared/pokecenter"))
    }

    /// YesNoChoice leaves the question in the text window. It is display
    /// state, not an active ShowDialogue that may consume the choice input.
    /// Canonical nurse query, refreshed with the ordinary seeded query inputs.
    pub fn seed_pokecenter_used(&mut self, used: bool) {
        self.script_engine.seed_number("pokecenterUsed", if used { 1.0 } else { 0.0 });
    }
    pub fn displayed_field_dialogue(&self) -> Option<&BedroomDialogue> {
        self.pending_dialogue.as_ref()
            .or(self.cut_retained_dialogue.as_ref())
            .or_else(|| self.choice_question())
            .or_else(|| if self.retain_healing_text || self.retain_field_text {self.last_script_dialogue.as_ref()} else {None})
    }

    pub(crate) fn choice_question(&self) -> Option<&BedroomDialogue> {
        if self.pending_choice.is_some()
            || self.active_script_effect.as_ref().is_some_and(|effect| effect.is_choice()) {
            self.last_script_dialogue.as_ref()
        } else {
            None
        }
    }

    /// FoundItemText has no ManualTextScroll prompt while its jingle plays.
    /// Visible menu labels may precede the actual HandleMenuInput poll.
    pub fn choice_accepts_input(&self) -> bool {
        self.pending_choice.as_ref().is_some_and(|choice| choice.input_enabled)
    }

    pub fn dialogue_needs_button(&self) -> bool {
        if let Some(super::script_bridge::ScriptEffect::FieldRewardText { state }) = &self.active_script_effect {
            return state.needs_button();
        }
        let native_page = self.pending_dialogue.as_ref().is_some_and(|d| d.has_more_pages());
        match self.active_script_effect.as_ref() {
            Some(super::script_bridge::ScriptEffect::PokecenterNurseOffer { state }) => return state.needs_button(native_page),
            Some(super::script_bridge::ScriptEffect::PokecenterFarewell { state }) => return state.needs_button(native_page),
            _ => {},
        }
        if let Some(super::script_bridge::ScriptEffect::FieldCryContinuation { state }) = &self.active_script_effect {
            return state.needs_button();
        }
        let effect = match self.active_script_effect.as_ref() {
            Some(super::script_bridge::ScriptEffect::GivePokemon { flow: Some(flow), .. }) => Some(flow.child.as_ref()),
            other => other,
        };
        !self.choice_accepts_input()
            && !(self.retain_field_text && self.pending_dialogue.is_none())
            && !self.active_script_effect.as_ref().is_some_and(|effect| effect.is_choice())
            && !matches!(effect, Some(super::script_bridge::ScriptEffect::ShowItemDialogue { .. }))
    }

    /// The Machop continuation has authored PARA/CONT cursor writes; its
    /// final DONE returns to an outer ACK without drawing another arrow.
    /// Other text callers keep their existing cursor presentation policy.
    pub fn dialogue_shows_prompt_arrow(&self) -> bool {
        if let Some(super::script_bridge::ScriptEffect::FieldRewardText { state }) = &self.active_script_effect {
            return state.shows_arrow();
        }
        if let Some(super::script_bridge::ScriptEffect::PokecenterFarewell { state }) = &self.active_script_effect {
            return state.shows_arrow(self.pending_dialogue.as_ref().is_some_and(|d| d.has_more_pages()));
        }
        if let Some(super::script_bridge::ScriptEffect::FieldCryContinuation { state }) = &self.active_script_effect {
            state.shows_prompt_arrow()
        } else {
            self.dialogue_needs_button()
        }
    }

    /// Release only the explicitly retained inner-text window. Ordinary
    /// dialogue/choice/healing owners keep their existing lifecycle.
    pub fn clear_retained_field_text(&mut self) {
        if self.retain_field_text {
            self.retain_field_text = false;
            self.last_script_dialogue = None;
        }
    }

    /// Drop a suspended poison caller when ordinary save loading or reset
    /// replaces its party. Frame snapshots preserve the caller instead.
    pub fn clear_field_poison(&mut self) {
        if self.poison_flow.take().is_some() {
            self.pending_dialogue = None;
        }
        if self.poison_step_warp_sound.take().is_some() {
            self.pending_warp = None;
            self.warp_fade_state = WarpFadeState::Idle;
        }
    }

    /// Set the configured dialogue delay (1/3/5 frames per character).
    pub fn set_text_delay_frames(&mut self, frames: u16) {
        self.text_delay_frames = frames.max(1);
    }

    /// Restore SRAM's wLastMap so exits still lead outside after CONTINUE.
    /// Underground entrance scripts own their exit map and take precedence.
    pub fn restore_saved_last_map(&mut self, saved_map_id: u8) {
        self.last_map = super::map_loading::scripted_last_map(self.state.current_map)
            .or_else(|| MapId::from_u8(saved_map_id))
            .or(self.last_map);
    }

    /// Whether a map load or snapshot restore replaced the query host.
    pub fn script_queries_need_seed(&self) -> bool {
        self.script_queries_need_seed
    }

    /// Seed the script engine's synchronous query state from the persistent
    /// game data. The app layer calls this each frame *before* `update_frame`
    /// so `@if`-style script conditions (`hasItem`, `getMoney`, `hasMoney`,
    /// `getPokedexOwnedCount`, `getPokedexSeenCount`, `getPlayerFacing`,
    /// `getRivalStarter`, `getBadgeCount`) see up-to-date values.
    pub fn seed_script_query_state(
        &mut self,
        money: u32,
        bag_const_names: &[String],
        dex_owned: u8,
        dex_seen: u8,
        rival_starter: u8,
        player_starter: u8,
        party_species: &[String],
        coins: u16,
        obtained_badges: u8,
        game_version: u8,
    ) {
        let facing = match self.state.player.facing {
            Direction::Up => "up",
            Direction::Down => "down",
            Direction::Left => "left",
            Direction::Right => "right",
        };
        self.script_engine.seed_number("money", money as f64);
        self.script_engine.seed_number("coins", coins as f64);
        self.script_engine.seed_number("gameVersion", game_version as f64);
        self.wild_data_state.set_version(
            if game_version == 1 { pokered_data::wild_data::GameVersion::Blue } else { pokered_data::wild_data::GameVersion::Red },
            self.state.current_map,
        );
        self.player_coins = coins;
        self.script_engine.seed_set("bag", bag_const_names);
        self.script_bag_names = bag_const_names.to_vec();
        self.script_engine.seed_set("party", party_species);
        for (i, species) in party_species.iter().enumerate() {
            self.script_engine.seed_text(&format!("partySpecies{i}"), species);
        }
        self.script_party_species = party_species.to_vec();
        self.script_engine
            .seed_number("pokedexOwned", dex_owned as f64);
        self.script_engine
            .seed_number("pokedexSeen", dex_seen as f64);
        self.script_engine.seed_text("playerFacing", facing);
        self.script_engine
            .seed_number("rivalStarter", rival_starter as f64);
        self.script_engine
            .seed_number("playerStarter", player_starter as f64);
        self.player_starter = player_starter;
        self.script_engine
            .seed_number("obtainedBadges", obtained_badges as f64);
        self.script_queries_need_seed = false;
        self.mix_script_rng();
    }

    /// Supply quantities as well as names for transactional gift checks.
    pub fn seed_script_bag_quantities(&mut self, bag: &crate::items::inventory::Inventory<{crate::items::inventory::BAG_ITEM_CAPACITY}>) {
        self.script_bag_snapshot = Some(bag.clone());
    }

    /// Feed real entropy from the overworld RNG into the script-side RNG so
    /// `game.showRandomText(...)` (flavor-text pools) varies between plays.
    /// Scripts have no Math.random/Date.now, so randomness must come from
    /// here. Cheap and allocation-free; the app calls it every frame, while
    /// [`Self::seed_script_query_state`] only runs when its inputs change.
    pub fn mix_script_rng(&mut self) {
        self.script_engine
            .mix_rng(rand::RngCore::next_u64(&mut self.rng));
    }

    /// Display name of the player's chosen starter Pokémon, used to resolve
    /// the `<STARTER>` placeholder in dialogue text (e.g. Oak's "first left
    /// with <STARTER>!" line in ChampionsRoom). Uses `player_starter` from the
    /// save data; falls back to the lead party member when unset (old saves),
    /// then to the empty string when the party is empty or unknown.
    pub fn starter_display_name(&self) -> String {
        if self.player_starter != 0 {
            return pokered_data::species::Species::from_index_id(self.player_starter).pascal_name();
        }
        self.script_party_species.first().cloned().unwrap_or_default()
    }

    /// Seed the strict Name Rater OT match for all six slots, clearing stale entries.
    pub fn seed_party_rename_query_state(&mut self, can_rename: &[bool]) {
        for i in 0..6 {
            self.script_engine.seed_number(
                &format!("partyCanRename{i}"),
                if can_rename.get(i).copied().unwrap_or(false) {
                    1.0
                } else {
                    0.0
                },
            );
        }
    }

    /// Species identity for PlayCry, independent of the stored nickname.
    pub fn seed_daycare_species(&mut self, species: &str) {
        self.script_engine.seed_text("daycareMonSpecies", species);
    }

    /// Seed the Day Care + per-party query state consumed by the Day Care
    /// scene (`isDaycareInUse`, `getDaycareMonName`, `getDaycareLevelsGrown`,
    /// `getDaycareCost`, `getPartyCount`, `getPartyMonName`,
    /// `partyMonKnowsHm`). The app layer computes the grown-levels/cost from
    /// `game_data.daycare` and passes per-party display names + HM flags.
    /// Called each frame before `update_frame`, alongside
    /// [`Self::seed_script_query_state`].
    #[allow(clippy::too_many_arguments)]
    pub fn seed_daycare_query_state(
        &mut self,
        in_use: bool,
        mon_name: &str,
        levels_grown: u8,
        cost: u32,
        party_names: &[String],
        party_knows_hm: &[bool],
    ) {
        if !self.script_dialogue_names.iter().map(String::as_str).eq(
            party_names.iter().map(String::as_str)
                .chain(core::iter::once(mon_name)),
        ) {
            self.script_dialogue_names.clear();
            self.script_dialogue_names.extend(party_names.iter().cloned());
            self.script_dialogue_names.push(mon_name.to_string());
        }
        self.script_engine
            .seed_number("daycareInUse", if in_use { 1.0 } else { 0.0 });
        self.script_engine.seed_text("daycareMonName", mon_name);
        self.script_engine
            .seed_number("daycareLevelsGrown", levels_grown as f64);
        self.script_engine.seed_number("daycareCost", cost as f64);
        self.script_engine
            .seed_number("partyCount", party_names.len() as f64);
        for (i, name) in party_names.iter().enumerate() {
            self.script_engine.seed_text(&format!("partyName{i}"), name);
        }
        for (i, hm) in party_knows_hm.iter().enumerate() {
            self.script_engine
                .seed_number(&format!("partyKnowsHm{i}"), if *hm { 1.0 } else { 0.0 });
        }
    }

    pub fn reload_scene_script(&mut self, map_key: &str, js: &str) {
        self.script_loader.register_script(map_key, js);
        if map_key == crate::overworld::script_bridge::map_id_to_script_key(self.state.current_map) {
            #[cfg(feature = "script-boa")]
            let _ = self.script_engine.load_script(js);
            #[cfg(not(feature = "script-boa"))]
            log::warn!(
                target: "pokered::overworld",
                "[NativeScript] reload_scene_script: JS-only reload is a Boa-path seam; \
                 use reload_scene_source (raw .scene) on the native engine"
            );
        }
    }

    /// Asset-watcher hot reload from the raw `.scene` source — works on both
    /// engines: the native path recompiles the DSL to an AST and reloads the
    /// current map's engine; the Boa path compiles to JS and reloads.
    pub fn reload_scene_source(&mut self, map_key: &str, source: &str) -> Result<(), String> {
        #[cfg(all(not(feature = "script-boa"), not(target_os = "none")))]
        {
            let scene = dotzuki_engine_dsl::compiler::compile_scene_to_ast(source, map_key)?;
            self.scene_ast_provider
                .scenes
                .insert(map_key.to_string(), scene.clone());
            if map_key == crate::overworld::script_bridge::map_id_to_script_key(self.state.current_map)
            {
                let shared = self.shared_scene_ast();
                #[cfg_attr(not(feature = "script-boa"), allow(irrefutable_let_patterns))]
                if let super::native_script::OverworldScriptEngine::Native(engine) =
                    &mut self.script_engine
                {
                    if let Some(scene) = &shared {
                        engine.register_shared_scene(scene);
                    }
                    engine.load_map(map_key, &scene);
                }
            }
        }
        #[cfg(all(not(feature = "script-boa"), target_os = "none"))]
        {
            let _ = (map_key, source);
            return Err("hot reload is not supported on bare metal".to_string());
        }
#[cfg(feature = "script-boa")]
        {
            let js = dotzuki_engine_dsl::compiler::compile_scene_to_js(source, map_key)?;
            self.reload_scene_script(map_key, &js);
        }
        Ok(())
    }

    /// Editor hot-reload from the raw `.scene` source with an optional
    /// `script_config.json` — the browser editor's WYSIWYG injection seam
    /// after the de-Boa refactor (compiled JS is only meaningful on the Boa
    /// path; the native default recompiles the DSL to an AST). When `map_key`
    /// is the current map the map is fully reloaded (`load_map_script`:
    /// config + triggers + `on_load`, same as re-entering the map), so a
    /// saved `.scene` edit shows up in the running game without a rebuild.
    ///
    /// Native path: `compile_scene_to_ast` + register in
    /// `scene_ast_provider.scenes`, register the config JSON when given,
    /// then re-enter the map via `load_map_script`.
    ///
    /// Boa path: `compile_scene_to_js` + `hot_reload_map_scripts`.
    pub fn reload_scene_with_config(
        &mut self,
        map_key: &str,
        source: &str,
        config_json: Option<&str>,
    ) -> Result<(), String> {
        #[cfg(all(not(feature = "script-boa"), not(target_os = "none")))]
        {
            let scene = dotzuki_engine_dsl::compiler::compile_scene_to_ast(source, map_key)?;
            self.scene_ast_provider
                .scenes
                .insert(map_key.to_string(), scene);
            if let Some(json) = config_json {
                self.script_loader
                    .register_config_json(map_key, json)
                    .map_err(|e| format!("config JSON for '{map_key}': {e}"))?;
            }
            if map_key == crate::overworld::script_bridge::map_id_to_script_key(self.state.current_map)
            {
                // Full map-entry reload: `load_map_script` re-creates the
                // native engine, re-registers the shared + map scene ASTs
                // (now including the injected one), re-applies the config
                // and triggers, seeds flags and re-runs `on_load` — exactly
                // like re-entering the map. No separate engine.load_map call
                // here; that would double-load.
                self.load_map_script(self.state.current_map);
            }
        }
        #[cfg(all(not(feature = "script-boa"), target_os = "none"))]
        {
            let _ = (map_key, source, config_json);
            return Err("hot reload is not supported on bare metal".to_string());
        }
        #[cfg(feature = "script-boa")]
        {
            let js = dotzuki_engine_dsl::compiler::compile_scene_to_js(source, map_key)?;
            self.hot_reload_map_scripts(map_key, &js, config_json)?;
        }
        Ok(())
    }

    /// Editor hot-reload: register (or override) a compiled scene script and
    /// optional `script_config.json` for a map key, then — when the key is
    /// the current map — fully reload the script engine, config and triggers
    /// (`load_map_script`), so a saved `.scene` edit shows up in the running
    /// game without a rebuild. This is the runtime seam the browser editor's
    /// WYSIWYG preview feeds after saving a script.
    pub fn hot_reload_map_scripts(
        &mut self,
        map_key: &str,
        js: &str,
        config_json: Option<&str>,
    ) -> Result<(), String> {
        self.script_loader.register_script(map_key, js);
        if let Some(json) = config_json {
            self.script_loader
                .register_config_json(map_key, json)
                .map_err(|e| format!("config JSON for '{map_key}': {e}"))?;
        }
        if map_key == crate::overworld::script_bridge::map_id_to_script_key(self.state.current_map)
        {
            #[cfg(feature = "script-boa")]
            self.load_map_script(self.state.current_map);
            #[cfg(not(feature = "script-boa"))]
            log::warn!(
                target: "pokered::overworld",
                "[NativeScript] hot_reload_map_scripts: the native engine reloads from .scene \
                 source (reload_scene_source), not compiled JS — config updated, script kept"
            );
        }
        Ok(())
    }

    /// Editor warp: teleport the player to `map` at block coordinates `x`,
    /// `y` through the normal fade transition (same as stepping on a warp
    /// tile — sets the pending warp AND starts the fade-out; without the
    /// fade state the warp would never be committed).
    pub fn warp_to_map(&mut self, map: MapId, x: u8, y: u8) {
        self.pending_warp = Some(PendingWarp {
            dest_map: map,
            dest_x: x,
            dest_y: y,
            save_last_map: false,
            // Editor/debug warp: plain fade transition, no EnterMapAnim.
            arrival_spin: false,
        });
        self.warp_fade_state = WarpFadeState::FadingOut {
            frames_remaining: WARP_FADE_OUT_FRAMES,
        };
    }

    /// Resolve a safe editor-warp destination on `map`. Coordinates are player
    /// units (2 tiles per unit — the same space as map.json warp coordinates),
    /// so `(0, 0)` is never a valid spot and means "pick a good default".
    ///
    /// Candidate order:
    /// 1. the requested position, when given, in-bounds and walkable;
    /// 2. the map's own warp spots (placed on walkable tiles by the original
    ///    data), then the map center;
    /// 3. a spiral scan from the center for the nearest walkable position;
    /// 4. a clamped `(1, 1)` fallback.
    ///
    /// Walkability uses the same tile rules as movement collision
    /// (`overworld::update::is_script_walkable_tile`), so the player can never
    /// be warped onto a roof, wall or water tile.
    pub fn resolve_editor_warp_position(&self, map: MapId, requested: Option<(u8, u8)>) -> (u8, u8) {
        let (map_data, _npc) =
            crate::overworld::map_data_loading::load_full_map_data(map, self.game_data.tileset_provider());
        let w_units = (map_data.width as u16) * 2;
        let h_units = (map_data.height as u16) * 2;
        let walkable = |x: u16, y: u16| {
            crate::overworld::update::is_script_walkable_tile(&map_data, x, y)
        };

        if let Some((rx, ry)) = requested {
            let (rx, ry) = (rx as u16, ry as u16);
            if rx < w_units && ry < h_units && walkable(rx, ry) {
                return (rx as u8, ry as u8);
            }
        }

        // Default candidates: the map's own warp spots first, then the center.
        let mut candidates: Vec<(u16, u16)> = map_data
            .warps
            .iter()
            .map(|w| (w.x as u16, w.y as u16))
            .collect();
        candidates.push((w_units / 2, h_units / 2));
        for (x, y) in candidates {
            if x < w_units && y < h_units && walkable(x, y) {
                return (x.min(255) as u8, y.min(255) as u8);
            }
        }

        // Spiral scan from the center — expanding square rings, each cell once.
        let (cx, cy) = (w_units as i32 / 2, h_units as i32 / 2);
        let max_r = w_units.max(h_units) as i32;
        for r in 0..=max_r {
            for x in -r..=r {
                for y in [cy - r, cy + r] {
                    if x + cx >= 0 && y >= 0 && (x + cx) < w_units as i32 && y < h_units as i32
                        && walkable((x + cx) as u16, y as u16)
                    {
                        return ((x + cx).min(255) as u8, y.min(255) as u8);
                    }
                }
            }
            for y in -r..=r {
                for x in [cx - r, cx + r] {
                    if x >= 0 && y + cy >= 0 && x < w_units as i32 && (y + cy) < h_units as i32
                        && walkable(x as u16, (y + cy) as u16)
                    {
                        return (x.min(255) as u8, (y + cy).min(255) as u8);
                    }
                }
            }
        }
        (1, 1)
    }

    /// Snapshot of all live flags (bits + extras) as a name→value map.
    pub fn script_flags(&self) -> HashMap<String, bool> {
        self.unified_flags.to_hashmap()
    }

    /// Label of the currently active script effect (e.g. "ShowDialogue",
    /// "FollowNpc") for debug/test observability, or `None` when no
    /// storyline command is being processed.
    pub fn active_script_effect_label(&self) -> Option<String> {
        self.active_script_effect.as_ref().map(|e| {
            // `Debug` of an enum value is `Variant { .. }` / `Variant(..)`;
            // keep just the variant name.
            let dbg = format!("{:?}", e);
            dbg.split([' ', '(']).next().unwrap_or(&dbg).to_string()
        })
    }

    /// Structured JSON form of the active script effect (progress fields
    /// included, e.g. Delay countdown / move-path state / choice cursor),
    /// or `None` when no storyline command is being processed.
    pub fn active_script_effect_value(&self) -> Option<serde_json::Value> {
        self.active_script_effect
            .as_ref()
            .map(|e| e.to_debug_json())
    }

    /// True when the storyline script engine is idle — no script loaded or
    /// running, so no cutscene owns the game and the player has control.
    pub fn script_engine_idle(&self) -> bool {
        self.script_engine.is_idle()
    }

    /// True while a sight trainer's engage-intro ("!" bubble + walk-up) or
    /// before-battle text is pending — a trainer dialogue/battle is
    /// imminent. Observability for agent navigation/travel (M3): an
    /// intro in flight reads as "dialogue incoming", not as an opaque
    /// script interruption.
    pub fn trainer_encounter_pending(&self) -> bool {
        self.trainer_encounter_intro.is_some() || self.trainer_intro_text_pending.is_some()
    }

    /// Draw the next byte from the overworld RNG stream (agent M5).
    /// App-side rolls that must reproduce under a pinned seed (wild DV
    /// bytes, trainer ID, gift DVs) go through this accessor.
    pub fn next_rng_u8(&mut self) -> u8 {
        use rand::Rng;
        self.rng.gen()
    }

    /// Replace the overworld RNG stream with a seeded one (agent M5).
    /// Same SmallRng algorithm the default constructor draws from
    /// entropy — unseeded behavior is unchanged.
    pub fn set_rng_seed(&mut self, seed: u64) {
        self.rng = crate::rng::SeededRng::seed_from_u64(seed);
    }

    pub fn set_script_flags(&mut self, flags: HashMap<String, bool>) {
        self.unified_flags.merge_from(&flags);
    }

    /// Replace the event-flag bit array from SRAM bytes (the original
    /// `wEventFlags` region). Runtime-only extras are left untouched.
    pub fn set_event_flags_bytes(&mut self, bytes: &[u8]) {
        self.unified_flags.load_event_bytes(bytes);
        // Flags arrived after NPC spawn (save load): re-seed trainer
        // defeated state for the current map.
        self.restore_trainer_defeated_flags(self.state.current_map);
    }

    /// Set a script flag on BOTH the persistent `unified_flags` and the live
    /// script engine's flag store, so a running scene's `getFlag(...)` observes
    /// the change immediately (the engine is otherwise seeded only at map load).
    /// Used by the debug server's `SetFlag` command.
    pub fn set_flag_live(&mut self, name: &str, value: bool) {
        self.unified_flags.set_flag(name, value);
        self.script_engine.set_flag(name, value);
    }

    /// The application owns the inventory, so the blocking field routine
    /// emits its RemoveUsedItem completion once instead of removing early.
    pub fn take_escape_rope_consumption(&mut self) -> bool {
        core::mem::take(&mut self.escape_rope_consumption_pending)
    }

    /// Typed variant of `set_flag_live`: sets an `EventFlag` bit in BOTH
    /// the persistent `unified_flags` and the live script engine's flag
    /// store, so a running scene's `getFlag(...)` observes the change
    /// immediately (e.g. the after-battle talk text of a trainer that was
    /// just beaten through the sight/talk path).
    pub fn set_event_flag_live(&mut self, flag: pokered_data::event_flags::EventFlag) {
        self.unified_flags.set(flag);
        self.script_engine.set_flag(flag.name(), true);
    }

    /// Use a bag item from the overworld ITEM menu. Applies the field effect and
    /// sets `pending_dialogue` with the result message. Returns `true` if the
    /// item should be consumed (removed from the bag) by the caller.
    ///
    /// `last_blackout_map` is `wLastBlackoutMap` from the persistent game data
    /// (the map the player last healed at); the ESCAPE ROPE warp target is the
    /// fly point of that map, exactly like TELEPORT / DIG (see below).
    pub fn use_field_item(
        &mut self,
        item: pokered_data::items::ItemId,
        last_blackout_map: MapId,
    ) -> bool {
        self.use_field_item_with_result(item, last_blackout_map).consumed
    }

    pub(crate) fn item_use_not_time_message(&self) -> String {
        format!("OAK: {}!\nThis isn't the\ntime to use that!", self.player_name)
    }

    pub(crate) fn is_facing_locked_card_key_door(&self) -> bool {
        use dotzuki_engine::overworld::Direction;
        let (dx, dy): (i32, i32) = match self.state.player.facing {
            Direction::Up => (0, -1),
            Direction::Down => (0, 1),
            Direction::Left => (-1, 0),
            Direction::Right => (1, 0),
        };
        let fx = self.state.player.x as i32 + dx;
        let fy = self.state.player.y as i32 + dy;
        if fx < 0 || fy < 0 {
            return false;
        }
        let bx = (fx as u32) / 2;
        let by = (fy as u32) / 2;
        let doors = crate::overworld::map_loading::silph_card_key_doors(self.state.current_map);
        if !doors.iter().any(|&(dx, dy, _)| dx == bx && dy == by) {
            return false;
        }
        let Some(ref map_data) = self.map_data else {
            return true;
        };
        let idx = (by as usize) * (map_data.width as usize) + (bx as usize);
        let open_block = if self.state.current_map == MapId::SilphCo11F { 3 } else { 14 };
        map_data.blocks.get(idx).copied().is_some_and(|b| b != open_block)
    }

    /// Includes the original ItemMenuLoop / CloseStartMenu disposition.
    pub fn use_field_item_with_result(
        &mut self,
        item: pokered_data::items::ItemId,
        last_blackout_map: MapId,
    ) -> FieldItemUseResult {
        use pokered_data::event_flags::EventFlag;
        use pokered_data::items::ItemId;

        let mut consumed = false;
        let mut closes_bag = false;
        // `Some(text)` shows a message on return to the field; `None` means the
        // item already triggered an animated action (e.g. the ESCAPE ROPE warp)
        // and no lingering dialogue should be shown.
        let msg: Option<String> = match item {
            // POKe FLUTE: on Route 12 / 16, before the Snorlax is beaten, wake it
            // (sets the FIGHT flag so talking to it starts the battle). Elsewhere
            // it just plays. (Original ItemUsePokeFlute; a key item, not consumed.)
            ItemId::PokeFlute => {
                closes_bag = true;
                let pos = (self.state.player.x, self.state.player.y);
                let woke = match self.state.current_map {
                    MapId::Route12
                        if !self
                            .unified_flags
                            .check(EventFlag::EVENT_BEAT_ROUTE12_SNORLAX)
                            && matches!(pos, (9, 62) | (10, 61) | (10, 63) | (11, 62)) =>
                    {
                        self.set_flag_live("EVENT_FIGHT_ROUTE12_SNORLAX", true);
                        true
                    }
                    MapId::Route16
                        if !self
                            .unified_flags
                            .check(EventFlag::EVENT_BEAT_ROUTE16_SNORLAX)
                            && matches!(pos, (27, 10) | (25, 10)) =>
                    {
                        self.set_flag_live("EVENT_FIGHT_ROUTE16_SNORLAX", true);
                        true
                    }
                    _ => false,
                };
                Some(if woke {
                    // PlayedFluteHadEffectText (engine/items/item_effects.asm:1794-1811):
                    // when the flute had an effect outside battle, the original
                    // stops the music, plays SFX_POKEFLUTE, then restarts the map
                    // music.
                    self.audio_requests.push(OverworldAudioRequest::PlayPokeFlute {
                        map: self.state.current_map,
                    });
                    format!("{} played the\nPOKe FLUTE.", self.player_name)
                } else {
                    "Played the POKe\nFLUTE.\n\nNow, that's a\ncatchy tune!".to_string()
                })
            }
            // BICYCLE: toggle riding, which halves the frames-per-step (Biking = 4
            // vs Walking = 8). Can't ride while SURFING; on the Cycling Road the
            // forced-bike lock (BIT_ALWAYS_ON_BIKE) refuses to get off — the item
            // menu check at engine/menus/start_sub_menus.asm:374-379 prints
            // CannotGetOffHereText ("You can't get off here.").
            ItemId::Bicycle => {
                if self.forced_bike.active {
                    Some("You can't get off\nhere.".to_string())
                } else {
                    Some(match self.state.player.transport {
                        TransportMode::Surfing => self.item_use_not_time_message(),
                        TransportMode::Biking => {
                            self.state.player.transport = TransportMode::Walking;
                            closes_bag = true;
                            // ItemUseBicycle calls PlayDefaultMusic after changing
                            // transport, before printing the result message.
                            self.audio_requests.push(OverworldAudioRequest::PlayMapMusic {
                                map: self.state.current_map,
                            });
                            format!("{} got off\nthe BICYCLE.", self.player_name)
                        }
                        TransportMode::Walking => {
                            let map_override = matches!(
                                self.state.current_map,
                                MapId::Route23 | MapId::IndigoPlateau
                            );
                            let tileset_allowed = self.map_data.as_ref().is_some_and(|map| {
                                matches!(
                                    map.tileset.id(),
                                    0 | 3 | 11 | 14 | 17 // OVERWORLD/FOREST/UNDERGROUND/SHIP_PORT/CAVERN
                                )
                            });
                            if map_override || tileset_allowed {
                                self.state.player.transport = TransportMode::Biking;
                                closes_bag = true;
                                self.audio_requests.push(OverworldAudioRequest::PlayMapMusic {
                                    map: self.state.current_map,
                                });
                                format!("{} got on the\nBICYCLE!", self.player_name)
                            } else {
                                "No cycling\nallowed here.".to_string()
                            }
                        }
                    })
                }
            },
            // TOWN MAP: the bag opens the scrollable KANTO viewer
            // (`GameScreen::TownMap`, pokered-app) before reaching here; this
            // text only answers direct callers of the field-item path.
            ItemId::TownMap => Some("You checked the\nTOWN MAP.".to_string()),
            // These have dedicated ItemUsePtrTable handlers in Gen I; they do
            // not use the generic OAK refusal shown for unusable items.
            ItemId::Pokedex => None,
            ItemId::CoinCase => Some(format!("Coins\n{}", self.player_coins)),
            ItemId::OaksParcel => Some("This isn't yours\nto use!".to_string()),
            // ESCAPE ROPE / DIG (ItemUseEscapeRope, engine/items/
            // item_effects.asm:1492-1528): usable only in a dungeon — a map
            // whose tileset is in EscapeRopeTilesets (FOREST/CEMETERY/CAVERN/
            // FACILITY/INTERIOR, data/tilesets/escape_rope_tilesets.asm) —
            // and never in Agatha's Room. On success it sets BIT_FLY_WARP |
            // BIT_ESCAPE_WARP; LoadSpecialWarpData (engine/overworld/
            // special_warps.asm:76-80) then warps to wLastBlackoutMap's fly
            // point — the last Pokémon Center the player healed at
            // (SetLastBlackoutMap, engine/events/set_blackout_map.asm:1-23).
            // DIG reuses this whole flow via wPseudoItemID
            // (start_sub_menus.asm:195-199); only the bag path consumes the
            // item (RemoveUsedItem is skipped for the move).
            ItemId::EscapeRope => {
                let in_dungeon = self
                    .map_data
                    .as_ref()
                    .map(|m| hm_effects::is_escape_rope_tileset(m.tileset))
                    .unwrap_or(false);
                let in_agathas_room = self.state.current_map == MapId::AgathasRoom;
                if in_dungeon && !in_agathas_room {
                    let dest = hm_effects::fly_destination_for_map(last_blackout_map)
                        .or_else(|| hm_effects::fly_destination_for_map(MapId::PalletTown))
                        .expect("Pallet Town always has a fly point");
                    self.pending_warp = Some(PendingWarp {
                        dest_map: dest.map,
                        dest_x: dest.x,
                        dest_y: dest.y,
                        save_last_map: false,
                        // ItemUseEscapeRope sets BIT_FLY_WARP
                        // (item_effects.asm:1509) → the arrival plays
                        // EnterMapAnim's spin-in.
                        arrival_spin: true,
                    });
                    // _LeaveMapAnim (BIT_ESCAPE_WARP): spin in place, rise
                    // off screen, then GBFadeOutToWhite — the fade starts
                    // when the spin finishes.
                    self.warp_fade_to_white = true;
                    self.teleport_spin = Some(presentation::TeleportSpinState::new(
                        self.state.player.facing,
                        presentation::TELEPORT_SPIN_FACINGS,
                    ));
                    self.escape_rope_delay_frames = 30;
                    self.escape_rope_consumption_pending = false;
                    consumed = true;
                    closes_bag = true;
                    None
                } else {
                    Some(self.item_use_not_time_message())
                }
            }
            // ITEMFINDER (ItemUseItemfinder, engine/items/item_effects.asm:1920-1941
            // + HiddenItemNear, engine/items/itemfinder.asm): if an unobtained
            // hidden item on this map is within the scan window (±4 tiles in Y,
            // -4/+5 in X — the original's asymmetric range), play the ding pair
            // (SFX_HEALING_MACHINE + SFX_PURCHASE) four times and answer "Yes!";
            // otherwise "Nope!". Key item — never consumed. Coins are NOT
            // detected (HiddenItemCoords only).
            //
            // The original plays each SFX with PlaySoundWaitForCurrent, so the
            // eight sounds run sequentially and the result text appears only
            // after the final PURCHASE ends. `itemfinder_dings` blocks the
            // overworld for those exact per-track lifetimes.
            ItemId::Itemfinder => {
                closes_bag = true;
                let found = pokered_data::hidden_items::hidden_item_near(
                    self.state.current_map,
                    self.state.player.x as u8,
                    self.state.player.y as u8,
                    |i| crate::overworld::hidden_items::check_obtained(&self.hidden_item_flags, i),
                );
                if found {
                    self.audio_requests.push(OverworldAudioRequest::PlaySound {
                        sound_id: "SFX_HEALING_MACHINE".to_string(),
                    });
                    self.itemfinder_dings = Some((
                        7,
                        crate::overworld::hidden_items::ITEMFINDER_HEALING_MACHINE_FRAMES,
                    ));
                    None
                } else {
                    Some(crate::overworld::hidden_items::ITEMFINDER_NOTHING_MESSAGE.to_string())
                }
            }
            // REPEL / SUPER REPEL / MAX REPEL (ItemUseRepel &
            // ItemUseRepelCommon, engine/items/item_effects.asm:1532-1541 &
            // 1622-1628): set wRepelRemainingSteps to 100/200/250. Field-only,
            // consumed. The wild-encounter check suppresses battles below the
            // lead mon's level while steps remain (update.rs).
            ItemId::Repel | ItemId::SuperRepel | ItemId::MaxRepel => {
                self.state.repel_steps = match item {
                    ItemId::Repel => 100,
                    ItemId::SuperRepel => 200,
                    _ => 250,
                };
                consumed = true;
                let name = pokered_data::item_data::get_item_data(item)
                    .map(|d| d.name)
                    .unwrap_or("REPEL");
                Some(format!("{} used\n{}!", self.player_name, name))
            }
            // OLD ROD / GOOD ROD / SUPER ROD (ItemUseOldRod / ItemUseGoodRod /
            // ItemUseSuperRod, engine/items/item_effects.asm:1826-1889): key
            // items, never consumed. Fishing is possible only facing a
            // shore/water tile while not surfing; on a bite the hooked mon's
            // wild battle starts once the result text is dismissed.
            ItemId::OldRod | ItemId::GoodRod | ItemId::SuperRod => {
                let rod = crate::overworld::fishing::RodKind::from_item(item)
                    .expect("rod item maps to a rod kind");
                let text = self.use_fishing_rod(rod);
                closes_bag = self.pending_fishing.is_some();
                Some(text)
            }
            // CARD KEY (ItemUseCardKey, engine/items/item_effects.asm:1554-1603):
            // when facing a locked Silph Co. card-key door tile, closes the bag
            // and prints "<PLAYER> used CARD KEY!" (preserving the original's
            // BIT_UNUSED_CARD_KEY no-op — actual unlocking is PrintCardKeyText
            // on A-press); elsewhere falls through to Oak's NotTime refusal.
            ItemId::CardKey => {
                if self.is_facing_locked_card_key_door() {
                    closes_bag = true;
                    Some(format!("{} used\nCARD KEY!", self.player_name))
                } else {
                    Some(self.item_use_not_time_message())
                }
            }
            // Anything else can't be used from the field.
            _ => Some(self.item_use_not_time_message()),
        };
        if let Some(text) = msg {
            let text = self.localize_message(&text);
            self.pending_dialogue = Some(BedroomDialogue::from_message(&text));
        }
        if !self.audio_requests.is_empty() {
            self.preserve_audio_requests_next_frame = true;
        }
        FieldItemUseResult { consumed, closes_bag }
    }

    /// Gen-1 DisplayRepelWoreOffText (home/text_script.asm:209): when the last
    /// REPEL step is taken, the "REPEL's effect wore off." text shows INSTEAD
    /// of that step's wild-encounter roll.
    ///
    /// [`repel_wore_off`](Self::repel_wore_off) is the pure predicate (the
    /// movement update needs it before it can mutate `self` again);
    /// [`show_repel_wore_off_message`](Self::show_repel_wore_off_message)
    /// queues the text.
    pub(crate) fn repel_wore_off(&self, repel_before: u16) -> bool {
        repel_before > 0 && self.state.repel_steps == 0
    }

    /// Queue the "REPEL's effect wore off." text (unless a dialogue is
    /// already up). The caller skips the current step's encounter check,
    /// matching wild_encounters.asm `.lastRepelStep`.
    pub(crate) fn show_repel_wore_off_message(&mut self) {
        if self.pending_dialogue.is_none() {
            self.pending_dialogue =
                Some(BedroomDialogue::from_message(
                    &self.localize_message("REPEL's effect\nwore off."),
                ));
        }
    }

    /// Set the encounter cooldown after returning from a battle.
    /// Matches the original game's EnterMap logic in home/overworld.asm:
    /// when BIT_WILD_ENCOUNTER_COOLDOWN is set (after battle), it sets
    /// wNumberOfNoRandomBattleStepsLeft = 3.
    pub fn set_post_battle_encounter_cooldown(&mut self) {
        self.state.encounter_cooldown = 3;
    }

    pub fn cutscene_manager(&self) -> &CutsceneManager {
        &self.cutscene_manager
    }

    pub fn cutscene_manager_mut(&mut self) -> &mut CutsceneManager {
        &mut self.cutscene_manager
    }

    pub fn unified_flags(&self) -> &event_flags::EventFlags {
        &self.unified_flags
    }

    pub fn unified_flags_mut(&mut self) -> &mut event_flags::EventFlags {
        &mut self.unified_flags
    }

    pub fn toggleable_object_flags(
        &self,
    ) -> &[u8; pokered_data::toggleable_objects::TOGGLEABLE_OBJECT_FLAGS_SIZE] {
        &self.toggleable_object_flags
    }

    pub fn set_toggleable_object_flags(
        &mut self,
        flags: [u8; pokered_data::toggleable_objects::TOGGLEABLE_OBJECT_FLAGS_SIZE],
    ) {
        self.toggleable_object_flags = flags;
    }

    pub fn hidden_item_flags(&self) -> &[u8; crate::save::game_data::HIDDEN_ITEMS_BYTES] {
        &self.hidden_item_flags
    }

    pub fn set_hidden_item_flags(
        &mut self,
        flags: [u8; crate::save::game_data::HIDDEN_ITEMS_BYTES],
    ) {
        self.hidden_item_flags = flags;
    }

    pub fn hidden_coin_flags(&self) -> &[u8; crate::save::game_data::HIDDEN_COINS_BYTES] {
        &self.hidden_coin_flags
    }

    pub fn set_hidden_coin_flags(
        &mut self,
        flags: [u8; crate::save::game_data::HIDDEN_COINS_BYTES],
    ) {
        self.hidden_coin_flags = flags;
    }

    /// `HiddenCoins` (engine/events/hidden_items.asm): the A-button handler
    /// found the tile in front of the player in `HiddenCoinCoords`.
    ///
    /// * No COIN CASE in the bag → nothing happens (the original returns
    ///   before the flag test); the caller still consumes the A press.
    /// * Already obtained → show nothing; the A press is consumed.
    /// * Otherwise award the coins (the 40-spot's Gen-1 bug degrades to 20),
    ///   set the flag, play `SFX_GET_ITEM_2` and show
    ///   "<PLAYER> found @NN coins!"; when the total hit the 9999 cap the
    ///   "Oops! Dropped some coins!" continuation is appended.
    pub(crate) fn handle_hidden_coin(&mut self, facing_x: u8, facing_y: u8) -> bool {
        use crate::overworld::hidden_items as hi;
        let find = hi::examine_facing_coin_tile(
            self.state.current_map,
            facing_x,
            facing_y,
            &self.hidden_coin_flags,
        );
        match find {
            None => return false,
            Some(hi::HiddenCoinFind::AlreadyObtained) => return true,
            Some(hi::HiddenCoinFind::Found { index, amount }) => {
                // COIN CASE required (hidden_items.asm: `ld b, COIN_CASE`).
                let has_case = self
                    .script_bag_names
                    .iter()
                    .any(|n| n == "COIN_CASE");
                if !has_case {
                    return true;
                }
                hi::set_obtained(&mut self.hidden_coin_flags, index);
                self.game_data_requests
                    .push(OverworldGameDataRequest::GiveCoins { amount });
                self.audio_requests.push(OverworldAudioRequest::PlaySound {
                    sound_id: "SFX_GET_ITEM_2".to_string(),
                });
                let mut text = hi::found_coins_message(&self.player_name, amount);
                if self.player_coins.saturating_add(amount) >= 9999 {
                    text.push_str("\n\n");
                    text.push_str(&hi::dropped_coins_message());
                }
                let text = self.localize_message(&text);
                self.pending_dialogue = Some(BedroomDialogue::from_message(&text));
                return true;
            }
        }
    }

    /// `HiddenItems` (engine/events/hidden_items.asm:1-50): the A-button
    /// handler found the tile in front of the player in `HiddenItemCoords`.
    ///
    /// * Already obtained → show nothing (the original returns on the flag
    ///   test); the A press is still consumed by the caller.
    /// * Otherwise "<PLAYER> found X!", then `GiveItem`: success sets the
    ///   obtained flag, queues the bag add and plays `SFX_GET_ITEM_2`; a full
    ///   bag shows the "no more room" text instead and leaves the flag clear
    ///   so the item can be picked up later.
    pub(crate) fn handle_hidden_item(&mut self, facing_x: u8, facing_y: u8) {
        use crate::overworld::hidden_items as hi;
        let find = hi::examine_facing_tile(
            self.state.current_map,
            facing_x,
            facing_y,
            &self.hidden_item_flags,
            &self.script_bag_names,
        );
        match find {
            None | Some(hi::HiddenItemFind::AlreadyObtained) => {}
            Some(hi::HiddenItemFind::Found {
                index,
                item,
                bag_full,
            }) => {
                let mut text = hi::found_message(&self.player_name, item);
                if bag_full {
                    // GiveItem failed: no flag, no item (hidden_items.asm:40-46).
                    text.push_str("\n\n");
                    text.push_str(&hi::bag_full_message(&self.player_name));
                } else {
                    hi::set_obtained(&mut self.hidden_item_flags, index);
                    self.game_data_requests
                        .push(OverworldGameDataRequest::GiveItem {
                            item: item.const_name(),
                            quantity: 1,
                        });
                    self.audio_requests.push(OverworldAudioRequest::PlaySound {
                        sound_id: "SFX_GET_ITEM_2".to_string(),
                    });
                }
                let text = self.localize_message(&text);
                self.pending_dialogue = Some(BedroomDialogue::from_message(&text));
            }
        }
    }

    /// Restore trainer `defeated` state from the `EVENT_BEAT_*` trainer
    /// flags after NPC states were rebuilt (map load / warp / save load).
    /// The original's `CheckForEngagingTrainers` tests wEventFlags every
    /// frame; our LOS check reads `npc.defeated`, so it must be seeded
    /// from the flags whenever NPCs respawn.
    pub fn restore_trainer_defeated_flags(&mut self, map: MapId) {
        let headers = pokered_data::trainer_headers::get_trainer_headers(map);
        crate::overworld::trainer_engine::apply_trainer_defeated_flags(
            &mut self.npc_states,
            &self.npc_pokemon_data,
            headers,
            &self.unified_flags,
        );
    }

    pub fn apply_hidden_object_flags(&mut self) {
        use pokered_data::toggleable_objects::{is_object_hidden, toggle_id_to_bit_index};

        // First: apply from persisted toggleable_object_flags (SRAM-restored state)
        for npc_cfg in &self.map_script_config.npcs {
            if let Some(ref toggle_id) = npc_cfg.toggle_id {
                if let Some(bit_index) = toggle_id_to_bit_index(toggle_id) {
                    if is_object_hidden(&self.toggleable_object_flags, bit_index) {
                        if let Some(npc) =
                            self.npc_states.iter_mut().find(|n| n.text_id == npc_cfg.id)
                        {
                            npc.visible = false;
                        }
                    }
                }
            }
        }

        // Second: apply from unified_flags (__OBJ_HIDDEN_* runtime flags set by scripts)
        let hidden_keys: Vec<(String, String)> = self
            .unified_flags
            .iter()
            .filter(|(key, val)| *val && key.starts_with("__OBJ_HIDDEN_"))
            .map(|(key, _)| {
                let toggle_id = key["__OBJ_HIDDEN_".len()..].to_owned();
                (key.to_owned(), toggle_id)
            })
            .collect();
        for (_key, toggle_id) in hidden_keys {
            if let Some(npc_id) = self.map_script_config.npc_id_by_toggle(&toggle_id) {
                if let Some(npc) = self.npc_states.iter_mut().find(|n| n.text_id == npc_id) {
                    npc.visible = false;
                }
            }
        }

        // Third: handle default_hidden NPCs that may have been shown. Two
        // show channels: the runtime __OBJ_SHOWN_<toggle> flag, and a CLEARED
        // SRAM toggle bit — new game seeds the bit SET (hidden,
        // initial_toggle_flags) and showObject clears it, so the cleared bit
        // persists the shown state across save/reload.
        for npc_cfg in &self.map_script_config.npcs {
            if !npc_cfg.default_hidden {
                continue;
            }
            if let Some(ref toggle_id) = npc_cfg.toggle_id {
                let hidden_key = format!("__OBJ_HIDDEN_{}", toggle_id);
                if self.unified_flags.get_flag(&hidden_key) {
                    continue;
                }
                let shown_key = format!("__OBJ_SHOWN_{}", toggle_id);
                let extras_shown = self.unified_flags.get_flag(&shown_key);
                let bit_cleared =
                    pokered_data::toggleable_objects::toggle_id_to_bit_index(toggle_id)
                        .map(|bit| {
                            !pokered_data::toggleable_objects::is_object_hidden(
                                &self.toggleable_object_flags,
                                bit,
                            )
                        })
                        .unwrap_or(false);
                if extras_shown || bit_cleared {
                    if let Some(npc) = self.npc_states.iter_mut().find(|n| n.text_id == npc_cfg.id)
                    {
                        npc.visible = true;
                    }
                }
            }
        }
    }

    pub fn run_on_load(&mut self) {
        // GameCornerSelectLuckySlotMachine (scripts/GameCorner.asm:8-22): on
        // every Game Corner map load, roll one of hidden event indices 0..7;
        // index+1 == roll makes that machine lucky (250 vs 253 odds). A roll
        // of 0 never matches → no lucky machine this visit. Hidden event
        // index h maps to sign textId h+2 in this port's data (the map.json
        // signs share the original hidden-event coordinates).
        if self.state.current_map == MapId::GameCorner {
            let roll: u8 = { use rand::Rng; self.rng.gen_range(0..8) };
            self.lucky_slot_machine_sign = if roll == 0 { None } else { Some(roll + 1) };
        }

        self.call_map_on_load_script();
        // CONTINUE and skip-intro construct the screen directly, without a
        // warp's load_map_script call. Install the same interaction bindings.
        self.setup_triggers_for_map(self.state.current_map);
    }

    /// Re-run the map's `@load` function WITHOUT reinstalling triggers.
    /// Post-battle stand-in for the original's per-frame map script
    /// (`EndTrainerBattle` hands control back to the map script, which
    /// re-applies door/exit blocks from the fresh flag — BrunosRoom.asm:11-26,
    /// AgathasRoom.asm:11-26). `@load` bodies are idempotent by construction —
    /// they re-run on every map entry — so re-running them here lands
    /// flag-gated block writes without a map re-entry.
    ///
    /// Skipped while a script is suspended awaiting a battle result
    /// (`await game.startBattle`): restarting the OnLoad function mid-suspension
    /// would clobber the pending storyline; script-owned battles re-apply their
    /// blocks in the victory branch themselves.
    pub fn rerun_map_on_load_script(&mut self) {
        if self.script_awaiting_battle {
            return;
        }
        self.call_map_on_load_script();
    }

    /// The single dispatcher for an explicit map-entry or post-battle load
    /// phase. Installing position triggers must never schedule this again.
    pub(super) fn call_map_on_load_script(&mut self) {
        self.script_engine
            .seed_flags(&self.unified_flags.to_hashmap());
        if let Some(fn_name) = self.map_script_config.on_load() {
            if self.script_engine.has_function(fn_name) {
                log::info!(target: "pokered::overworld", "[Script] Calling on_load: {}", fn_name);
                self.script_engine
                    .set_player_position(self.state.player.x as u8, self.state.player.y as u8);
                if let Ok(Some(cmd)) = self.script_engine.call_function_no_args(fn_name) {
                    self.active_script_effect = Some(crate::overworld::script_bridge::dispatch_command_with_names(
                        &cmd,
                        &self.player_name,
                        &self.rival_name,
                        &self.starter_display_name(),
                    ));
                }
                self.sync_flags_from_engine();
            } else {
                log::warn!(target: "pokered::overworld", "[Script] on_load function '{}' not found in module", fn_name);
            }
        }
    }

    /// Queue the new-game bedroom SNES dialogue.
    pub fn start_bedroom_dialogue(&mut self, player_name: &str) {
        let msg = format!(
            "{} is\nplaying the SNES!\n...Okay!\nIt's time to go!",
            player_name
        );
        self.pending_dialogue =
            Some(BedroomDialogue::from_message(&self.localize_message(&msg)));
    }

    /// Returns the current warp fade darkness level (0.0 = fully visible, 1.0 = fully black).
    /// Used by the renderer to draw a black overlay during map transitions.
    pub fn warp_fade_progress(&self) -> f32 {
        match self.warp_fade_state {
            WarpFadeState::Idle => 0.0,
            WarpFadeState::FadingOut { frames_remaining } => {
                1.0 - (frames_remaining as f32 / WARP_FADE_OUT_FRAMES as f32)
            }
            WarpFadeState::BlackScreen => 1.0,
            WarpFadeState::FadingIn { frames_remaining } => {
                frames_remaining as f32 / WARP_FADE_IN_FRAMES as f32
            }
        }
    }

    /// Remaining Safari Zone steps.
    pub fn safari_steps_remaining(&self) -> u16 {
        self.safari_steps
    }

    /// Remaining Safari Balls.
    pub fn safari_balls_remaining(&self) -> u8 {
        self.safari_balls
    }

    /// Whether a Safari Zone game is currently in progress.
    pub fn is_safari_game_active(&self) -> bool {
        self.safari_game_active
    }

    /// SRAM owns all mapped flags. Only an identified old native layout may
    /// recover the system aliases it formerly kept solely in its companion.
    pub fn restore_loaded_save_flags(&mut self, save: &crate::save::SaveData, extras: Option<HashMap<String, bool>>) {
        self.set_event_flags_bytes(&save.game_data.event_flags);
        self.restore_system_save_state(&save.game_data);
        self.restore_saved_transport(save);
        if let Some(mut extras)=extras {
            extras.retain(|name,value| {
                if pokered_data::event_flags::EventFlag::from_name(name).is_some() { return false; }
                // This script byte has always lived in the original SRAM.
                if matches!(name.as_str(), "SCRIPT_REDSHOUSE2F_NOOP" | "SCRIPT_ROUTE22GATE_NOOP") { return false; }
                let system_alias=name.starts_with("EVENT_TRADED_FOR_")
                    || name=="EVENT_GOT_LICKITUNG_FROM_TRADE"
                    || matches!(name.as_str(),"EVENT_GOT_OLD_ROD"|"EVENT_GOT_GOOD_ROD"|"EVENT_GOT_SUPER_ROD");
                !system_alias || ((save.imported_legacy_native || save.imported_legacy_json) && *value)
            });
            self.set_script_flags(extras);
        }
    }

    fn restore_saved_transport(&mut self, save: &crate::save::SaveData) {
        // LoadPlayerSpriteGraphics keeps a saved bike only where riding is
        // allowed, and resets other modes when tile animations are disabled.
        // LoadMapData runs this before CheckForceBikeOrSurf on map entry.
        let bike_allowed = matches!(self.state.current_map, MapId::Route23 | MapId::IndigoPlateau)
            || self.map_data.as_ref().is_some_and(|map| matches!(map.tileset.to_u8(), 0 | 3 | 11 | 14 | 17));
        self.state.player.transport = match save.game_data.walk_bike_surf_state {
            1 if bike_allowed => TransportMode::Biking,
            2 if save.tile_animations != 0 => TransportMode::Surfing,
            _ => TransportMode::Walking,
        };
        self.apply_map_entry_transport(self.state.current_map, self.state.player.x, self.state.player.y);
    }

    /// InGameTrade_DoTrade records success after species validation, before
    /// ConnectCableText and the trade movie.
    pub fn mark_npc_trade_completed(&mut self, nickname: &str) {
        if pokered_data::trades::NPC_TRADES.iter().any(|trade| trade.nickname == nickname) {
            self.set_flag_live(&format!("EVENT_TRADED_FOR_{}", nickname), true);
            if nickname == "MARC" {
                self.set_flag_live("EVENT_GOT_LICKITUNG_FROM_TRADE", true);
            }
        }
    }

    /// Menus also read the joypad. Preserve their last button sample when
    /// returning to the field so a held menu confirmation is not a new A.
    pub fn synchronize_player_buttons(&mut self, a: bool, start: bool) {
        self.sampled_player_input.set_a(a);
        self.sampled_player_input.set_start(start);
    }

    /// Restore counters and status bytes that live outside the event bitset.
    pub fn restore_system_save_state(&mut self, data: &crate::save::game_data::GameData) {
        self.set_flag_live(
            "SCRIPT_ROUTE22GATE_NOOP",
            data.game_progress_flags
                .get(crate::save::game_data::ROUTE22_GATE_SCRIPT_INDEX)
                .copied().unwrap_or(0) == 2,
        );
        self.set_flag_live(
            "SCRIPT_REDSHOUSE2F_NOOP",
            data.game_progress_flags
                .get(crate::save::game_data::REDS_HOUSE_2F_SCRIPT_INDEX)
                .copied().unwrap_or(0) != 0,
        );
        self.forced_bike.active = data.status_flags[6] & (1 << 5) != 0;
        self.no_text_delay = data.status_flags[5] & (1 << 6) != 0;
        self.player_last_stop_direction = data.player_last_stop_direction;
        self.player_moving_direction = data.player_moving_direction;
        self.first_lock_trash_can = data.first_lock_trash_can;
        self.second_lock_trash_can = data.second_lock_trash_can;
        self.script_engine.set_gym_trash_indices(self.first_lock_trash_can, self.second_lock_trash_can);
        for (index, name) in ["TERRY", "MARCEL", "CHIKUCHIKU", "SAILOR", "DUX", "MARC", "LOLA", "DORIS", "CRINKLES", "SPOT"].iter().enumerate() {
            self.set_flag_live(&format!("EVENT_TRADED_FOR_{}", name), data.completed_in_game_trade_flags & (1 << index) != 0);
        }
        self.set_flag_live("EVENT_GOT_LICKITUNG_FROM_TRADE", data.completed_in_game_trade_flags & (1 << 5) != 0);
        self.safari_steps = data.safari_steps;
        self.safari_balls = data.num_safari_balls;
        self.safari_game_active = self.unified_flags.get_flag("EVENT_IN_SAFARI_ZONE");
        for (name, bit) in [("EVENT_GOT_OLD_ROD", 3), ("EVENT_GOT_GOOD_ROD", 4), ("EVENT_GOT_SUPER_ROD", 5)] {
            self.set_flag_live(name, data.status_flags[0] & (1 << bit) != 0);
        }
    }

    /// Persist Safari allowances and original status-byte script aliases.
    pub fn write_system_save_state(&self, data: &mut crate::save::game_data::GameData) {
        if let Some(script) = data.game_progress_flags
            .get_mut(crate::save::game_data::ROUTE22_GATE_SCRIPT_INDEX)
        {
            // This alias owns only the persistent permission state (2).
            // An unrelated save must retain the refusal state (1) and any
            // unrecognized original byte instead of normalizing it to 0.
            if self.unified_flags.get_flag("SCRIPT_ROUTE22GATE_NOOP") {
                *script = 2;
            } else if *script == 2 {
                *script = 0;
            }
        }
        if let Some(script) = data.game_progress_flags
            .get_mut(crate::save::game_data::REDS_HOUSE_2F_SCRIPT_INDEX)
        {
            *script = u8::from(self.unified_flags.get_flag("SCRIPT_REDSHOUSE2F_NOOP"));
        }
        // Read/modify/write only the original live bit, preserving every
        // unrelated status flag, including DISABLE_JOYPAD in this byte.
        if self.no_text_delay { data.status_flags[5] |= 1 << 6; }
        else { data.status_flags[5] &= !(1 << 6); }
        // Preserve BIT_ALWAYS_ON_BIKE separately from the player sprite/mode.
        if self.forced_bike.active { data.status_flags[6] |= 1 << 5; }
        else { data.status_flags[6] &= !(1 << 5); }
        data.player_last_stop_direction = self.player_last_stop_direction;
        data.player_moving_direction = self.player_moving_direction;
        data.first_lock_trash_can = self.first_lock_trash_can;
        data.second_lock_trash_can = self.second_lock_trash_can;
        for (index, name) in ["TERRY", "MARCEL", "CHIKUCHIKU", "SAILOR", "DUX", "MARC", "LOLA", "DORIS", "CRINKLES", "SPOT"].iter().enumerate() {
            let mask = 1 << index;
            if self.unified_flags.get_flag(&format!("EVENT_TRADED_FOR_{}", name))
                || (index == 5 && self.unified_flags.get_flag("EVENT_GOT_LICKITUNG_FROM_TRADE")) { data.completed_in_game_trade_flags |= mask; }
            else { data.completed_in_game_trade_flags &= !mask; }
        }
        data.safari_steps = self.safari_steps;
        data.num_safari_balls = self.safari_balls;
        for (name, bit) in [("EVENT_GOT_OLD_ROD", 3), ("EVENT_GOT_GOOD_ROD", 4), ("EVENT_GOT_SUPER_ROD", 5)] {
            if self.unified_flags.get_flag(name) { data.status_flags[0] |= 1 << bit; }
            else { data.status_flags[0] &= !(1 << bit); }
        }
    }

    /// Begin a fresh Safari Zone game: full step + ball allowance.
    pub fn start_safari_game(&mut self) {
        self.safari_steps = SAFARI_ZONE_STEP_COUNT;
        self.safari_balls = SAFARI_ZONE_BALL_COUNT;
        self.safari_game_active = true;
        self.set_flag_live("EVENT_SAFARI_GAME_OVER", false);
        self.set_flag_live("EVENT_IN_SAFARI_ZONE", true);
    }

    /// End the current Safari game and clear its counters (e.g. when the player
    /// leaves the zone or is ejected).
    pub fn end_safari_game(&mut self) {
        self.safari_game_active = false;
        self.safari_steps = 0;
        self.safari_balls = 0;
        self.set_flag_live("EVENT_SAFARI_GAME_OVER", false);
        // The gate scene's "Leaving early?" branch keys off EVENT_IN_SAFARI_ZONE
        // — a timeout eject must clear it too, or re-entry wrongly asks the
        // player whether they are leaving early (audit: §狩猎地带 START).
        self.set_flag_live("EVENT_IN_SAFARI_ZONE", false);
    }

    /// Consume one Safari Ball (called by the battle layer on a ball throw).
    /// Returns the number of balls remaining.
    pub fn use_safari_ball(&mut self) -> u8 {
        self.safari_balls = self.safari_balls.saturating_sub(1);
        self.safari_balls
    }

    pub(crate) fn commit_pending_warp(&mut self) {
        if let Some(warp) = self.pending_warp.take() {
            // Clear movement/script carry-over from the previous map to avoid
            // retriggering stale scripted paths or collision-side warp checks.
            self.scripted_player_path.clear();
            self.state.player.movement_state = MovementState::Idle;
            self.state.walk_counter = 0;
            self.state.exiting_door = false;
            self.state.standing_on_door = false;
            self.state.standing_on_warp = false;

            // EnterMap: ResetUsingStrengthOutOfBattleBit — STRENGTH wears off
            // on every map change. Boulder-push state goes with it.
            self.strength_active = false;
            self.tried_push_boulder = false;
            self.boulder_dust_frames = 0;
            self.boulder_dust = presentation::BoulderDustState::inactive();
            self.boulder_push = None;
            self.boulder_resume_input = None;
            self.boulder_resume_poll = None;
            self.start_menu_entry = None;
            // A mid-cutscene map change (e.g. the departure's walk-out warp)
            // must not carry the animation into the next map.
            self.ship_departure = None;
            // EnterMap: dark-cave palette follows the new map; mark city maps
            // as visited for the FLY destination list.
            self.dark_cave.enter_map(warp.dest_map);
            if is_city_map(warp.dest_map) {
                self.game_data_requests
                    .push(OverworldGameDataRequest::MarkTownVisited { map: warp.dest_map });
            }

            if warp.save_last_map {
                self.last_map = Some(self.state.current_map);
                // player.x/y still hold the tile on the outside map where the
                // entrance warp was stepped on — the ESCAPE ROPE return point.
                self.last_map_entry =
                    Some((self.state.player.x as u8, self.state.player.y as u8));
            }
            self.state.current_map = warp.dest_map;
            if let Some(outside) = super::map_loading::scripted_last_map(warp.dest_map) {
                self.last_map = Some(outside);
            }
            self.state.player.x = warp.dest_x as u16;
            self.state.player.y = warp.dest_y as u16;

            // HandleFlyWarpOrDungeonWarp (home/overworld.asm:783-793): FLY/DIG/
            // TELEPORT/ESCAPE ROPE arrivals reset BIT_ALWAYS_ON_BIKE and
            // wWalkBikeSurfState — the player is never on the forced bike after
            // these.
            if warp.arrival_spin {
                self.forced_bike.clear();
                self.state.player.transport = TransportMode::Walking;
            }
            // EnterMap: CheckForceBikeOrSurf — the Cycling Road tiles mount and
            // lock the bike; entering a gate map releases it.
            self.apply_map_entry_transport(warp.dest_map, warp.dest_x as u16, warp.dest_y as u16);

            // The gate is still part of the current hunt. Its NO answer must
            // preserve the allowance; YES clears EVENT_IN_SAFARI_ZONE through
            // the script flag synchronization. Only leaving the facility ends
            // a hunt here (timeouts end it explicitly before the eject warp).
            if pokered_data::map_flags::is_safari_zone_map(warp.dest_map) {
                if !self.safari_game_active {
                    self.start_safari_game();
                }
            } else if self.safari_game_active && warp.dest_map != MapId::SafariZoneGate {
                self.end_safari_game();
            }
            let (map_data, npc_pokemon_data) =
                crate::overworld::map_data_loading::load_full_map_data(warp.dest_map, self.game_data.tileset_provider());
            self.map_data = Some(map_data);
            self.npc_pokemon_data = npc_pokemon_data;
            // LoadTilesetHeader: hTileAnimations follows the new tileset.
            if let Some(ref md) = self.map_data {
                self.tile_anim.set_tileset(presentation::tile_anim_kind(
                    pokered_data::tileset_data::get_tileset_header(md.tileset).animation,
                ));
            }
            self.load_map_script(warp.dest_map);
            if !self.pending_fly_arrival {
                self.audio_requests
                    .push(OverworldAudioRequest::PlayMapMusic { map: warp.dest_map });
            }
            let hidden_npc_ids = self.map_script_config.hidden_npc_ids();
            self.npc_presentation = Default::default();
            self.npc_saved_state = Default::default();
            self.field_viewport = Default::default();
            self.player_presentation = Default::default();
            self.npc_states = self
                .map_data
                .as_ref()
                .map(|md| build_npc_runtime_states(&md.npcs, &self.npc_pokemon_data, &hidden_npc_ids))
                .unwrap_or_default();
            self.apply_hidden_object_flags();
            self.restore_trainer_defeated_flags(warp.dest_map);

            // PlayerStepOutFromDoor: if the player landed on a door tile,
            // flag it so update_frame will auto-walk one step down.
            // NPC visibility and other @load bookkeeping do not replace
            // this movement. Explicit player movement takes ownership in
            // update_frame and cancels the pending door step there.
            if let Some(map) = &self.map_data {
                let provider = &collision::PokemonCollisionProvider::new(map.id, map.tileset);
                let tile = provider.get_tile_at_position(
                    map.tileset, &map.blocks, map.width,
                    self.state.player.x,
                    self.state.player.y,
                );
                if crate::overworld::doors_elevators::is_standing_on_door(map.tileset, tile) {
                    self.state.standing_on_door = true;
                    self.state.player.facing = Direction::Down;
                }
            }

            // Re-arm standing_on_warp for the arrival tile. The flag is only
            // (re)set when a step completes onto a warp position, but a warp
            // ARRIVAL can also land the player on one (door mats / exit
            // carpets) — and CheckWarpsCollision's push-against-the-edge exit
            // only fires while the flag is set. Without this, arriving on a
            // mat and pressing toward the exit never warps: the player is
            // stuck until they step off the mat and back onto it.
            if let Some(map) = &self.map_data {
                self.state.standing_on_warp = collision::check_warp_at_position(
                    self.state.player.x,
                    self.state.player.y,
                    map,
                )
                .is_some();
            }

            // EnterMapAnim (player_animations.asm:1-91): FLY / TELEPORT /
            // DIG / ESCAPE ROPE / dungeon-warp arrivals spin the player in
            // from off the top of the screen after the fade-in-from-white.
            // The player stays hidden during the fade (the original sets
            // Y=$ec before GBFadeInFromWhite and descends after it); update
            // ticks the state once the fade completes. Arrivals that land ON
            // a warp pad or hole skip the final spin-in-place
            // (IsPlayerStandingOnWarpPadOrHole).
            if warp.arrival_spin {
                let spin_in_place = self
                    .map_data
                    .as_ref()
                    .map(|md| {
                        let provider =
                            &collision::PokemonCollisionProvider::new(md.id, md.tileset);
                        let tile = provider.get_tile_at_position(
                            md.tileset,
                            &md.blocks,
                            md.width,
                            warp.dest_x as u16,
                            warp.dest_y as u16,
                        );
                        special_terrain::check_warp_pad_or_hole(md.tileset, tile)
                            == pokered_data::tileset_data::WarpPadOrHoleType::None
                    })
                    .unwrap_or(true);
                if self.pending_fly_arrival {
                    // BIT_USED_FLY (player_animations.asm:55-70): the bird
                    // flies the player in — no spin, no descend. EnterMapAnim
                    // finishes its fade and blocking graphics copy before the
                    // first coordinate is rendered.
                    self.pending_fly_arrival = false;
                    self.fly_arrival_delay_frames =
                        presentation::FLY_ARRIVAL_POST_FADE_DELAY_FRAMES;
                } else {
                    self.enter_map_anim = Some(presentation::EnterMapSpinState::new(
                        self.state.player.facing,
                        presentation::TELEPORT_SPIN_FACINGS,
                        spin_in_place,
                    ));
                }
            }
        }
    }

    pub fn is_naming_screen_active(&self) -> bool {
        self.pending_naming_screen.is_some()
    }

    /// True while a sight-trainer engage intro ("!" bubble + walk-up) or the
    /// post-walk-up / talk before-battle text is in flight.
    pub fn trainer_engagement_active(&self) -> bool {
        self.trainer_encounter_intro.is_some() || self.trainer_intro_text_pending.is_some()
    }

    pub fn is_party_select_active(&self) -> bool {
        self.pending_party_select.is_some()
    }

    /// Returns `true` (once) if a script asked to open the party selector. The
    /// app should respond by calling `begin_party_select` with the party.
    pub fn take_party_select_request(&mut self) -> bool {
        core::mem::take(&mut self.party_select_requested)
    }

    /// Returns `true` (once) if a Cable Club "gameboy" script asked to start
    /// the link flow (`game.linkStart()`). The app drains this and drives the
    /// request/accept/decline state machines (which own the session).
    pub fn take_link_start_request(&mut self) -> bool {
        core::mem::take(&mut self.link_start_requested)
    }

    /// Hand the party members to the pending party selector (app-owned data).
    pub fn begin_party_select(&mut self, party: Vec<crate::battle::state::Pokemon>) {
        self.pending_party_select = Some(crate::party_select::PartySelectState::new(party));
    }

    /// Drive one frame of the party selector. On A/B, records the chosen index
    /// (or -1 on cancel) back into the active `ChoosePartyPokemon` effect.
    pub fn update_party_select_input(&mut self, input: crate::party_screen::PartyScreenInput) {
        if let Some(ref mut sel) = self.pending_party_select {
            let resolved = match sel.update_frame(input) {
                crate::party_select::PartySelectResult::Active => None,
                crate::party_select::PartySelectResult::Selected(idx) => Some(idx as i32),
                crate::party_select::PartySelectResult::Cancelled => Some(-1),
            };
            if let Some(index) = resolved {
                if let Some(crate::overworld::script_bridge::ScriptEffect::ChoosePartyPokemon {
                    result_index,
                    ..
                }) = self.active_script_effect.as_mut()
                {
                    *result_index = Some(index);
                }
                self.pending_party_select = None;
            }
        }
    }

    pub fn is_reading_menu_active(&self) -> bool {
        matches!(self.active_script_effect, Some(super::script_bridge::ScriptEffect::ReadingMenu { .. } | super::script_bridge::ScriptEffect::BillPokemonList { .. }))
    }

    pub fn update_naming_input(&mut self, input: crate::naming_screen::NamingInput, is_zh: bool) {
        // The opening white flash (GBPalWhiteOutWithDelay3) plays before the
        // naming screen accepts input.
        if self.naming_flash_frames > 0 {
            // While naming is modal the app routes frames here, not through
            // update_frame; this path must advance its own opening flash.
            self.naming_flash_frames -= 1;
            return;
        }
        if let Some(ref mut ns) = self.pending_naming_screen {
            match ns.update_frame(input, is_zh) {
                crate::naming_screen::NamingScreenResult::Editing => {}
                crate::naming_screen::NamingScreenResult::Submitted(name) => {
                    if let Some(ref mut effect) = self.active_script_effect {
                        let effect = match effect {
                            crate::overworld::script_bridge::ScriptEffect::GivePokemon { flow: Some(flow), .. } => flow.child.as_mut(),
                            other => other,
                        };
                        if let crate::overworld::script_bridge::ScriptEffect::NamingScreen {
                            result_name,
                            naming_state,
                            ..
                        } = effect
                        {
                            *result_name = Some(name);
                            *naming_state = Some(ns.clone());
                        }
                    }
                    self.pending_naming_screen = None;
                    self.naming_flash_frames = crate::naming_screen::NAMING_FLASH_FRAMES;
                }
                crate::naming_screen::NamingScreenResult::Cancelled => {
                    self.pending_naming_screen = None;
                    self.naming_flash_frames = crate::naming_screen::NAMING_FLASH_FRAMES;
                }
            }
        }
    }
}

// ── Shared helper ─────────────────────────────────────────────────

pub(crate) fn build_npc_runtime_states(
    npcs: &[NpcDefinition],
    npc_pokemon_data: &[PokemonNpcData],
    hidden_npc_ids: &[u8],
) -> Vec<crate::overworld::npc_movement::NpcRuntimeState> {
    npcs.iter()
        .enumerate()
        .map(|(i, npc)| {
            let visible = !hidden_npc_ids.contains(&npc.text_id);
            let original_motion = npc_pokemon_data.get(i).and_then(|data| data.movement_byte2);
            crate::overworld::npc_movement::NpcRuntimeState {
                npc_index: i as u8,
                sprite_id: npc.sprite_id,
                x: npc.x as u16,
                y: npc.y as u16,
                home_x: npc.x as u16,
                home_y: npc.y as u16,
                facing: npc.facing,
                step_direction: None,
                scripted_frame: None,
                movement_type: npc.movement,
                wander_axis: crate::overworld::npc_movement::convert_wander_axis(original_motion.unwrap_or(npc.range)),
                range: crate::overworld::npc_movement::runtime_motion_selector(npc.movement, npc.range, npc.facing, original_motion),
                walk_counter: 0,
                delay_counter: 0,
                text_id: npc.text_id,
                defeated: false,
                visible,
                scripted_path: alloc::collections::VecDeque::new(),
            }
        })
        .collect()
}


// ── Tests ─────────────────────────────────────────────────────────

#[cfg(test)]
mod typewriter_tests {
    use super::*;

    fn dlg(text: &str) -> BedroomDialogue {
        BedroomDialogue::from_message(text)
    }

    fn assert_latin_rows_fit(d: &BedroomDialogue) {
        // Independent of the wrapper's measurement: the retained Fusion
        // Latin BDF declares DWIDTH 5 for every ASCII glyph used here.
        for page in d.pages() {
            for row in [&page.line1, &page.line2] {
                assert!(row.is_ascii());
                assert!(row.len() * 5 <= 144, "overflow: {row}");
            }
        }
    }

    #[test]
    fn expanded_message_is_paginated_before_reveal_without_losing_rows() {
        let d = dlg("ABCDEFGHIJKLMNOPQRSTUVWXYZ123456789\nThe final row.");
        assert_eq!(d.pages().len(), 2);
        assert_eq!(&*d.pages()[0].line1, "ABCDEFGHIJKLMNOPQRSTUVWXYZ12");
        assert_eq!(&*d.pages()[0].line2, "3456789");
        assert_eq!(&*d.pages()[1].line1, "The final row.");
        assert_eq!(&*d.pages()[1].line2, "");
        assert_latin_rows_fit(&d);
    }

    #[test]
    fn placeholder_growth_preserves_authored_page_boundaries() {
        use pokered_data::map_json::TextPageJson;
        let short = BedroomDialogue::from_text_pages(&[
            TextPageJson { line1: "Hello <PLAYER>! Welcome!".into(), line2: "Second row.".into() },
            TextPageJson { line1: "Next page.".into(), line2: "".into() },
        ], "ABCDEFG", "RIVAL", "STARTER");
        // The expanded 23-character row is 115px, so it fits intact.
        assert_eq!(short.pages().len(), 2);
        assert_eq!(&*short.pages()[0].line1, "Hello ABCDEFG! Welcome!");
        assert_eq!(&*short.pages()[0].line2, "Second row.");
        assert_eq!(&*short.pages()[1].line1, "Next page.");
        assert_latin_rows_fit(&short);

        // An expanded row over 144px still spills to a new page without
        // absorbing the separately authored next page.
        let d = BedroomDialogue::from_text_pages(&[
            TextPageJson { line1: "Hello <PLAYER>! Welcome to Pallet Town!".into(), line2: "Second row.".into() },
            TextPageJson { line1: "Next page.".into(), line2: "".into() },
        ], "ABCDEFG", "RIVAL", "STARTER");
        assert_eq!(d.pages().len(), 3);
        assert_eq!(&*d.pages()[0].line1, "Hello ABCDEFG! Welcome to");
        assert_eq!(&*d.pages()[0].line2, "Pallet Town!");
        assert_eq!(&*d.pages()[1].line1, "Second row.");
        assert_eq!(&*d.pages()[1].line2, "");
        assert_eq!(&*d.pages()[2].line1, "Next page.");
        assert_eq!(&*d.pages()[2].line2, "");
        assert_latin_rows_fit(&d);
    }



    /// FAST text (wOptions TEXT_DELAY_FAST = 1): one character per frame —
    /// the historical behavior of this engine.
    #[test]
    fn fast_text_reveals_one_char_per_frame() {
        let mut d = dlg("ABCDEFGH");
        d.set_text_delay_frames(crate::game_state::TextSpeed::Fast.delay_frames());
        for expected in 1..=8u16 {
            d.reveal_next_char();
            assert_eq!(d.char_index(), expected, "after {expected} frames");
        }
        assert!(!d.waiting_for_input(), "last glyph still has its PrintLetterDelay");
        for frame in 1..=1 {
            d.reveal_next_char();
            assert_eq!(d.waiting_for_input(), frame == 1);
        }
        assert!(d.waiting_for_input());
    }

    /// MEDIUM text (TEXT_DELAY_MEDIUM = 3): one character per 3 frames
    /// (PrintLetterDelay waits 3 frames after each printed letter).
    #[test]
    fn medium_text_reveals_one_char_per_three_frames() {
        let mut d = dlg("ABCDEFGH");
        d.set_text_delay_frames(crate::game_state::TextSpeed::Medium.delay_frames());
        // Character k is revealed on frame 3k-2; 8 chars need 22 frames.
        for frame in 1..=22u16 {
            d.reveal_next_char();
            let expected = ((frame + 2) / 3).min(8);
            assert_eq!(d.char_index(), expected, "frame {frame}");
        }
        assert!(!d.waiting_for_input(), "last glyph still has its PrintLetterDelay");
        for frame in 1..=3 {
            d.reveal_next_char();
            assert_eq!(d.waiting_for_input(), frame == 3);
        }
        assert!(d.waiting_for_input());
    }

    /// SLOW text (TEXT_DELAY_SLOW = 5): one character per 5 frames.
    #[test]
    fn slow_text_reveals_one_char_per_five_frames() {
        let mut d = dlg("ABCDE");
        d.set_text_delay_frames(crate::game_state::TextSpeed::Slow.delay_frames());
        // Character k is revealed on frame 5k-4; 5 chars need 21 frames.
        for frame in 1..=21u16 {
            d.reveal_next_char();
            let expected = ((frame + 4) / 5).min(5);
            assert_eq!(d.char_index(), expected, "frame {frame}");
        }
        assert!(!d.waiting_for_input(), "last glyph still has its PrintLetterDelay");
        for frame in 1..=5 {
            d.reveal_next_char();
            assert_eq!(d.waiting_for_input(), frame == 5);
        }
        assert!(d.waiting_for_input());
    }

    /// The reveal cadence of an already-open dialogue follows the currently
    /// configured speed (the app pushes it every frame).
    #[test]
    fn speed_change_applies_mid_dialogue() {
        let mut d = dlg("ABCD");
        d.set_text_delay_frames(1);
        d.reveal_next_char();
        assert_eq!(d.char_index(), 1);
        d.set_text_delay_frames(5);
        d.reveal_next_char();
        assert_eq!(d.char_index(), 2);
        for _ in 0..4 {
            d.reveal_next_char();
        }
        assert_eq!(d.char_index(), 2, "now on slow cadence (4 delay frames)");
        d.reveal_next_char();
        assert_eq!(d.char_index(), 3);
    }

    /// Advancing to the next page restarts the reveal immediately (no
    /// leftover delay from the previous page).
    #[test]
    fn page_advance_resets_delay() {
        // "AB\n\nCD" paginates as ["AB",""] then ["CD"] (two lines per box).
        let mut d = dlg("AB\n\nCD");
        d.set_text_delay_frames(5);
        d.reveal_next_char();
        assert_eq!(d.char_index(), 1);
        d.skip_to_full_page();
        assert!(d.advance());
        d.reveal_next_char();
        assert_eq!(d.char_index(), 1, "first frame of the new page reveals");
    }

    /// Zero/invalid delays are clamped to one character per frame.
    #[test]
    fn zero_delay_clamps_to_fast() {
        let mut d = dlg("AB");
        d.set_text_delay_frames(0);
        d.reveal_next_char();
        d.reveal_next_char();
        assert_eq!(d.char_index(), 2);
    }
}

#[cfg(test)]
mod connection_arrival_tests {    use super::*;
    use pokered_data::impl_traits::PokemonRedData;

    fn make_screen(map: MapId) -> OverworldScreen {
        OverworldScreen::new(map, None, PokemonRedData)
    }

    #[test]
    fn surfer_arriving_on_land_dismounts() {
        // PalletTown (2,17) is beach grass ($0a → $2c): a surfer who crossed
        // the seam onto it must dismount (CollisionCheckOnWater .stopSurfing).
        let mut screen = make_screen(MapId::PalletTown);
        screen.state.player.x = 2;
        screen.state.player.y = 17;
        screen.state.player.transport = TransportMode::Surfing;
        screen.dismount_surf_if_on_land();
        assert_eq!(screen.state.player.transport, TransportMode::Walking);
    }

    #[test]
    fn surfer_arriving_on_water_keeps_surfing() {
        // Route21 (4,0) is surfable coast ($65 → $32): the surfer stays on
        // the water.
        let mut screen = make_screen(MapId::Route21);
        screen.state.player.x = 4;
        screen.state.player.y = 0;
        screen.state.player.transport = TransportMode::Surfing;
        screen.dismount_surf_if_on_land();
        assert_eq!(screen.state.player.transport, TransportMode::Surfing);
    }

    #[test]
    fn walker_arriving_is_untouched() {
        let mut screen = make_screen(MapId::PalletTown);
        screen.state.player.x = 2;
        screen.state.player.y = 17;
        screen.state.player.transport = TransportMode::Walking;
        screen.dismount_surf_if_on_land();
        assert_eq!(screen.state.player.transport, TransportMode::Walking);
    }
}

#[cfg(test)]
mod dialogue_localization_tests {
    use super::*;
    use pokered_data::impl_traits::PokemonRedData;
    use pokered_data::map_json::TextPageJson;

    #[test]
    fn text_pages_localize_when_zh() {
        let mut screen = OverworldScreen::new(MapId::PalletTown, None, PokemonRedData);
        screen.set_script_lang("zh");
        let pages = vec![TextPageJson {
            line1: "A shiny new".to_string(),
            line2: "BICYCLE!".to_string(),
        }];
        let out = screen.localize_text_pages(&pages);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].line1, "崭新闪亮的");
        assert_eq!(out[0].line2, "自行车！");
    }

    #[test]
    fn text_pages_pass_through_when_en() {
        let mut screen = OverworldScreen::new(MapId::PalletTown, None, PokemonRedData);
        screen.set_script_lang("en");
        let pages = vec![TextPageJson {
            line1: "A shiny new".to_string(),
            line2: "BICYCLE!".to_string(),
        }];
        let out = screen.localize_text_pages(&pages);
        assert_eq!(out[0].line1, "A shiny new");
        assert_eq!(out[0].line2, "BICYCLE!");
    }

    #[test]
    fn messages_localize_when_zh() {
        let mut screen = OverworldScreen::new(MapId::PalletTown, None, PokemonRedData);
        screen.set_script_lang("zh");
        assert_eq!(
            screen.localize_message("No! A new BADGE\nis required."),
            "不行！需要新的\n徽章。"
        );
    }
}

impl<G: GameData> OverworldScreen<G> {
    pub fn begin_mart_text_restore(&mut self) {
        use pokered_data::sprite_set_data::{MapSpriteSetRef, SplitDirection, SpriteSetId,
            MAP_SPRITE_SETS, SPLIT_MAP_SPRITE_SETS};
        let map = self.state.current_map;
        let (x, y) = (self.state.player.x, self.state.player.y);
        let set = MAP_SPRITE_SETS.get(map as usize).map(|entry| match *entry {
            MapSpriteSetRef::Direct(set) => set,
            MapSpriteSetRef::Split(index) => {
                // Original GetSplitMapSpriteSetID's Route20 coastline split.
                if map == MapId::Route20 {
                    if x < 43 { SpriteSetId::PalletViridian }
                    else if x >= 62 || y < if x >= 55 { 8 } else { 13 } { SpriteSetId::Fuchsia }
                    else { SpriteSetId::PalletViridian }
                } else {
                    let split = &SPLIT_MAP_SPRITE_SETS[index as usize];
                    let coord = match split.direction { SplitDirection::NorthSouth => y, SplitDirection::EastWest => x };
                    if coord < u16::from(split.coordinate) { split.set_north_or_west } else { split.set_south_or_east }
                }
            }
        });
        let mut seen = [false; 256];
        let mut frames = 0;
        let mut add = |sprite: pokered_data::sprites::SpriteId| {
            let id = sprite as usize;
            if !seen[id] && !sprite.is_still() {
                seen[id] = true;
                frames += 2; // CopyVideoData: 12 tiles, 8 then 4.
            }
        };
        if let Some(set) = set {
            for &sprite in set.sprites() { add(sprite); }
        } else {
            // LoadMapSpriteTilePatterns includes hidden slots and deduplicates
            // picture IDs; four-tile still sprites have no upper block.
            for npc in &self.npc_states {
                if let Some(sprite) = pokered_data::sprites::SpriteId::from_u8(npc.sprite_id) { add(sprite); }
            }
        }
        self.mart_text_restore = Some(presentation::MartTextRestoreState {
            elapsed: 0, npc_transfer_frames: frames,
        });
    }
}

#[cfg(test)]
mod field_input_sample_tests {
    use super::FieldInputSample;
    use dotzuki_engine::overworld::OverworldInput;
    #[test]
    fn all_button_combinations_and_updates_preserve_the_other_buttons() {
        assert_eq!(core::mem::size_of::<FieldInputSample>(), 1);
        for bits in 0u16..=255 {
            let input = OverworldInput::new(bits & 1 != 0, bits & 2 != 0, bits & 4 != 0,
                bits & 8 != 0, bits & 16 != 0, bits & 32 != 0, bits & 64 != 0, bits & 128 != 0);
            let sample = FieldInputSample::from(input);
            assert_eq!(sample.as_input(), input);
            assert_eq!(sample.a(), input.a);
            assert_eq!(sample.start(), input.start);
            for a in [false, true] {
                for start in [false, true] {
                    let mut changed = sample;
                    changed.set_a(a); changed.set_start(start);
                    let mut expected = input;
                    expected.a = a; expected.start = start;
                    assert_eq!(changed.as_input(), expected);
                }
            }
        }
    }
}
