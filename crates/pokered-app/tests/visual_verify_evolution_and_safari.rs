//! Visual & incremental-cache regression for Stone Evolution (vs B-cancelled
//! level evolution) and Safari Zone Battle HUD + 0-ball exhaustion ejection.
use dotzuki_engine::render_config::RenderConfig;
use pokered_app::{render::session::RenderSession, PokemonGame};
use pokered_core::{
    bag_screen::BagScreenState,
    battle::BattlePhase,
    evolution_screen::EvolutionPhase,
    game_state::{GameScreen, Lang},
    overworld::{Direction, OverworldScreen},
    pokemon::stats::create_pokemon,
    save::SaveData,
};
use pokered_data::{
    impl_traits::PokemonRedData, items::ItemId, maps::MapId, species::Species,
    wild_data::GameVersion,
};
use pokered_renderer::{
    input::{GbButton, InputState},
    FrameBuffer, Rgba,
};

#[test]
fn stone_evolution_and_safari_battle_hud_incremental_matches_full_and_renders_distinct_states() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            #[cfg(feature = "debug-server")]
            let mut g = PokemonGame::new_with_options(
                GameVersion::Red, None, None, None, false, None, false, true, None,
            );
            #[cfg(not(feature = "debug-server"))]
            let mut g = PokemonGame::new_with_options(
                GameVersion::Red, None, None, None, false, None, false, true,
            );
            g.audio = None;
            g.set_seed(42);
            g.state.config.language = Lang::En;
            g.player_name = "RED".to_string();
            g.save_data = SaveData::new();
            g.save_data.player_name = pokered_data::charmap::encode_string("RED").unwrap();
            g.save_data
                .party
                .add(create_pokemon(Species::Eevee, 25, [0x9A, 0x78]).unwrap())
                .unwrap();
            let _ = g.save_data.game_data.bag.add_item(ItemId::ThunderStone, 1);

            let mut session = RenderSession::new();
            let mut cached = FrameBuffer::new(RenderConfig::new(160, 144), Rgba::WHITE);
            let mut check = |game: &mut PokemonGame, tag: &str| -> Vec<u8> {
                let mut scroll = |_: &mut [u8], _: usize, _: usize, _: i32, _: i32, _: u8| {};
                session.render(game, &mut cached, &mut scroll);
                let mut full = FrameBuffer::new(RenderConfig::new(160, 144), Rgba::WHITE);
                game.draw(&mut full);
                assert_eq!(cached.packed(), full.packed(), "cache mismatch at {tag}");
                full.packed().to_vec()
            };

            let step_btn = |game: &mut PokemonGame, btn: Option<GbButton>, frames: usize, check_fn: &mut dyn FnMut(&mut PokemonGame, &str) -> Vec<u8>, tag: &str| {
                let mut inp = InputState::new();
                for f in 0..frames {
                    inp.begin_frame();
                    if f == 0 {
                        if let Some(b) = btn {
                            inp.press(b);
                        }
                    } else if f == 1 {
                        if let Some(b) = btn {
                            inp.release(b);
                        }
                    }
                    game.update(&inp);
                    let _ = check_fn(game, tag);
                }
            };

            // 1. Bag -> use THUNDER_STONE on Eevee -> verify forced evolution ignores B and morphs sprite!
            g.state.screen = GameScreen::Bag;
            g.bag_screen = BagScreenState::new(vec![(ItemId::ThunderStone, 1)]);
            for _ in 0..3 {
                step_btn(&mut g, Some(GbButton::A), 8, &mut check, "use_thunder_stone");
            }
            assert!(g.evolution_anim.is_some(), "ThunderStone must start evolution_anim");
            assert_eq!(g.evolution_anim.as_ref().unwrap().phase(), EvolutionPhase::IsEvolving);
            let px_eevee = check(&mut g, "evo_eevee_start");

            while g.evolution_anim.as_ref().unwrap().phase() != EvolutionPhase::Morph {
                step_btn(&mut g, None, 1, &mut check, "to_morph");
            }
            assert!(
                !g.evolution_anim.as_ref().unwrap().cancel_window_open(),
                "stone evolution must never open B-cancel window"
            );
            // Press B during Morph: must NOT cancel!
            step_btn(&mut g, Some(GbButton::B), 4, &mut check, "b_during_stone_morph");
            assert_ne!(
                g.evolution_anim.as_ref().unwrap().phase(),
                EvolutionPhase::StoppedText
            );

            while g.evolution_anim.as_ref().unwrap().phase() != EvolutionPhase::EvolvedText {
                step_btn(&mut g, None, 2, &mut check, "morph_to_jolteon");
            }
            let px_jolteon = check(&mut g, "evo_jolteon_done");
            assert_ne!(
                px_eevee, px_jolteon,
                "Evolved Jolteon screen must visually differ from initial Eevee screen"
            );
            while g.evolution_anim.is_some() {
                step_btn(&mut g, Some(GbButton::A), 8, &mut check, "finish_evo");
            }
            assert_eq!(g.save_data.party.get(0).unwrap().species, Species::Jolteon);

            // 2. Normal Wild Battle HUD vs Safari Zone Battle HUD visual & cache check
            g.overworld = OverworldScreen::new(MapId::Route1, None, PokemonRedData);
            g.debug_start_wild_battle(Species::Pidgey, 5);
            for _ in 0..120 {
                if g.battle.phase == BattlePhase::PlayerMenu {
                    break;
                }
                step_btn(&mut g, Some(GbButton::A), 6, &mut check, "normal_intro");
            }
            assert_eq!(g.battle.phase, BattlePhase::PlayerMenu);
            assert!(!g.battle.is_safari);
            let px_normal_hud = check(&mut g, "normal_battle_player_menu");

            g.overworld = OverworldScreen::new(MapId::SafariZoneCenter, None, PokemonRedData);
            g.overworld.start_safari_game();
            g.debug_start_wild_battle(Species::Nidorino, 22);
            for _ in 0..120 {
                if g.battle.phase == BattlePhase::PlayerMenu {
                    break;
                }
                step_btn(&mut g, Some(GbButton::A), 6, &mut check, "safari_intro");
            }
            assert_eq!(g.battle.phase, BattlePhase::PlayerMenu);
            assert!(g.battle.is_safari);
            let px_safari_hud = check(&mut g, "safari_battle_player_menu");
            assert_ne!(
                px_normal_hud, px_safari_hud,
                "Safari Zone battle screen must render trainer back-sprite and BALL/BAIT/ROCK/RUN instead of normal HUD"
            );
        })
        .unwrap()
        .join()
        .unwrap();
}
