use embedded_graphics::{
    pixelcolor::BinaryColor,
    prelude::*,
    primitives::{Line, PrimitiveStyle, Rectangle},
};
use u8g2_fonts::{
    fonts,
    types::{FontColor, HorizontalAlignment, VerticalPosition},
    FontRenderer,
};

use crate::utils::cover::{THUMB_H, THUMB_W};
use crate::utils::gfx::Framebuffer;

// --- Page layout (pixels).
pub const PAGE_W: u32 = 1072;
pub const PAGE_H: u32 = 1440;

const MARGIN: i32 = 60; // empty space at the left and right edges
const HEADER_H: i32 = 130; // height of the top bar
const LIST_TOP: i32 = HEADER_H + 20; // where the first book starts
const ROW_H: i32 = 400; // height of one book
const FOOTER_H: i32 = 70; // the line of hints at the bottom
/// How many books fit on one page.
pub const BOOKS_PER_PAGE: usize = 3;

const THUMB_X: i32 = MARGIN + 24; // thumbnail's left edge
const TEXT_X: i32 = THUMB_X + THUMB_W as i32 + 30; // where the book name starts
const TITLE_CHARS_PER_LINE: usize = 31; // how many letters fit on one line of the name
const TITLE_MAX_LINES: usize = 5;
const TITLE_LINE_H: i32 = 46;
const BOX_CHARS_PER_LINE: usize = 12; // letters per line inside a placeholder box
const BOX_MAX_LINES: usize = 8;
const BOX_LINE_H: i32 = 32;

// Fonts: a big one for the title, a medium one for book names, a small one for hints.
const TITLE_FONT: FontRenderer = FontRenderer::new::<fonts::u8g2_font_logisoso50_tf>();
const ROW_FONT: FontRenderer = FontRenderer::new::<fonts::u8g2_font_logisoso32_tf>();
const HINT_FONT: FontRenderer = FontRenderer::new::<fonts::u8g2_font_logisoso24_tf>();

/// What should happen when the user presses "select" on the highlighted book.
/// The home page only reports it; you decide later what each one does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Nothing is selected, so nothing to do.
    None,
    /// A book in the list (the number is its place in the list you gave us).
    OpenBook(usize),
}

/// The state of one book's cover thumbnail.
enum Thumb {
    /// Not loaded yet (or freed to save memory).
    NotLoaded,
    /// The book has no usable cover: draw a plain box with the title.
    Placeholder,
    /// The black-and-white thumbnail (THUMB_W x THUMB_H, one bit per pixel).
    Ready(Vec<u8>),
}

/// Builds the home page from the list of book file names.
pub fn home(books: Vec<String>) -> Home {
    Home::new(books)
}

/// The home page and which book is highlighted.
pub struct Home {
    books: Vec<String>,
    thumbs: Vec<Thumb>,
    selected: usize,
}

impl Home {
    /// Makes the page. It starts on the first book.
    pub fn new(books: Vec<String>) -> Self {
        let thumbs = books.iter().map(|_| Thumb::NotLoaded).collect();
        Self { books, thumbs, selected: 0 }
    }

    /// Move the highlight up one book (stops at the first).
    pub fn up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    /// Move the highlight down one book (stops at the last).
    pub fn down(&mut self) {
        if self.selected + 1 < self.books.len() {
            self.selected += 1;
        }
    }

    /// What the highlighted book means. Call this when "select" is pressed.
    pub fn activate(&self) -> Action {
        if self.selected < self.books.len() {
            Action::OpenBook(self.selected)
        } else {
            Action::None
        }
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    /// The file name of book number `i`.
    pub fn book_name(&self, i: usize) -> Option<&str> {
        self.books.get(i).map(|s| s.as_str())
    }

    /// Which page we are on (the first page is 0).
    pub fn page(&self) -> usize {
        self.selected / BOOKS_PER_PAGE
    }

    /// How many pages there are.
    pub fn page_count(&self) -> usize {
        ((self.books.len() + BOOKS_PER_PAGE - 1) / BOOKS_PER_PAGE).max(1)
    }

    /// The books shown on the current page, e.g. 3..6.
    fn visible(&self) -> std::ops::Range<usize> {
        let first = self.page() * BOOKS_PER_PAGE;
        first..(first + BOOKS_PER_PAGE).min(self.books.len())
    }

    /// The books on this page whose thumbnail has not been loaded yet.
    /// Load each one and give it back with `set_thumb`.
    pub fn pending_thumbs(&self) -> Vec<usize> {
        self.visible().filter(|&i| matches!(self.thumbs[i], Thumb::NotLoaded)).collect()
    }

    /// Gives the page a thumbnail. `None` means "this book has no cover",
    /// so the page draws a placeholder box instead.
    pub fn set_thumb(&mut self, i: usize, thumb: Option<Vec<u8>>) {
        if i < self.thumbs.len() {
            self.thumbs[i] = match thumb {
                Some(t) if t.len() == THUMB_W / 8 * THUMB_H => Thumb::Ready(t),
                _ => Thumb::Placeholder,
            };
        }
    }

    /// Frees the thumbnails of books that are not on this page, so memory use
    /// stays at three thumbnails (about 22 KB) however many books there are.
    pub fn drop_hidden_thumbs(&mut self) {
        let vis = self.visible();
        for (i, t) in self.thumbs.iter_mut().enumerate() {
            if !vis.contains(&i) && matches!(t, Thumb::Ready(_)) {
                *t = Thumb::NotLoaded;
            }
        }
    }

    /// Draws the whole page into `fb` (white paper, black ink).
    pub fn render(&self, fb: &mut Framebuffer) {
        fb.clear_white();
        let w = PAGE_W as i32;
        let line = PrimitiveStyle::with_stroke(BinaryColor::On, 3);

        // ---- Top bar: the page title ----
        text(&TITLE_FONT, fb, "Library", Point::new(MARGIN, HEADER_H / 2), HorizontalAlignment::Left);
        Line::new(Point::new(MARGIN, HEADER_H), Point::new(w - MARGIN, HEADER_H))
            .into_styled(line)
            .draw(fb)
            .ok();

        // ---- The books on this page ----
        if self.books.is_empty() {
            text(
                &ROW_FONT,
                fb,
                "No books found on the SD card",
                Point::new(w / 2, PAGE_H as i32 / 2),
                HorizontalAlignment::Center,
            );
        }
        for (slot, i) in self.visible().enumerate() {
            let top = LIST_TOP + slot as i32 * ROW_H;
            let thumb_y = top + (ROW_H - THUMB_H as i32) / 2;

            // The highlighted book gets a thick frame around it.
            if i == self.selected {
                Rectangle::new(Point::new(MARGIN, top + 4), Size::new((w - 2 * MARGIN) as u32, ROW_H as u32 - 8))
                    .into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 6))
                    .draw(fb)
                    .ok();
            }

            let name = display_name(&self.books[i]);
            match &self.thumbs[i] {
                Thumb::Ready(bits) => draw_thumb(fb, bits, THUMB_X, thumb_y),
                // Not loaded (or no cover): a plain box with the title inside.
                _ => draw_placeholder(fb, &name, THUMB_X, thumb_y),
            }

            // The book's name, next to the picture, over up to five lines.
            let lines = wrap(&name, TITLE_CHARS_PER_LINE, TITLE_MAX_LINES);
            let block_h = lines.len() as i32 * TITLE_LINE_H;
            let mut y = top + ROW_H / 2 - block_h / 2 + TITLE_LINE_H / 2;
            for l in &lines {
                text(&ROW_FONT, fb, l, Point::new(TEXT_X, y), HorizontalAlignment::Left);
                y += TITLE_LINE_H;
            }
        }

