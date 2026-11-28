use pokered_data::TILE_SIZE_PX;
use pokered_renderer::embedded_font::{
    self, box_tiles, draw_box_tile, draw_text_indexed as draw_text, fill_tile,
};
use pokered_renderer::{FrameBuffer, Rgba};
use pokered_core::game_state::Lang;

use crate::engine::{Painter, Rgba as EngineRgba, TilePos, TileRect};

pub struct FrameBufferPainter<'fb> {
    fb: &'fb mut FrameBuffer,
    pub lang: Lang,
}

impl<'fb> FrameBufferPainter<'fb> {
    pub fn new(fb: &'fb mut FrameBuffer) -> Self {
        Self { fb, lang: Lang::default() }
    }

    pub fn with_lang(mut self, lang: Lang) -> Self {
        self.lang = lang;
        self
    }
}

impl<'fb> Painter for FrameBufferPainter<'fb> {
    fn clear(&mut self, color: EngineRgba) {
        #[cfg(all(target_os = "none", target_arch = "arm"))]
        if color == Rgba::WHITE
            && self
                .fb
                .display_palette()
                .color(pokered_renderer::palette::GbColor::White)
                == Rgba::WHITE
        {
            pokered_renderer::gba_dma::clear_frame(self.fb);
            return;
        }
        self.fb.clear(color);
    }

    fn draw_text_box(&mut self, rect: TileRect, color: EngineRgba) {
        // `rect.tw`/`rect.th` are TOTAL tile dimensions including borders, matching
        // the canonical `pokered_renderer::textbox::TextBoxFrame::draw_frame` semantics
        // and the convention used by all `ui_layouts/v1/*.json` files. A box at
        // `tx=8, ty=12, tw=12, th=6` therefore occupies tile columns 8..=19 and
        // rows 12..=17 (the full screen is 20×18 tiles).
        //
        // Borders are drawn at the rect's outer edge; the interior runs from
        // `(tx+1, ty+1)` to `(tx+tw-2, ty+th-2)` inclusive — which matches the
        // `+1`/`+1` interior origin set by `Ui::text_box` for label placement.
        if rect.tw < 2 || rect.th < 2 {
            return;
        }
        let bg = Rgba::WHITE;
        let t = TILE_SIZE_PX;
        let (x, y) = (rect.tx * t, rect.ty * t);
        let (right, bottom) = (x + (rect.tw - 1) * t, y + (rect.th - 1) * t);
        let (inner_w, inner_h) = ((rect.tw - 2) * t, (rect.th - 2) * t);
        // TextBoxBorder writes opaque white tiles. Quantize/fill that paper
        // once, then batch the repeated original $7A/$7C ink runs instead of
        // quantizing every pixel of every empty interior tile on the GBA.
        self.fb.fill_rect(x, y, rect.tw * t, rect.th * t, bg);
        // $7A = [00,00,FF,00,FF,FF,00,00] on BOTH horizontal edges.
        for edge_y in [y, bottom] {
            self.fb.fill_rect(x + t, edge_y + 2, inner_w, 1, color);
            self.fb.fill_rect(x + t, edge_y + 4, inner_w, 2, color);
        }
        // $7C = [28;8] on BOTH vertical edges (columns 2 and 4).
        for edge_x in [x, right] {
            self.fb.fill_rect(edge_x + 2, y + t, 1, inner_h, color);
            self.fb.fill_rect(edge_x + 4, y + t, 1, inner_h, color);
        }
        for (glyph, px, py) in [
            (&box_tiles::TOP_LEFT, x, y),
            (&box_tiles::TOP_RIGHT, right, y),
            (&box_tiles::BOTTOM_LEFT, x, bottom),
            (&box_tiles::BOTTOM_RIGHT, right, bottom),
        ] {
            embedded_font::draw_glyph(glyph, px, py, color, bg, self.fb);
        }
    }

    fn draw_text(&mut self, pos: TilePos, text: &str, color: EngineRgba) {
        let (px, mut py) = pos.to_pixels();
        if self.lang == Lang::Zh {
            py = py.saturating_sub(1);
        }
        draw_text(text, px, py, color, self.fb);
    }

    // Pixel-precise text: mixed 5-pixel Latin and 10-pixel Chinese glyphs cannot
    // share a flush right edge when snapped to the 8 px tile grid, so callers
    // that need exact alignment (e.g. the CONTINUE info values) draw through
    // this path. Layouts must also opt in through their theme; ordinary
    // Game Boy layouts continue to use the tile path.
    fn draw_text_px(&mut self, px: u32, py: u32, text: &str, color: EngineRgba) {
        let py = if self.lang == Lang::Zh {
            py.saturating_sub(1)
        } else {
            py
        };
        draw_text(text, px, py, color, self.fb);
    }

    fn supports_proportional(&self) -> bool {
        true
    }

    fn measure_text_px(&self, text: &str) -> u32 {
        embedded_font::measure_text_indexed(text)
    }

