//! Visual & `RenderSession` incremental-vs-full cache regressions for all
//! remaining subsystems (`s25`-`s29`):
//! 1. `GameScreen::Shop` (`MainMenu` -> `Buy` scroll -> `Quantity` -> `Confirm` -> `Sell`),
//! 2. `GameScreen::Pokedex` (`List` scroll -> `SideMenu` -> `Entry` page flip -> `Area` 25-frame blink),
//! 3. `GameScreen::TrainerCard` (0 badges vs 8 badges),
//! 4. `GameScreen::Elevator` & `GameScreen::FilterBag` cursor scrolling,
//! 5. `GameScreen::SaveMenu` (`AskSave` -> `ConfirmOverwrite` -> `Saving`),
//! 6. `GameScreen::Battle` (`Substitute` doll creation/break & `Ditto` `Transform` sprite morph).
use dotzuki_engine::render_config::RenderConfig;
use pokered_app::{render::session::RenderSession, PokemonGame};
use pokered_core::{
    battle::BattleScreen,
    elevator_screen::ElevatorScreen,
    game_state::{GameScreen, Lang, SaveFileSummary},
    items::{MartState, ShopInventory},
    overworld::OverworldScreen,
    pokedex_screen::PokedexScreenState,
    pokemon::stats::create_pokemon_with_moves,
    save::SaveData,
};
use pokered_data::{
    impl_traits::PokemonRedData, items::ItemId, maps::MapId, moves::MoveId, species::Species,
    wild_data::GameVersion,
};
use pokered_renderer::{
    input::{GbButton, InputState},
    FrameBuffer, Rgba,
};

fn fresh_game() -> PokemonGame {
    #[cfg(feature = "debug-server")]
    let mut g = PokemonGame::new_with_options(
        GameVersion::Red,
        None,
        None,
        None,
        true,
        Some("ViridianMart,2,5".to_string()),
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
        Some("ViridianMart,2,5".to_string()),
        false,
        true,
    );
    g.set_seed(42);
    g.state.config.language = Lang::En;
    g.player_name = "RED".to_string();
    g.save_data = SaveData::new();
    g.save_data.player_name = pokered_data::charmap::encode_string("RED").unwrap();
    g.save_data.game_data.player_id = 0x2222;
    g.save_data.game_data.player_money = 5000;
    g
}

