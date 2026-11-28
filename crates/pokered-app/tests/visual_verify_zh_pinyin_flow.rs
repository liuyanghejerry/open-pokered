//! Visual & incremental-cache regression for Chinese (`Lang::Zh`) LanguageSelect
//! and Pinyin IME naming screen transitions.
use dotzuki_engine::render_config::RenderConfig;
use pokered_app::{render::session::RenderSession, PokemonGame};
use pokered_core::{
    game_state::{GameScreen, Lang},
    naming_screen::{InputMode, NamingScreenState, NamingScreenType},
    oak_speech::OakSpeechPhase,
};
use pokered_data::wild_data::GameVersion;
use pokered_renderer::{
    input::{GbButton, InputState},
    FrameBuffer, Rgba,
};

#[test]
fn language_select_and_chinese_pinyin_naming_incremental_matches_full_and_renders_distinct_states() {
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
            g.state.screen = GameScreen::LanguageSelect;

            let mut session = RenderSession::new();
            let mut cached = FrameBuffer::new(RenderConfig::new(160, 144), Rgba::WHITE);
            let mut render_and_check = |game: &mut PokemonGame, tag: &str| -> Vec<u8> {
                let mut scroll = |_: &mut [u8], _: usize, _: usize, _: i32, _: i32, _: u8| {};
                session.render(game, &mut cached, &mut scroll);
                let mut full = FrameBuffer::new(RenderConfig::new(160, 144), Rgba::WHITE);
                game.draw(&mut full);
                assert_eq!(cached.packed(), full.packed(), "cache mismatch at {tag}");
                full.packed().to_vec()
            };

            let tap = |game: &mut PokemonGame, btn: GbButton| {
                let mut inp = InputState::new();
                inp.begin_frame();
                inp.press(btn);
                game.update(&inp);
                inp.begin_frame();
                inp.release(btn);
                game.update(&inp);
            };

            // 1. LanguageSelect: English vs Chinese visual comparison
            let px_lang_en = render_and_check(&mut g, "lang_select_en");
            assert_eq!(g.state.config.language, Lang::En);
            tap(&mut g, GbButton::Down);
            assert_eq!(g.state.config.language, Lang::Zh);
            let px_lang_zh = render_and_check(&mut g, "lang_select_zh");
            assert_ne!(px_lang_en, px_lang_zh, "LanguageSelect cursor must visually move to 中文");

            // 2. OakSpeech PlayerNaming in Chinese: Alphabet -> Pinyin -> 'xiao' candidates -> committed '小'
            g.state.screen = GameScreen::OakSpeech;
            g.oak_speech.language = Lang::Zh;
            g.oak_speech.phase = OakSpeechPhase::PlayerNaming;
            g.oak_speech.naming_screen = Some(NamingScreenState::new(NamingScreenType::Player));

            let px_alphabet = render_and_check(&mut g, "zh_naming_alphabet");
            tap(&mut g, GbButton::Select);
            assert_eq!(
                g.oak_speech.naming_screen.as_ref().unwrap().input_mode,
                InputMode::Pinyin
            );
            let px_pinyin_empty = render_and_check(&mut g, "zh_naming_pinyin_empty");
            assert_ne!(
                px_alphabet, px_pinyin_empty,
                "Pinyin mode must visually replace the lower alphabet rows"
            );

            // Type 'A' (cursor starts at (0,0) = 'A') -> pinyin_buf = "a", candidates = ['阿', ...]
            tap(&mut g, GbButton::A);
            assert_eq!(g.oak_speech.naming_screen.as_ref().unwrap().pinyin_buf, "a");
            assert!(!g.oak_speech.naming_screen.as_ref().unwrap().pinyin_candidates.is_empty());
            let px_pinyin_cand = render_and_check(&mut g, "zh_naming_pinyin_candidates");
            assert_ne!(
                px_pinyin_empty, px_pinyin_cand,
                "Typing a pinyin letter must visually populate the CJK candidate strip"
            );

            // Move cursor down 3 rows into candidate strip (row 3, col 0 = '阿') and commit with A
            for _ in 0..3 {
                tap(&mut g, GbButton::Down);
            }
            tap(&mut g, GbButton::A);
            assert_eq!(g.oak_speech.naming_screen.as_ref().unwrap().name(), "阿");
            let px_committed = render_and_check(&mut g, "zh_naming_committed_cjk");
            assert_ne!(
                px_pinyin_empty, px_committed,
                "Committing a CJK character must render it in the top name slots"
            );
        })
        .unwrap()
        .join()
        .unwrap();
}