    fn draw_glyph(&mut self, pos: TilePos, glyph: char, color: EngineRgba) {
        let (px, mut py) = pos.to_pixels();
        if self.lang == Lang::Zh {
            py = py.saturating_sub(1);
        }
        if glyph == '▷' {
            // Preserve the project's dedicated 8x9 option-value marker.
            for (y, bits) in [0u8, 0, 0x40, 0x60, 0x50, 0x48, 0x50, 0x60, 0x40]
                .iter()
                .enumerate()
            {
                for x in 0..8 {
                    if bits & (0x80 >> x) != 0 {
                        self.fb.fill_rect(px + x, py + y as u32, 1, 1, color);
                    }
                }
            }
            return;
        }
        let mut buf = [0u8; 4];
        let s = glyph.encode_utf8(&mut buf);
        draw_text(s, px, py, color, self.fb);
    }

    fn draw_pixel_rect(&mut self, px: u32, py: u32, pw: u32, ph: u32, color: EngineRgba) {
        self.fb.fill_rect(px, py, pw, ph, color);
    }

    fn draw_gb_tile(&mut self, pos: TilePos, tile_id: u8, fallback: &str, color: EngineRgba) {
        let (px, py) = pos.to_pixels();
        let ink = color;
        let bg = Rgba::INK_WHITE;
        // The generic widget cursor IDs use the project font's arrows.
        // Only the explicit UI graphics below draw dedicated source tiles.
        match tile_id {
            // Menu cursor ▶
            223 => {
                embedded_font::draw_char('\u{25B6}', px, py, ink, self.fb);
            }
            // Text-box "more text" down arrow ▼
            31 => {
                embedded_font::draw_char('\u{25BC}', px, py, ink, self.fb);
            }
            // The legacy pair is text, not an original-game ligature.
            0xE1 => draw_text("PK", px, py, ink, self.fb),
            0xE2 => draw_text("MN", px + embedded_font::measure_text("PK") - TILE_SIZE_PX, py, ink, self.fb),
            // Default box-border tile set (0x79–0x7F)
            0x79 => draw_box_tile(&box_tiles::TOP_LEFT, &box_tiles::outside::TOP_LEFT, px, py, ink, bg, self.fb),
            0x7A => draw_box_tile(&box_tiles::HORIZONTAL, &box_tiles::outside::HORIZONTAL, px, py, ink, bg, self.fb),
            0x7B => draw_box_tile(&box_tiles::TOP_RIGHT, &box_tiles::outside::TOP_RIGHT, px, py, ink, bg, self.fb),
            0x7C => draw_box_tile(&box_tiles::VERTICAL_LEFT, &box_tiles::outside::VERTICAL_LEFT, px, py, ink, bg, self.fb),
            0x7D => draw_box_tile(&box_tiles::BOTTOM_LEFT, &box_tiles::outside::BOTTOM_LEFT, px, py, ink, bg, self.fb),
            0x7E => draw_box_tile(&box_tiles::BOTTOM_RIGHT, &box_tiles::outside::BOTTOM_RIGHT, px, py, ink, bg, self.fb),
            0x7F => fill_tile(px, py, bg, self.fb),
            // Naming slots use the open font's underscore in both poses.
            0x76 | 0x77 => draw_text("_", px, py.saturating_sub(if tile_id == 0x77 { 6 } else { 4 }), ink, self.fb),
            // Unknown tile id — fall back to the placeholder text glyph.
            _ => draw_text(fallback, px, py, ink, self.fb),
        }
    }
}

#[cfg(test)]
mod project_font_pixel_tests {
    use super::*;
    use dotzuki_engine::render_config::RenderConfig;
    use dotzuki_renderer::embedded_font as fusion;

    fn assert_same_pixels(actual: &FrameBuffer, expected: &FrameBuffer) {
        for y in 0..32 {
            for x in 0..96 {
                assert_eq!(actual.get_pixel(x, y), expected.get_pixel(x, y), "pixel({x},{y})");
            }
        }
    }

    #[test]
    fn production_text_paths_keep_project_font_for_both_languages() {
        for lang in [Lang::En, Lang::Zh] {
            for text in ["POKéMON 123!?", "中文皮卡丘", "Pikachu等级10"] {
                for pixel_position in [false, true] {
                    let mut actual = FrameBuffer::new(RenderConfig::new(96, 32), Rgba::WHITE);
                    let mut expected = actual.clone();
                    let mut painter = FrameBufferPainter::new(&mut actual).with_lang(lang);
                    assert_eq!(painter.measure_text_px("A中1"), 20);
                    if pixel_position {
                        painter.draw_text_px(8, 8, text, Rgba::BLACK);
                    } else {
                        painter.draw_text(TilePos::new(1, 1), text, Rgba::BLACK);
                    }
                    fusion::draw_text(text, 8, if lang == Lang::Zh { 7 } else { 8 }, Rgba::BLACK, &mut expected);
                    assert_same_pixels(&actual, &expected);
                }
            }
        }
    }