#[test]
fn shop_pokedex_card_elevator_filterbag_and_save_incremental_matches_full() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            let mut g = fresh_game();
            g.save_data
                .game_data
                .bag
                .add_item(ItemId::Potion, 3)
                .unwrap();
            g.save_data
                .game_data
                .bag
                .add_item(ItemId::FreshWater, 1)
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

            let step_btn = |game: &mut PokemonGame,
                            btn: Option<GbButton>,
                            frames: usize,
                            check_fn: &mut dyn FnMut(&mut PokemonGame, &str) -> FrameBuffer,
                            tag: &str|
             -> FrameBuffer {
                let mut inp = InputState::new();
                let mut last = FrameBuffer::new(RenderConfig::new(160, 144), Rgba::WHITE);
                for f in 0..frames {
                    inp.begin_frame();
                    if f == 0 {
                        if let Some(b) = btn {
                            inp.press(b);
                        }
                    } else if f == 2 {
                        if let Some(b) = btn {
                            inp.release(b);
                        }
                    }
                    game.update(&inp);
                    last = check_fn(game, tag);
                }
                last
            };

            // 1. Shop (`MainMenu` -> `Buy` scroll -> `Quantity` -> `Confirm` -> cancel back -> `Sell`)
            let mut mart = MartState::new(ShopInventory::new(vec![
                ItemId::PokeBall,
                ItemId::Antidote,
                ItemId::ParlyzHeal,
                ItemId::BurnHeal,
            ]));
            mart.configure_field_text(1);
            g.state.screen = GameScreen::Shop(mart);
            let fb_mart_main = step_btn(&mut g, None, 4, &mut check, "mart_main");
            step_btn(&mut g, Some(GbButton::A), 25, &mut check, "mart_enter_buy");
            let fb_mart_buy = step_btn(&mut g, Some(GbButton::Down), 6, &mut check, "mart_buy_scroll");
            assert_ne!(fb_mart_main.packed(), fb_mart_buy.packed());
            let fb_mart_qty = step_btn(&mut g, Some(GbButton::A), 6, &mut check, "mart_buy_qty");
            assert_ne!(fb_mart_buy.packed(), fb_mart_qty.packed());
            step_btn(&mut g, Some(GbButton::Up), 6, &mut check, "mart_buy_qty_inc");
            step_btn(&mut g, Some(GbButton::A), 15, &mut check, "mart_buy_confirm_prompt");
            step_btn(&mut g, Some(GbButton::B), 10, &mut check, "mart_cancel_confirm");
            step_btn(&mut g, Some(GbButton::B), 25, &mut check, "mart_back_main");
            step_btn(&mut g, Some(GbButton::Down), 6, &mut check, "mart_cursor_sell");
            step_btn(&mut g, Some(GbButton::A), 25, &mut check, "mart_enter_sell");

            // 2. Pokédex (`List` scroll -> `SideMenu` -> `Entry` page flip -> `Area` 25-frame blink)
            g.save_data.game_data.pokedex.set_seen(Species::Bulbasaur);
            g.save_data.game_data.pokedex.set_owned(Species::Charmander);
            g.save_data.game_data.pokedex.set_owned(Species::Pidgey);
            g.pokedex_screen =
                PokedexScreenState::new(g.save_data.game_data.pokedex.clone(), GameVersion::Red);
            g.state.screen = GameScreen::Pokedex;
            let fb_dex_list = step_btn(&mut g, None, 4, &mut check, "dex_list");
            for _ in 0..20 {
                if g.pokedex_screen.cursor_species() == Species::Pidgey {
                    break;
                }
                step_btn(&mut g, Some(GbButton::Down), 4, &mut check, "dex_cursor_pidgey");
            }
            assert_eq!(g.pokedex_screen.cursor_species(), Species::Pidgey);
            step_btn(&mut g, Some(GbButton::A), 4, &mut check, "dex_side_menu");
            let fb_dex_entry = step_btn(&mut g, Some(GbButton::A), 70, &mut check, "dex_entry_p0");
            assert_ne!(fb_dex_list.packed(), fb_dex_entry.packed());
            step_btn(&mut g, Some(GbButton::A), 6, &mut check, "dex_entry_p1");
            for _ in 0..4 {
                if g.pokedex_screen.mode() == pokered_core::pokedex_screen::PokedexScreenMode::List {
                    break;
                }
                step_btn(&mut g, Some(GbButton::A), 6, &mut check, "dex_entry_close");
            }
            step_btn(&mut g, Some(GbButton::A), 4, &mut check, "dex_side_menu_2");
            step_btn(&mut g, Some(GbButton::Down), 4, &mut check, "dex_side_cry");
            step_btn(&mut g, Some(GbButton::Down), 4, &mut check, "dex_side_area");
            let fb_dex_area_0 = step_btn(&mut g, Some(GbButton::A), 4, &mut check, "dex_area_f0");
            let fb_dex_area_blink = step_btn(&mut g, None, 26, &mut check, "dex_area_blink");
            assert_ne!(
                fb_dex_area_0.packed(),
                fb_dex_area_blink.packed(),
                "Pidgey habitat nest markers must blink across 25 frames"
            );

            // 3. TrainerCard (0 badges vs 8 badges)
            g.save_data.game_data.obtained_badges = 0x00;
            g.state.screen = GameScreen::TrainerCard;
            let fb_card_0 = step_btn(&mut g, None, 4, &mut check, "trainer_card_0");
            g.save_data.game_data.obtained_badges = 0xFF;
            let fb_card_8 = step_btn(&mut g, None, 4, &mut check, "trainer_card_8");
            assert_ne!(fb_card_0.packed(), fb_card_8.packed());

            // 4. Elevator & FilterBag overlays
            g.overworld =
                OverworldScreen::new(MapId::RocketHideoutElevator, None, PokemonRedData);
            g.elevator_screen =
                Some(ElevatorScreen::new(vec!["B1F".into(), "B2F".into(), "B4F".into()]));
            g.state.screen = GameScreen::Elevator;
            let fb_elev_0 = step_btn(&mut g, None, 4, &mut check, "elevator_b1f");
            let fb_elev_1 = step_btn(&mut g, Some(GbButton::Down), 6, &mut check, "elevator_b2f");
            assert_ne!(fb_elev_0.packed(), fb_elev_1.packed());

            g.overworld = OverworldScreen::new(MapId::CeladonMartRoof, None, PokemonRedData);
            g.elevator_screen = Some(ElevatorScreen::new_filtered(vec![
                "FRESH_WATER".into(),
                "SODA_POP".into(),
            ]));
            g.state.screen = GameScreen::FilterBag;
            let fb_fbag_0 = step_btn(&mut g, None, 4, &mut check, "filter_bag_0");
            let fb_fbag_1 =
                step_btn(&mut g, Some(GbButton::Down), 6, &mut check, "filter_bag_1");
            assert_ne!(fb_fbag_0.packed(), fb_fbag_1.packed());

            // 5. SaveMenu (`AskSave` -> cursor `No` -> `Yes` -> `ConfirmOverwrite` -> `Saving`)
            g.state.save_summary = Some(SaveFileSummary {
                player_name: "BLUE".into(),
                player_id: 0x1111,
                badges: 1,
                pokedex_owned: 5,
                play_time_hours: 1,
                play_time_minutes: 20,
                play_time_seconds: 0,
            });
            g.handle_transition(GameScreen::SaveMenu);
            let fb_save_yes = step_btn(&mut g, None, 4, &mut check, "save_ask_yes");
            let fb_save_no = step_btn(&mut g, Some(GbButton::Down), 4, &mut check, "save_ask_no");
            assert_ne!(fb_save_yes.packed(), fb_save_no.packed());
            step_btn(&mut g, Some(GbButton::Up), 4, &mut check, "save_ask_yes_again");
            step_btn(
                &mut g,
                Some(GbButton::A),
                4,
                &mut check,
                "save_confirm_overwrite",
            );
            assert_eq!(
                g.save_menu.phase,
                pokered_core::save_menu::SavePhase::ConfirmOverwrite
            );
            let fb_saving = step_btn(&mut g, Some(GbButton::A), 6, &mut check, "save_now_saving");
            assert_ne!(fb_save_yes.packed(), fb_saving.packed());
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn battle_substitute_and_transform_incremental_matches_full() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            let mut g = fresh_game();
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

            // 1. Substitute doll creation & back-sprite replacement
            let snorlax = create_pokemon_with_moves(
                Species::Snorlax,
                40,
                [0x9A, 0x78],
                [MoveId::Substitute, MoveId::Amnesia, MoveId::None, MoveId::None],
            )
            .unwrap();
            let machop = create_pokemon_with_moves(
                Species::Machop,
                22,
                [0x9A, 0x78],
                [MoveId::Splash, MoveId::None, MoveId::None, MoveId::None],
            )
            .unwrap();
            g.battle = BattleScreen::from_parties(true, &[snorlax], &[machop], None);
            g.battle.set_presentation_enabled(true);
            g.battle.phase = pokered_core::battle::BattlePhase::PlayerMenu;
            g.state.screen = GameScreen::Battle;

            let mut inp = InputState::new();
            g.update(&inp);
            let fb_before_sub = check(&mut g, "battle_snorlax_before_sub");

            // FIGHT -> Substitute (slot 0) -> drive through animation to next PlayerMenu
            for f in 0..400 {
                inp.begin_frame();
                if f == 0 || f == 4 || (f > 10 && f % 14 == 0) {
                    inp.press(GbButton::A);
                } else if f == 2 || f == 6 || (f > 10 && f % 14 == 2) {
                    inp.release(GbButton::A);
                }
                g.update(&inp);
                check(&mut g, "battle_sub_turn");
                if f > 12 && g.battle.phase == pokered_core::battle::BattlePhase::PlayerMenu {
                    break;
                }
            }
            assert_eq!(g.battle.phase, pokered_core::battle::BattlePhase::PlayerMenu);
            let fb_after_sub = check(&mut g, "battle_sub_doll_menu");
            assert_ne!(
                fb_before_sub.packed(),
                fb_after_sub.packed(),
                "Substitute doll must change BattleScreen framebuffer"
            );

            // 2. Ditto Transform into Kadabra
            let ditto = create_pokemon_with_moves(
                Species::Ditto,
                60,
                [0x9A, 0x78],
                [MoveId::Transform, MoveId::None, MoveId::None, MoveId::None],
            )
            .unwrap();
            let kadabra = create_pokemon_with_moves(
                Species::Kadabra,
                25,
                [0x9A, 0x78],
                [MoveId::Splash, MoveId::None, MoveId::None, MoveId::None],
            )
            .unwrap();
            g.battle = BattleScreen::from_parties(true, &[ditto], &[kadabra], None);
            g.battle.set_presentation_enabled(true);
            g.battle.phase = pokered_core::battle::BattlePhase::PlayerMenu;
            inp = InputState::new();
            g.update(&inp);
            let fb_ditto = check(&mut g, "battle_ditto_before_tf");

            for f in 0..400 {
                inp.begin_frame();
                if f == 0 || f == 4 || (f > 10 && f % 14 == 0) {
                    inp.press(GbButton::A);
                } else if f == 2 || f == 6 || (f > 10 && f % 14 == 2) {
                    inp.release(GbButton::A);
                }
                g.update(&inp);
                check(&mut g, "battle_transform_turn");
                if f > 12 && g.battle.phase == pokered_core::battle::BattlePhase::PlayerMenu {
                    break;
                }
            }
            assert_eq!(g.battle.phase, pokered_core::battle::BattlePhase::PlayerMenu);
            let fb_morphed = check(&mut g, "battle_ditto_morphed");
            assert_ne!(
                fb_ditto.packed(),
                fb_morphed.packed(),
                "Transform must morph Ditto's back-sprite on BattleScreen"
            );
        })
        .unwrap()
        .join()
        .unwrap();
}
