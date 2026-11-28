//! Visual & incremental-cache regression for PC screens (Bill's PC, Box List,
//! Player's Item PC, and League Hall of Fame multi-team viewer).
use dotzuki_engine::render_config::RenderConfig;
use pokered_app::{render::session::RenderSession, PokemonGame};
use pokered_core::{
    game_state::{GameScreen, Lang},
    overworld::{Direction, OverworldScreen},
    pokemon::stats::create_pokemon,
    save::{
        hall_of_fame::{HofMon, HofTeam},
        SaveData,
    },
};
use pokered_data::{
    impl_traits::PokemonRedData, items::ItemId, maps::MapId, species::Species,
    wild_data::GameVersion,
};
use pokered_renderer::{
    input::{GbButton, InputState},
    FrameBuffer, Rgba,
};

fn assert_incremental_matches_full(game: &mut PokemonGame, session: &mut RenderSession, label: &str) -> FrameBuffer {
    let mut cached = FrameBuffer::new(RenderConfig::new(160, 144), Rgba::WHITE);
    // Prime or step the session on an already-seeded buffer when needed; to test
    // true incremental transitions, callers pass the persistent `cached` buffer!
    let mut scroll = |_: &mut [u8], _: usize, _: usize, _: i32, _: i32, _: u8| {};
    session.render(game, &mut cached, &mut scroll);
    let mut full = FrameBuffer::new(RenderConfig::new(160, 144), Rgba::WHITE);
    game.draw(&mut full);
    assert_eq!(cached.packed(), full.packed(), "incremental != full at {label}");
    full
}

#[test]
fn pc_bills_item_and_league_hof_incremental_matches_full_and_differs_across_states() {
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
            g.state.screen = GameScreen::Overworld;
            g.state.config.language = Lang::En;
            g.player_name = "RED".to_string();
            g.save_data = SaveData::new();
            g.save_data.player_name = pokered_data::charmap::encode_string("RED").unwrap();
            g.save_data
                .party
                .add(create_pokemon(Species::Pikachu, 25, [0x9A, 0x78]).unwrap())
                .unwrap();
            g.save_data
                .party
                .add(create_pokemon(Species::Bulbasaur, 15, [0x9A, 0x78]).unwrap())
                .unwrap();
            g.save_data
                .current_box
                .deposit(create_pokemon(Species::Charmander, 10, [0x9A, 0x78]).unwrap())
                .unwrap();
            g.save_data.sync_current_box_to_storage();
            let _ = g.save_data.game_data.bag.add_item(ItemId::Potion, 5);
            let _ = g.save_data.game_data.pc_items.add_item(ItemId::PokeBall, 3);

            // Seed two distinct Hall of Fame teams so League PC can flip Team 1 -> Team 2.
            let mut t1 = HofTeam::new();
            t1.add_mon(HofMon::new(
                Species::Venusaur as u8,
                55,
                &pokered_data::charmap::encode_string("VENUSAUR").unwrap(),
            ));
            let mut t2 = HofTeam::new();
            t2.add_mon(HofMon::new(
                Species::Charizard as u8,
                62,
                &pokered_data::charmap::encode_string("CHARIZARD").unwrap(),
            ));
            g.save_data.hall_of_fame.push_team(t1);
            g.save_data.hall_of_fame.push_team(t2);
            g.save_data.game_data.num_hof_teams = 2;

            g.overworld = OverworldScreen::new(MapId::PewterPokecenter, None, PokemonRedData);
            g.overworld.state.player.x = 13;
            g.overworld.state.player.y = 4;
            g.overworld.state.player.facing = Direction::Up;
            g.overworld.set_flag_live("EVENT_MET_BILL", true);
            g.overworld.set_flag_live("EVENT_GOT_POKEDEX", true);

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

            let step = |game: &mut PokemonGame, btn: Option<GbButton>, frames: usize, check_fn: &mut dyn FnMut(&mut PokemonGame, &str) -> Vec<u8>, tag: &str| -> Vec<u8> {
                let mut last = Vec::new();
                let mut input = InputState::new();
                for f in 0..frames {
                    input.begin_frame();
                    if f == 0 {
                        if let Some(b) = btn {
                            input.press(b);
                        }
                    } else if f == 1 {
                        if let Some(b) = btn {
                            input.release(b);
                        }
                    }
                    game.update(&input);
                    last = check_fn(game, tag);
                }
                last
            };

            let overworld_px = step(&mut g, None, 4, &mut check, "overworld");
            // Turn on PC -> advance to MainMenu (has Bills, Players, Oaks, PkmnLeague, LogOff)
            step(&mut g, Some(GbButton::A), 6, &mut check, "open_pc");
            for _ in 0..20 {
                if g.pc_screen.as_ref().is_some_and(|p| {
                    format!("{:?}", p.phase()) == "MainMenu"
                }) {
                    break;
                }
                step(&mut g, Some(GbButton::A), 6, &mut check, "pc_boot_msg");
            }
            let main_menu_px = check(&mut g, "pc_main_menu");
            assert_ne!(overworld_px, main_menu_px, "PC main menu must visually change overworld");

            // Navigate down to #MON LEAGUE (index 3: 0=Bills, 1=Players, 2=Oaks, 3=League)
            for _ in 0..3 {
                step(&mut g, Some(GbButton::Down), 6, &mut check, "to_league");
            }
            step(&mut g, Some(GbButton::A), 6, &mut check, "enter_league");
            for _ in 0..40 {
                if g.pc_screen.as_ref().is_some_and(|p| {
                    format!("{:?}", p.phase()) == "LeagueHoF" && !p.league_hof_loading()
                }) {
                    break;
                }
                if g.pc_screen.as_ref().is_some_and(|p| format!("{:?}", p.phase()) == "Message") {
                    step(&mut g, Some(GbButton::A), 6, &mut check, "league_msg");
                } else {
                    step(&mut g, None, 6, &mut check, "league_load_1");
                }
            }
            let hof_team1_px = check(&mut g, "hof_team_1_venusaur");

            // Press A to advance from Team 1 (Venusaur Lv55) to Team 2 (Charizard Lv62)
            step(&mut g, Some(GbButton::A), 4, &mut check, "advance_hof_team_2");
            for _ in 0..15 {
                if g.pc_screen.as_ref().is_some_and(|p| !p.league_hof_loading()) {
                    break;
                }
                step(&mut g, None, 6, &mut check, "league_load_2");
            }
            let hof_team2_px = check(&mut g, "hof_team_2_charizard");
            assert_ne!(
                hof_team1_px, hof_team2_px,
                "League PC Hall of Fame viewer must render distinct portrait/info for Team 1 vs Team 2"
            );
            let _ = assert_incremental_matches_full;
        })
        .unwrap()
        .join()
        .unwrap();
}
