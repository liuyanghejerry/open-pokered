//! Visual & incremental-cache regression for Dark Cave (`RockTunnel1F`) ->
//! `HM05 Flash` brightening transition, `OldRod` Fishing animation frames,
//! and Game Corner `SlotsScreen` bet/spin/stop rendering.
use dotzuki_engine::render_config::RenderConfig;
use pokered_app::{render::session::RenderSession, PokemonGame};
use pokered_core::{
    game_state::{GameScreen, Lang},
    overworld::{Direction, OverworldScreen},
    pokemon::stats::create_pokemon_with_moves,
    save::SaveData,
    slots_screen::SlotsScreen,
};
use pokered_data::{
    impl_traits::PokemonRedData, items::ItemId, maps::MapId, moves::MoveId, species::Species,
    wild_data::GameVersion,
};
use pokered_renderer::{
    input::{GbButton, InputState},
    FrameBuffer, Rgba,
};

fn mean_luma(fb: &FrameBuffer) -> f64 {
    let mut sum = 0.0;
    for y in 0..fb.height() {
        for x in 0..fb.width() {
            let c = fb.get_pixel(x, y).unwrap_or(Rgba::WHITE).to_array();
            sum += 0.299 * (c[0] as f64) + 0.587 * (c[1] as f64) + 0.114 * (c[2] as f64);
        }
    }
    sum / ((fb.width() * fb.height()) as f64)
}

