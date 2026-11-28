//! Visual & incremental-cache regression for Overworld HM field moves:
//! `HM01 Cut` (`CutGrass` + `CutTree` OAM animations & block swaps),
//! `HM02 Fly` (`LeaveMapFlyState` bird pickup/departure/arrival),
//! `HM03 Surf` (shore mount `FieldMoveStepState`, water sprite, and menu dismount),
//! and `HM04 Strength` (boulder slide + `BoulderDustState` OAM dust puffs).
use dotzuki_engine::render_config::RenderConfig;
use pokered_app::{render::session::RenderSession, PokemonGame};
use pokered_core::{
    game_state::{GameScreen, Lang},
    overworld::{field_moves::FieldMoveOutcome, Direction, OverworldScreen, TransportMode},
    pokemon::stats::create_pokemon_with_moves,
    save::SaveData,
};
use pokered_data::{
    impl_traits::PokemonRedData, maps::MapId, moves::MoveId, species::Species,
    wild_data::GameVersion,
};
use pokered_renderer::{
    input::{GbButton, InputState},
    FrameBuffer, Rgba,
};

#[test]
fn overworld_hms_cut_fly_surf_strength_incremental_matches_full_and_updates_screen() {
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
                Some("Route1,12,29".to_string()),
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
                Some("Route1,12,29".to_string()),
                false,
                true,
            );
            g.set_seed(42);
            g.state.config.language = Lang::En;
            g.player_name = "RED".to_string();
            g.save_data = SaveData::new();
            g.save_data.player_name = pokered_data::charmap::encode_string("RED").unwrap();
            g.save_data.game_data.obtained_badges = 0xFF;

            let venusaur = create_pokemon_with_moves(
                Species::Venusaur,
                45,
                [0x9A, 0x78],
                [MoveId::Cut, MoveId::RazorLeaf, MoveId::None, MoveId::None],
            )
            .unwrap();
            let lapras = create_pokemon_with_moves(
                Species::Lapras,
                75,
                [0x9A, 0x78],
                [MoveId::Surf, MoveId::Strength, MoveId::IceBeam, MoveId::None],
            )
            .unwrap();
            g.save_data.party.add(venusaur).unwrap();
            g.save_data.party.add(lapras).unwrap();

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

            let step_btn = |game: &mut PokemonGame,
                            btn: Option<GbButton>,
                            hold_all: bool,
                            frames: usize,
                            check_fn: &mut dyn FnMut(&mut PokemonGame, &str) -> FrameBuffer,
                            tag: &str|
             -> FrameBuffer {
                let mut inp = InputState::new();
                let mut last = FrameBuffer::new(RenderConfig::new(160, 144), Rgba::WHITE);
                let release_frame = if frames >= 6 { 4 } else { 1 };
                for f in 0..frames {
                    inp.begin_frame();
                    if f == 0 {
                        if let Some(b) = btn {
                            inp.press(b);
                        }
                    } else if !hold_all && f == release_frame {
                        if let Some(b) = btn {
                            inp.release(b);
                        }
                    }
                    game.update(&inp);
                    last = check_fn(game, tag);
                }
                last
            };

            // 1. HM01 Cut on tall grass (`CutGrass`): Route1 (12, 29) facing down -> (12, 30)
            g.state.screen = GameScreen::Overworld;
            g.overworld.state.player.facing = Direction::Down;
            let fb_grass_before = step_btn(&mut g, None, false, 4, &mut check, "route1_grass_before");
            let cut_grass_out =
                g.overworld
                    .use_field_move(MoveId::Cut, &venusaur, 0xFF, MapId::PalletTown);
            assert_eq!(cut_grass_out, FieldMoveOutcome::Done);
            for _ in 0..25 {
                if g.overworld.pending_dialogue.is_none() {
                    break;
                }
                step_btn(&mut g, Some(GbButton::A), false, 8, &mut check, "dismiss_cut_grass");
            }
            let fb_grass_after = step_btn(&mut g, None, false, 36, &mut check, "cut_grass_anim");
            assert_ne!(
                fb_grass_before.packed(),
                fb_grass_after.packed(),
                "CutGrass must visually clear the tall grass block ahead"
            );

            // 2. HM01 Cut on overworld tree (`CutTree`): PewterCity (27, 4) facing left -> (26, 4)
            g.overworld = OverworldScreen::new(MapId::PewterCity, None, PokemonRedData);
            g.overworld.state.player.x = 27;
            g.overworld.state.player.y = 4;
            g.overworld.state.player.facing = Direction::Left;
            let fb_tree_before = step_btn(&mut g, None, false, 4, &mut check, "pewter_tree_before");
            let cut_tree_out =
                g.overworld
                    .use_field_move(MoveId::Cut, &venusaur, 0xFF, MapId::PalletTown);
            assert_eq!(cut_tree_out, FieldMoveOutcome::Done);
            for _ in 0..25 {
                if g.overworld.pending_dialogue.is_none() {
                    break;
                }
                step_btn(&mut g, Some(GbButton::A), false, 8, &mut check, "dismiss_cut_tree");
            }
            let fb_tree_after = step_btn(&mut g, None, false, 36, &mut check, "cut_tree_anim");
            assert_ne!(
                fb_tree_before.packed(),
                fb_tree_after.packed(),
                "CutTree must visually replace the cuttable tree block"
            );

            // 3. HM03 Surf: shore mount (5,13)->(5,14) + water sprite + active menu dismount (5,14)->(5,13)
            g.overworld = OverworldScreen::new(MapId::PalletTown, None, PokemonRedData);
            g.overworld.state.player.x = 5;
            g.overworld.state.player.y = 13;
            g.overworld.state.player.facing = Direction::Down;
            let fb_shore = step_btn(&mut g, None, false, 4, &mut check, "pallet_surf_shore");
            assert_eq!(
                g.overworld
                    .use_field_move(MoveId::Surf, &lapras, 0xFF, MapId::PalletTown),
                FieldMoveOutcome::Done
            );
            for _ in 0..25 {
                if g.overworld.pending_dialogue.is_none() {
                    break;
                }
                step_btn(&mut g, Some(GbButton::A), false, 8, &mut check, "dismiss_surf_mount");
            }
            // 37 white + 23 map-only restore + 16 step frames = 76 frames
            let fb_surfing = step_btn(&mut g, None, false, 90, &mut check, "surf_mount_step");
            assert_eq!(g.overworld.state.player.transport, TransportMode::Surfing);
            assert_eq!((g.overworld.state.player.x, g.overworld.state.player.y), (5, 14));
            assert_ne!(fb_shore.packed(), fb_surfing.packed(), "Surfing sprite must differ from shore walking");

            g.overworld.state.player.facing = Direction::Up;
            assert_eq!(
                g.overworld
                    .use_field_move(MoveId::Surf, &lapras, 0xFF, MapId::PalletTown),
                FieldMoveOutcome::Done
            );
            step_btn(&mut g, None, false, 90, &mut check, "surf_dismount_step");
            assert_eq!(g.overworld.state.player.transport, TransportMode::Walking);
            assert_eq!((g.overworld.state.player.x, g.overworld.state.player.y), (5, 13));

            // 4. HM02 Fly: bird departure (`LeaveMapFlyState`) -> whiteout -> arrival (`EnterMapAnim`)
            g.overworld.fly_warp_to(MapId::PewterCity, 13, 26);
            for _ in 0..35 {
                if g.overworld.state.current_map == MapId::PewterCity && g.overworld.fly_departure.is_none() {
                    break;
                }
                step_btn(&mut g, None, false, 10, &mut check, "fly_bird_departure_and_arrival");
            }
            step_btn(&mut g, None, false, 30, &mut check, "fly_bird_arrival");
            assert_eq!(g.overworld.state.current_map, MapId::PewterCity);

            // 5. HM04 Strength: boulder slide + `BoulderDustState` OAM dust puffs on SeafoamIslandsB3F
            g.overworld = OverworldScreen::new(MapId::SeafoamIslandsB3F, None, PokemonRedData);
            g.overworld.state.player.x = 4;
            g.overworld.state.player.y = 14;
            g.overworld.state.player.facing = Direction::Right;
            g.overworld.strength_active = true;
            let fb_boulder_before = step_btn(&mut g, None, false, 4, &mut check, "boulder_before");
            let fb_boulder_after =
                step_btn(&mut g, Some(GbButton::Right), true, 36, &mut check, "boulder_push_dust");
            assert_ne!(
                fb_boulder_before.packed(),
                fb_boulder_after.packed(),
                "Strength boulder push must visually move the boulder"
            );
        })
        .unwrap()
        .join()
        .unwrap();
}