        // ---- Footer: button hints and the page number ----
        let footer_y = PAGE_H as i32 - FOOTER_H / 2;
        text(&HINT_FONT, fb, "Up / Down: move     Select: open", Point::new(MARGIN, footer_y), HorizontalAlignment::Left);
        let pages = format!("Page {} / {}", self.page() + 1, self.page_count());
        text(&HINT_FONT, fb, &pages, Point::new(w - MARGIN, footer_y), HorizontalAlignment::Right);
    }
}

/// Copies a thumbnail onto the page with its top-left corner at (x0, y0).
fn draw_thumb(fb: &mut Framebuffer, bits: &[u8], x0: i32, y0: i32) {
    let row_bytes = THUMB_W / 8;
    let black = (0..THUMB_H).flat_map(move |y| (0..THUMB_W).map(move |x| (x, y))).filter_map(move |(x, y)| {
        let is_black = bits[y * row_bytes + x / 8] & (0x80 >> (x % 8)) == 0;
        is_black.then(|| Pixel(Point::new(x0 + x as i32, y0 + y as i32), BinaryColor::On))
    });
    fb.draw_iter(black).ok();
}

/// The stand-in for a missing cover: an empty box with the book's name inside.
fn draw_placeholder(fb: &mut Framebuffer, name: &str, x0: i32, y0: i32) {
    Rectangle::new(Point::new(x0, y0), Size::new(THUMB_W as u32, THUMB_H as u32))
        .into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 4))
        .draw(fb)
        .ok();
    let lines = wrap(name, BOX_CHARS_PER_LINE, BOX_MAX_LINES);
    let block_h = lines.len() as i32 * BOX_LINE_H;
    let mut y = y0 + THUMB_H as i32 / 2 - block_h / 2 + BOX_LINE_H / 2;
    for l in &lines {
        text(&HINT_FONT, fb, l, Point::new(x0 + THUMB_W as i32 / 2, y), HorizontalAlignment::Center);
        y += BOX_LINE_H;
    }
}

fn display_name(file: &str) -> String {
    file.rsplit_once('.').map(|(s, _)| s).unwrap_or(file).to_string()
}

/// Breaks `s` into lines of at most `width` letters, at spaces where possible
/// (very long words are cut). Keeps at most `max_lines`; if the text does not
/// fit, the last line ends with "...".
fn wrap(s: &str, width: usize, max_lines: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    for word in s.split_whitespace() {
        let mut word: Vec<char> = word.chars().collect();
        // cut words that are longer than a whole line
        while word.len() > width {
            if !cur.is_empty() {
                lines.push(std::mem::take(&mut cur));
            }
            lines.push(word.drain(..width).collect());
        }
        let word: String = word.into_iter().collect();
        if word.is_empty() {
            continue;
        }
        if cur.is_empty() {
            cur = word;
        } else if cur.chars().count() + 1 + word.chars().count() <= width {
            cur.push(' ');
            cur.push_str(&word);
        } else {
            lines.push(std::mem::replace(&mut cur, word));
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    if lines.len() > max_lines {
        lines.truncate(max_lines);
        let last = lines.last_mut().unwrap();
        let keep: String = last.chars().take(width.saturating_sub(3)).collect();
        *last = format!("{}...", keep.trim_end());
    }
    lines
}

/// Draws one line of text, vertically centred on `at`.
fn text(font: &FontRenderer, fb: &mut Framebuffer, s: &str, at: Point, align: HorizontalAlignment) {
    if s.is_empty() {
        return;
    }
    let _ = font.render_aligned(s, at, VerticalPosition::Center, align, FontColor::Transparent(BinaryColor::On), fb);
}