#[test]
fn dark_cave_flash_and_old_rod_fishing_incremental_matches_full_and_updates_screen() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            #[cfg(feature = "debug-server")]
            let mut g = PokemonGame::new_with_options(
                GameVersion::Red,
                None,
                None,
                None,
                true,
                Some("RockTunnel1F,15,3".to_string()),
                false,
                true,
                None,
            );
            #[cfg(not(feature = "debug-server"))]
            let mut g = PokemonGame::new_with_options(
                GameVersion::Red,
                None,
                None,
                None,
                true,
                Some("RockTunnel1F,15,3".to_string()),
                false,
                true,
            );
            // Keep the silent PCM virtual sequencer created by `no_audio = true`
            // so FieldFlash's native source-audio/IRQ restoration clock can tick.
            g.set_seed(42);
            g.state.config.language = Lang::En;
            g.player_name = "RED".to_string();
            g.save_data = SaveData::new();
            g.save_data.player_name = pokered_data::charmap::encode_string("RED").unwrap();
            g.save_data.game_data.obtained_badges = 0xFF;
            g.save_data
                .party
                .add(
                    create_pokemon_with_moves(
                        Species::Pikachu,
                        35,
                        [0x9A, 0x78],
                        [MoveId::Flash, MoveId::Thundershock, MoveId::None, MoveId::None],
                    )
                    .unwrap(),
                )
                .unwrap();

            let mut session = RenderSession::new();
            let mut cached = FrameBuffer::new(RenderConfig::new(160, 144), Rgba::WHITE);
            let mut check = |game: &mut PokemonGame, tag: &str| -> FrameBuffer {
                let mut scroll = |_: &mut [u8], _: usize, _: usize, _: i32, _: i32, _: u8| {};
                session.render(game, &mut cached, &mut scroll);
                let mut full = FrameBuffer::new(RenderConfig::new(160, 144), Rgba::WHITE);
                game.draw(&mut full);
                assert_eq!(cached.packed(), full.packed(), "cache mismatch at {tag}");
                full
            };

            let step_btn = |game: &mut PokemonGame, btn: Option<GbButton>, frames: usize, check_fn: &mut dyn FnMut(&mut PokemonGame, &str) -> FrameBuffer, tag: &str| -> FrameBuffer {
                let mut inp = InputState::new();
                let mut last = FrameBuffer::new(RenderConfig::new(160, 144), Rgba::WHITE);
                let release_frame = if frames >= 6 { 4 } else { 1 };
                for f in 0..frames {
                    inp.begin_frame();
                    if f == 0 {
                        if let Some(b) = btn {
                            inp.press(b);
                        }
                    } else if f == release_frame {
                        if let Some(b) = btn {
                            inp.release(b);
                        }
                    }
                    game.update(&inp);
                    last = check_fn(game, tag);
                }
                last
            };

            // 1. RockTunnel1F starts dark; START -> POKéMON -> FLASH lights the cave!
            g.overworld.party_count = 1;
            let fb_dark = step_btn(&mut g, None, 4, &mut check, "rock_tunnel_dark");
            assert!(g.overworld.dark_cave.is_dark());
            let luma_dark = mean_luma(&fb_dark);

            // Open START -> Pokemon (index 0 when no Pokedex) -> select Pikachu -> select FLASH (index 0)
            step_btn(&mut g, Some(GbButton::Start), 16, &mut check, "open_start");
            step_btn(&mut g, Some(GbButton::A), 12, &mut check, "open_party");
            step_btn(&mut g, Some(GbButton::A), 8, &mut check, "select_pikachu");
            step_btn(&mut g, Some(GbButton::A), 12, &mut check, "use_flash");
            // Step through the entire FieldFlash text + native tile/sprite restoration until Overworld resumes
            for _ in 0..80 {
                if g.state.screen == GameScreen::Overworld && g.overworld.pending_dialogue.is_none() {
                    break;
                }
                step_btn(&mut g, Some(GbButton::A), 10, &mut check, "finish_flash");
            }
            assert_eq!(g.state.screen, GameScreen::Overworld);
            assert!(g.overworld.pending_dialogue.is_none());
            assert!(!g.overworld.dark_cave.is_dark());
            let fb_lit = check(&mut g, "rock_tunnel_lit");
            let luma_lit = mean_luma(&fb_lit);
            assert!(
                luma_lit > luma_dark + 30.0,
                "HM05 Flash must substantially brighten the cave: dark={luma_dark:.1}, lit={luma_lit:.1}"
            );

            // 2. PalletTown (5,13) facing down -> OldRod fishing animation matches full draw every frame!
            let _ = g.save_data.game_data.bag.add_item(ItemId::OldRod, 1);
            g.overworld = OverworldScreen::new(MapId::PalletTown, None, PokemonRedData);
            g.overworld.state.player.x = 5;
            g.overworld.state.player.y = 13;
            g.overworld.state.player.facing = Direction::Down;
            g.overworld.party_count = 1;
            let fb_pre_fish = step_btn(&mut g, None, 4, &mut check, "pallet_shore");

            let rod_res = g
                .overworld
                .use_field_item_with_result(ItemId::OldRod, MapId::PalletTown);
            assert!(rod_res.closes_bag, "PalletTown (5,13) facing down must accept OldRod");
            for _ in 0..30 {
                if g.overworld.pending_dialogue.is_none() {
                    break;
                }
                step_btn(&mut g, Some(GbButton::A), 6, &mut check, "dismiss_used_rod");
            }
            assert!(g.overworld.pending_dialogue.is_none());
            // Advance past 80-frame pre-cast pause + 10-frame CastDelay into active RodOut pose!
            let fb_fishing = step_btn(&mut g, None, 115, &mut check, "fishing_anim");
            assert_ne!(
                fb_pre_fish.packed(),
                fb_fishing.packed(),
                "Active fishing rod animation must visually differ from idle shore frame"
            );

            // 3. Game Corner SlotsScreen: BetSelect -> Spinning -> Stop 3 reels matches full draw!
            g.state.screen = GameScreen::Slots;
            g.slots_screen = Some(SlotsScreen::new(false, 120, 42));
            let fb_slots_bet = step_btn(&mut g, None, 4, &mut check, "slots_bet_select");
            step_btn(&mut g, Some(GbButton::Down), 6, &mut check, "slots_bet_2");
            let fb_slots_bet2 = check(&mut g, "slots_bet_2_frame");
            assert_ne!(
                fb_slots_bet.packed(),
                fb_slots_bet2.packed(),
                "Changing slot bet cursor must visually update the bet lamps/arrow"
            );
            // Press A to spin, step past 40-frame warmup, and stop all 3 reels
            step_btn(&mut g, Some(GbButton::A), 48, &mut check, "slots_spin_warmup");
            let fb_slots_spin = check(&mut g, "slots_spinning");
            assert_ne!(
                fb_slots_bet2.packed(),
                fb_slots_spin.packed(),
                "Spinning slot reels must visually differ from static BetSelect"
            );
            for _ in 0..3 {
                step_btn(&mut g, Some(GbButton::A), 24, &mut check, "slots_stop_reel");
            }
            assert_eq!(g.slots_screen.as_ref().unwrap().reels_stopped, [true, true, true]);
        })
        .unwrap()
        .join()
        .unwrap();
}
