use embedded_graphics::{pixelcolor::BinaryColor, prelude::*};

use super::reader_font_data::{ASCENT, BITMAPS, GLYPHS};
pub use super::reader_font_data::LINE_HEIGHT;

/// Looks up the picture for a character (anything we don't have becomes '?').
fn glyph(c: char) -> &'static (u8, u8, u8, i8, i8, u32) {
    let code = c as u32;
    let i = if (32..=255).contains(&code) { code - 32 } else { '?' as u32 - 32 };
    &GLYPHS[i as usize]
}

/// How many pixels wide a character is (including the space after it).
pub fn advance(c: char) -> i32 {
    glyph(c).2 as i32
}

/// How wide a whole piece of text is.
pub fn text_width(text: &str) -> i32 {
    text.chars().map(advance).sum()
}

/// Draws text with its top edge at `y` and its left edge at `x`.
pub fn draw<D: DrawTarget<Color = BinaryColor>>(target: &mut D, text: &str, x: i32, y: i32) {
    let baseline = y + ASCENT;
    let mut pen = x;
    for c in text.chars() {
        let &(w, h, adv, left, top, off) = glyph(c);
        let (w, h) = (w as i32, h as i32);
        let row_bytes = ((w + 7) / 8) as usize;
        let base = off as usize;
        let dots = (0..h).flat_map(move |row| {
            (0..w).filter_map(move |col| {
                let byte = BITMAPS[base + row as usize * row_bytes + (col / 8) as usize];
                if byte & (0x80 >> (col % 8)) != 0 {
                    Some(Pixel(
                        Point::new(pen + left as i32 + col, baseline - top as i32 + row),
                        BinaryColor::On,
                    ))
                } else {
                    None
                }
            })
        });
        let _ = target.draw_iter(dots);
        pen += adv as i32;
    }
}