    #[test]
    fn pkmn_and_naming_slots_use_fusion_pixel() {
        let mut actual = FrameBuffer::new(RenderConfig::new(96, 32), Rgba::WHITE);
        let mut expected = actual.clone();
        let mut painter = FrameBufferPainter::new(&mut actual);
        painter.draw_gb_tile(TilePos::new(1, 1), 0xE1, "PK", Rgba::BLACK);
        painter.draw_gb_tile(TilePos::new(2, 1), 0xE2, "MN", Rgba::BLACK);
        painter.draw_gb_tile(TilePos::new(5, 1), 0x76, "_", Rgba::BLACK);
        painter.draw_gb_tile(TilePos::new(7, 1), 0x77, "_", Rgba::BLACK);
        fusion::draw_text("PKMN", 8, 8, Rgba::BLACK, &mut expected);
        fusion::draw_text("_", 40, 4, Rgba::BLACK, &mut expected);
        fusion::draw_text("_", 56, 2, Rgba::BLACK, &mut expected);
        assert_same_pixels(&actual, &expected);
    }

    #[test]
    fn ordinary_gb_tile_ids_use_fallback_text_instead_of_original_alphabet() {
        for (tile, fallback) in [(0x80, "Z"), (0xF6, "9"), (0x74, "中")] {
            let mut actual = FrameBuffer::new(RenderConfig::new(96, 32), Rgba::WHITE);
            let mut expected = actual.clone();
            FrameBufferPainter::new(&mut actual).draw_gb_tile(TilePos::new(1, 1), tile, fallback, Rgba::BLACK);
            fusion::draw_text(fallback, 8, 8, Rgba::BLACK, &mut expected);
            assert_same_pixels(&actual, &expected);
        }
    }
}

#[cfg(test)]
mod performance_pixel_tests {
    use super::*;
    use dotzuki_engine::render_config::RenderConfig;

    /// The pre-optimization TextBoxBorder renderer writes the source tile at
    /// every cell, including opaque white interior/corner pixels.
    fn original_tile_box(fb: &mut FrameBuffer, rect: TileRect, ink: Rgba) {
        if rect.tw < 2 || rect.th < 2 {
            return;
        }
        for row in 0..rect.th {
            for col in 0..rect.tw {
                let glyph = match (row, col) {
                    (0, 0) => &box_tiles::TOP_LEFT,
                    (0, c) if c + 1 == rect.tw => &box_tiles::TOP_RIGHT,
                    (r, 0) if r + 1 == rect.th => &box_tiles::BOTTOM_LEFT,
                    (r, c) if r + 1 == rect.th && c + 1 == rect.tw => &box_tiles::BOTTOM_RIGHT,
                    (0, _) => &box_tiles::HORIZONTAL,
                    (r, _) if r + 1 == rect.th => &box_tiles::HORIZONTAL,
                    (_, 0) => &box_tiles::VERTICAL_LEFT,
                    (_, c) if c + 1 == rect.tw => &box_tiles::VERTICAL_LEFT,
                    _ => &[0; 8],
                };
                dotzuki_renderer::embedded_font::draw_glyph(
                    glyph,
                    (rect.tx + col) * 8,
                    (rect.ty + row) * 8,
                    ink,
                    Rgba::WHITE,
                    fb,
                );
            }
        }
    }

    #[test]
    fn batched_original_textbox_matches_tile_renderer_at_every_pixel() {
        assert_eq!(box_tiles::HORIZONTAL, [0, 0, 255, 0, 255, 255, 0, 0]);
        assert_eq!(box_tiles::VERTICAL_LEFT, [40; 8]);
        let sizes = [
            (0, 0),
            (1, 6),
            (2, 1),
            (2, 2),
            (3, 2),
            (2, 3),
            (3, 3),
            (12, 6),
            (20, 6),
            (20, 18),
            (23, 21),
        ];
        let origins = [(0, 0), (1, 1), (8, 12), (19, 17), (20, 18)];
        let inks = [
            Rgba::BLACK,
            Rgba::INK_DARK_GRAY,
            Rgba::WHITE,
            Rgba::rgb(17, 119, 201),
        ];
        for (width, height) in [(160, 144), (17, 13)] {
            for (tw, th) in sizes {
                for (tx, ty) in origins {
                    for ink in inks {
                        let rect = TileRect::new(tx, ty, tw, th);
                        let mut expected = FrameBuffer::new(
                            RenderConfig::new(width, height),
                            Rgba::INK_LIGHT_GRAY,
                        );
                        let mut actual = expected.clone();
                        original_tile_box(&mut expected, rect, ink);
                        FrameBufferPainter::new(&mut actual).draw_text_box(rect, ink);
                        for y in 0..height {
                            for x in 0..width {
                                assert_eq!(
                                    actual.get_pixel(x, y),
                                    expected.get_pixel(x, y),
                                    "{width}x{height}, {rect:?}, {ink:?}, pixel({x},{y})"
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}
