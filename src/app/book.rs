use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use embedded_graphics::{
    pixelcolor::BinaryColor,
    prelude::*,
    primitives::{PrimitiveStyle, Rectangle},
};

use crate::utils::gfx::Framebuffer;
use crate::utils::reader_font;

// --- Page layout (pixels). Held upright the page is 1072 wide and 1440 tall.
const PAGE_W: i32 = 1072;
const PAGE_H: i32 = 1440;
const MARGIN_X: i32 = 70; // empty space left and right of the text
const TOP_Y: i32 = 70; // empty space above the first line
const BOTTOM_H: i32 = 120; // space at the bottom for the progress bar
const LINE_H: i32 = 62; // line spacing (Crimson Text 48 px)
const PARA_GAP: i32 = 16; // extra space between paragraphs
/// Height available for text on one page.
const TEXT_H: i32 = PAGE_H - TOP_Y - BOTTOM_H;

/// Every this many page turns, do a slow clean refresh to wipe away ghosts.
const FULL_REFRESH_EVERY: u32 = 8;
/// A chapter file bigger than this is cut off (to protect memory).
const MAX_CHAPTER_BYTES: u64 = 2 * 1024 * 1024;
/// The .opf and container.xml files are small; refuse anything bigger.
const MAX_XML_BYTES: u64 = 512 * 1024;

type Why = &'static str;

/// One chapter of the book (an EPUB "spine" entry, or the whole .txt file).
struct Chapter {
    /// Path inside the zip (empty for .txt).
    path: String,
    /// How big it is. Used to turn "chapter 3, page 4" into a percentage.
    weight: u64,
}

/// Where the book's text comes from.
enum Source {
    Epub(zip::ZipArchive<io::BufReader<fs::File>>),
    Txt(PathBuf),
}

/// One line of text on a page: a slice of the chapter text, and where it goes.
struct Line {
    start: usize,
    end: usize,
    y: i32,
}

/// An open book, and the page we are on.
pub struct Reader {
    source: Source,
    chapters: Vec<Chapter>,
    total_weight: u64,
    /// Width of every character (index = character code), measured once.
    adv: [i32; 256],

    chapter: usize,
    /// The current chapter as plain text. Paragraphs are separated by '\\n'.
    text: String,
    /// Where each paragraph starts and ends in `text`.
    paras: Vec<(usize, usize)>,
    /// Where each page starts in `text`.
    pages: Vec<usize>,
    page: usize,

    progress_file: PathBuf,
    turns: u32,
}

impl Reader {
    /// Forgets where you stopped in a book (deletes its saved place).
    /// Call this BEFORE deleting the book itself (the saved name is made from
    /// the book's name and size).
    pub fn forget(books_dir: &Path, progress_dir: &Path, name: &str) {
        let path = books_dir.join(name);
        let _ = fs::remove_file(progress_dir.join(progress_name(&path, name)));
    }

    /// Opens a book and goes to the page you stopped at last time
    /// (or the start, if you never read it).
    ///
    /// `name` is the book's file name
    /// `progress_dir` is a folder on the SD card where the place you stopped
    /// is saved (it is created if it does not exist).
    pub fn open(books_dir: &Path, progress_dir: &Path, name: &str) -> Result<Reader, Why> {
        let path = books_dir.join(name);
        let lower = name.to_ascii_lowercase();

        let (source, chapters) = if lower.ends_with(".epub") {
            let file = fs::File::open(&path).map_err(|_| "cannot open book")?;
            let mut zip = zip::ZipArchive::new(io::BufReader::new(file)).map_err(|_| "not a zip")?;
            let chapters = epub_chapters(&mut zip)?;
            (Source::Epub(zip), chapters)
        } else if lower.ends_with(".txt") {
            let len = fs::metadata(&path).map_err(|_| "cannot open book")?.len();
            (Source::Txt(path.clone()), vec![Chapter { path: String::new(), weight: len.max(1) }])
        } else {
            return Err("unsupported book type");
        };
        if chapters.is_empty() {
            return Err("book has no readable chapters");
        }
        let total_weight = chapters.iter().map(|c| c.weight).sum::<u64>().max(1);

        let _ = fs::create_dir_all(progress_dir);
        let progress_file = progress_dir.join(progress_name(&path, name));

        let mut r = Reader {
            source,
            chapters,
            total_weight,
            adv: measure_characters(),
            chapter: 0,
            text: String::new(),
            paras: Vec::new(),
            pages: vec![0],
            page: 0,
            progress_file,
            turns: 0,
        };

        // Go back to where we stopped: (chapter, offset in that chapter's text).
        let (ch, off) = r.read_progress().unwrap_or((0, 0));
        let ch = ch.min(r.chapters.len() - 1);
        r.load_chapter(ch);
        r.page = r.pages.partition_point(|&s| s <= off).saturating_sub(1);
        if r.paras.is_empty() {
            // The saved chapter has no text (e.g. a cover page): find the next one that does.
            r.next_page();
        }
        Ok(r)
    }

    /// Goes to the next page. Returns false if this was already the last page.
    pub fn next_page(&mut self) -> bool {
        if self.page + 1 < self.pages.len() {
            self.page += 1;
        } else {
            let from = self.chapter;
            let mut c = from + 1;
            let mut found = false;
            while c < self.chapters.len() {
                self.load_chapter(c);
                if !self.paras.is_empty() {
                    self.page = 0;
                    found = true;
                    break;
                }
                c += 1;
            }
            if !found {
                // No more text: stay on the last page of the chapter we were in.
                self.load_chapter(from);
                self.page = self.pages.len() - 1;
                return false;
            }
        }
        self.turned();
        true
    }

    /// Goes to the previous page. Returns false if this was already the first page.
    pub fn prev_page(&mut self) -> bool {
        if self.page > 0 {
            self.page -= 1;
        } else {
            let from = self.chapter;
            let (from_page, mut c) = (self.page, from);
            let mut found = false;
            while c > 0 {
                c -= 1;
                self.load_chapter(c);
                if !self.paras.is_empty() {
                    self.page = self.pages.len() - 1;
                    found = true;
                    break;
                }
            }
            if !found {
                self.load_chapter(from);
                self.page = from_page;
                return false;
            }
        }
        self.turned();
        true
    }

    /// How far through the whole book the end of this page is (0 to 100).
    pub fn percent(&self) -> u32 {
        let before: u64 = self.chapters[..self.chapter].iter().map(|c| c.weight).sum();
        let len = self.text.len().max(1) as u64;
        let end = self.pages.get(self.page + 1).copied().unwrap_or(self.text.len()) as u64;
        let pos = before + self.chapters[self.chapter].weight * end / len;
        let last = self.chapter + 1 == self.chapters.len() && self.page + 1 == self.pages.len();
        if last {
            100
        } else {
            ((pos * 100 / self.total_weight) as u32).min(99)
        }
    }

    /// Where we are: (chapter number, start of this page in the chapter text).
    pub fn position(&self) -> (usize, usize) {
        (self.chapter, self.pages[self.page])
    }

    /// True every few page turns: the caller should then use the slow, clean
    /// screen refresh instead of the fast one.
    pub fn needs_full_refresh(&mut self) -> bool {
        if self.turns >= FULL_REFRESH_EVERY {
            self.turns = 0;
            true
        } else {
            false
        }
    }

    /// Draws the current page: the text, and at the bottom a progress bar and
    /// the percentage of the whole book that has been read.
    pub fn render(&self, fb: &mut Framebuffer) {
        fb.clear_white();
        let (lines, _) = self.layout(self.pages[self.page]);
        for l in &lines {
            reader_font::draw(fb, &self.text[l.start..l.end], MARGIN_X, TOP_Y + l.y);
        }

        // Progress bar: a thin track with a thicker filled part.
        let pct = self.percent();
        let bar_w = PAGE_W - 2 * MARGIN_X;
        let bar_y = PAGE_H - 80;
        Rectangle::new(Point::new(MARGIN_X, bar_y + 3), Size::new(bar_w as u32, 2))
            .into_styled(PrimitiveStyle::with_fill(BinaryColor::On))
            .draw(fb)
            .ok();
        let filled = (bar_w as u32 * pct / 100).max(1);
        Rectangle::new(Point::new(MARGIN_X, bar_y), Size::new(filled, 8))
            .into_styled(PrimitiveStyle::with_fill(BinaryColor::On))
            .draw(fb)
            .ok();
        let label = format!("{}%", pct);
        reader_font::draw(fb, &label, (PAGE_W - reader_font::text_width(&label)) / 2, PAGE_H - 62);
    }

    /// Called after every page change: count it and remember the place.
    fn turned(&mut self) {
        self.turns += 1;
        self.save_progress();
    }

    /// Loads a chapter's text and works out where every page starts.
    fn load_chapter(&mut self, idx: usize) {
        self.chapter = idx;
        self.text = self.read_chapter_text(idx);
        self.paras = paragraphs(&self.text);
        self.pages = self.paginate();
        self.page = 0;
    }

    fn read_chapter_text(&mut self, idx: usize) -> String {
        match &mut self.source {
            Source::Epub(zip) => {
                let path = &self.chapters[idx].path;
                let mut raw = Vec::new();
                match zip.by_name(path) {
                    Ok(f) => {
                        let _ = f.take(MAX_CHAPTER_BYTES).read_to_end(&mut raw);
                    }
                    Err(_) => return String::new(),
                }
                html_to_text(&String::from_utf8_lossy(&raw))
            }
            Source::Txt(path) => {
                let mut raw = Vec::new();
                if let Ok(f) = fs::File::open(path) {
                    let _ = f.take(MAX_CHAPTER_BYTES).read_to_end(&mut raw);
                }
                plain_to_text(&String::from_utf8_lossy(&raw))
            }
        }
    }

    /// The start of every page of the current chapter.
    fn paginate(&self) -> Vec<usize> {
        let Some(&(first, _)) = self.paras.first() else { return vec![0] };
        let mut pages = Vec::new();
        let mut start = first;
        loop {
            pages.push(start);
            match self.layout(start).1 {
                Some(next) if next > start => start = next,
                _ => break,
            }
        }
        pages
    }

    /// Fits text onto one page, starting at byte `from` of the chapter text.
    /// Returns the lines of that page, and where the next page starts
    /// (None if the chapter ends on this page).
    fn layout(&self, from: usize) -> (Vec<Line>, Option<usize>) {
        let max_w = PAGE_W - 2 * MARGIN_X;
        let mut lines: Vec<Line> = Vec::new();
        let mut y = 0;

        // Adds one line if it still fits on the page.
        let mut add = |lines: &mut Vec<Line>, start: usize, end: usize, new_para: bool| -> bool {
            let gap = if new_para && !lines.is_empty() { PARA_GAP } else { 0 };
            if y + gap + LINE_H > TEXT_H {
                return false;
            }
            y += gap;
            lines.push(Line { start, end, y });
            y += LINE_H;
            true
        };

        let first = self.paras.partition_point(|&(_, e)| e <= from);
        for &(ps, pe) in &self.paras[first..] {
            let mut new_para = from <= ps; // false when we resume in the middle of a paragraph
            let mut line_start = from.max(ps);
            let mut line_w = 0i32;
            let mut off = line_start;
            let space = self.adv[b' ' as usize];

            for word in self.text[line_start..pe].split(' ') {
                let wlen = word.len();
                if wlen == 0 {
                    off += 1;
                    continue;
                }
                let ww = self.width(word);
                if line_w == 0 {
                    line_w = ww;
                } else if line_w + space + ww <= max_w {
                    line_w += space + ww;
                } else {
                    // The word does not fit: finish the line before it.
                    if !add(&mut lines, line_start, off - 1, new_para) {
                        return (lines, Some(line_start));
                    }
                    new_para = false;
                    line_start = off;
                    line_w = ww;
                }
                if line_w > max_w {
                    // One word wider than a whole line: cut it into pieces.
                    let mut piece_start = line_start;
                    let mut w = 0;
                    for (i, ch) in self.text[line_start..off + wlen].char_indices() {
                        let a = self.adv[(ch as usize).min(255)];
                        if w + a > max_w && w > 0 {
                            if !add(&mut lines, piece_start, line_start + i, new_para) {
                                return (lines, Some(piece_start));
                            }
                            new_para = false;
                            piece_start = line_start + i;
                            w = 0;
                        }
                        w += a;
                    }
                    line_start = piece_start;
                    line_w = w;
                }
                off += wlen + 1;
            }
            if line_start < pe && !add(&mut lines, line_start, pe, new_para) {
                return (lines, Some(line_start));
            }
        }
        (lines, None)
    }

    /// How wide a piece of text is, in pixels.
    fn width(&self, s: &str) -> i32 {
        s.chars().map(|c| self.adv[(c as usize).min(255)]).sum()
    }

    fn save_progress(&self) {
        let (ch, off) = self.position();
        // The SD card's file system can append to an old file instead of replacing
        // it, so remove the old file first: it then only ever holds the latest place.
        let _ = fs::remove_file(&self.progress_file);
        if let Err(e) = fs::write(&self.progress_file, format!("{} {}\n", ch, off)) {
            log::warn!("could not save reading position: {e}");
        }
    }

    /// Reads the saved place. If the file has several lines, the LAST one counts.
    fn read_progress(&self) -> Option<(usize, usize)> {
        let s = fs::read_to_string(&self.progress_file).ok()?;
        let line = s.lines().rev().find(|l| !l.trim().is_empty())?;
        let mut it = line.split_whitespace();
        Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
    }
}

/// A short file name for the saved place, made from the book's name and size
/// (8 letters work on any SD card format; a different file gets a new name).
fn progress_name(path: &Path, name: &str) -> String {
    let size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mut h: u32 = 0x811C_9DC5; // FNV-1a hash
    for b in name.bytes().chain(size.to_le_bytes()) {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("{:08x}.pos", h)
}

/// Measures how wide each character is in the reading font, once.
fn measure_characters() -> [i32; 256] {
    let mut adv = [0i32; 256];
    for (code, slot) in adv.iter_mut().enumerate() {
        *slot = reader_font::advance(char::from_u32(code as u32).unwrap_or('?'));
    }
    // Control characters have no picture: give them the width of '?'.
    for code in 0..32 {
        adv[code] = adv[b'?' as usize];
    }
    adv
}

/// The start and end of every paragraph in the text.
fn paragraphs(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = 0;
    for line in text.split('\n') {
        if !line.is_empty() {
            out.push((start, start + line.len()));
        }
        start += line.len() + 1;
    }
    out
}


/// The font only has the first 256 characters, so fancy punctuation is
/// replaced with plain look-alikes and anything else unknown with '?'.
fn simple_char(c: char, out: &mut String) {
    match c {
        '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{2032}' => out.push('\''),
        '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{2033}' => out.push('"'),
        '\u{2010}'..='\u{2015}' | '\u{2212}' => out.push('-'),
        '\u{2026}' => out.push_str("..."),
        '\u{2022}' | '\u{00B7}' => out.push('*'),
        '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}' | '\u{00AD}' => {}
        '\u{00A0}' | '\u{2002}'..='\u{2009}' => out.push(' '),
        c if (c as u32) < 0x20 && c != '\n' => out.push(' '),
        c if (c as u32) <= 0xFF => out.push(c),
        _ => out.push('?'),
    }
}

/// Collects text: words separated by single spaces, paragraphs by '\\n'.
struct TextBuilder {
    out: String,
    need_space: bool,
}

impl TextBuilder {
    fn new() -> Self {
        Self { out: String::new(), need_space: false }
    }
    fn char(&mut self, c: char) {
        if c.is_whitespace() && c != '\u{00A0}' || c == '\u{00A0}' {
            self.need_space = true;
            return;
        }
        if self.need_space && !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push(' ');
        }
        self.need_space = false;
        simple_char(c, &mut self.out);
    }
    fn paragraph_break(&mut self) {
        self.need_space = false;
        if !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push('\n');
        }
    }
    fn finish(mut self) -> String {
        while self.out.ends_with('\n') || self.out.ends_with(' ') {
            self.out.pop();
        }
        self.out
    }
}

/// A .txt file: every line is a paragraph.
fn plain_to_text(s: &str) -> String {
    let mut b = TextBuilder::new();
    for line in s.lines() {
        for c in line.chars() {
            b.char(c);
        }
        b.paragraph_break();
    }
    b.finish()
}

/// A chapter file (XHTML): throw away the tags, keep the words, and start a
/// new paragraph at the end of every block (<p>, <div>, <h1>, <br>, ...).
fn html_to_text(html: &str) -> String {
    let mut b = TextBuilder::new();
    let mut skip: Option<String> = None; // inside <head>, <script> or <style>: the tag that ends it
    let mut rest = html;
    while !rest.is_empty() {
        match rest.find(|c| c == '<' || c == '&') {
            None => {
                if skip.is_none() {
                    rest.chars().for_each(|c| b.char(c));
                }
                break;
            }
            Some(i) => {
                if skip.is_none() {
                    rest[..i].chars().for_each(|c| b.char(c));
                }
                rest = &rest[i..];
            }
        }
        if rest.starts_with('&') {
            // an entity like &amp; or &#8217;
            match rest[1..].find(|c: char| c == ';' || c == '&' || c == '<' || c.is_whitespace()) {
                Some(e) if rest.as_bytes()[1 + e] == b';' && e <= 10 => {
                    if skip.is_none() {
                        match entity(&rest[1..1 + e]) {
                            Some(c) => b.char(c),
                            None => rest[..e + 2].chars().for_each(|c| b.char(c)),
                        }
                    }
                    rest = &rest[e + 2..];
                }
                _ => {
                    if skip.is_none() {
                        b.char('&');
                    }
                    rest = &rest[1..];
                }
            }
            continue;
        }
        // a tag
        if rest.starts_with("<!--") {
            rest = rest.find("-->").map_or("", |e| &rest[e + 3..]);
            continue;
        }
        let end = match rest.find('>') {
            Some(e) => e,
            None => break,
        };
        let tag = &rest[1..end];
        rest = &rest[end + 1..];
        let closing = tag.starts_with('/');
        let name: String = tag
            .trim_start_matches('/')
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == ':')
            .collect::<String>()
            .to_ascii_lowercase();
        let name = name.rsplit(':').next().unwrap_or("").to_string();
        if let Some(s) = &skip {
            if closing && *s == name {
                skip = None;
            }
            continue;
        }
        match name.as_str() {
            "head" | "script" | "style" if !closing && !tag.ends_with('/') => skip = Some(name),
            "p" | "div" | "br" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "li" | "tr" | "blockquote"
            | "section" | "article" | "hr" | "ul" | "ol" | "table" | "pre" | "dt" | "dd" | "figure"
            | "figcaption" | "title" | "body" => b.paragraph_break(),
            _ => {}
        }
    }
    b.finish()
}

/// &amp; -> '&', &#8217; -> a quote, and so on. None if we do not know it.
fn entity(name: &str) -> Option<char> {
    if let Some(num) = name.strip_prefix('#') {
        let code = match num.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => num.parse().ok()?,
        };
        return char::from_u32(code);
    }
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{00A0}',
        "ndash" => '\u{2013}',
        "mdash" => '\u{2014}',
        "hellip" => '\u{2026}',
        "lsquo" => '\u{2018}',
        "rsquo" => '\u{2019}',
        "ldquo" => '\u{201C}',
        "rdquo" => '\u{201D}',
        "copy" => '\u{00A9}',
        "eacute" => '\u{00E9}',
        "egrave" => '\u{00E8}',
        "agrave" => '\u{00E0}',
        "uuml" => '\u{00FC}',
        "ouml" => '\u{00F6}',
        "auml" => '\u{00E4}',
        _ => return None,
    })
}

/// The chapters of an EPUB, in reading order (the "spine" in the .opf file).
fn epub_chapters<R: Read + io::Seek>(zip: &mut zip::ZipArchive<R>) -> Result<Vec<Chapter>, Why> {
    let container = read_text(zip, "META-INF/container.xml")?;
    let opf_path = tags(&container, "rootfile")
        .into_iter()
        .find_map(|t| attr(t, "full-path"))
        .ok_or("no opf listed")?;
    let opf = read_text(zip, &percent_decode(&opf_path))?;
    let dir = opf_path.rfind('/').map_or("", |i| &opf_path[..i]);

    // manifest: id -> (href, media-type)
    let items: Vec<(String, String, String)> = tags(&opf, "item")
        .into_iter()
        .map(|t| {
            (
                attr(t, "id").unwrap_or_default(),
                attr(t, "href").unwrap_or_default(),
                attr(t, "media-type").unwrap_or_default(),
            )
        })
        .collect();

    let mut chapters = Vec::new();
    for t in tags(&opf, "itemref") {
        let Some(idref) = attr(t, "idref") else { continue };
        let Some((_, href, media)) = items.iter().find(|i| i.0 == idref) else { continue };
        if !(media.contains("html") || media.contains("xml")) {
            continue; // not a text page
        }
        let path = join_path(dir, &percent_decode(href));
        let weight = match zip.by_name(&path) {
            Ok(f) => f.size(),
            Err(_) => continue, // listed but missing from the zip
        };
        chapters.push(Chapter { path, weight: weight.max(1) });
    }
    Ok(chapters)
}

fn read_text<R: Read + io::Seek>(zip: &mut zip::ZipArchive<R>, name: &str) -> Result<String, Why> {
    let f = zip.by_name(name).map_err(|_| "file missing in epub")?;
    let mut raw = Vec::new();
    f.take(MAX_XML_BYTES).read_to_end(&mut raw).map_err(|_| "unreadable text")?;
    Ok(String::from_utf8_lossy(&raw).into_owned())
}

/// All the tags of one kind, e.g. every `<item ...>` (just the text inside the brackets).
fn tags<'a>(xml: &'a str, name: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let open = format!("<{}", name);
    let mut rest = xml;
    while let Some(i) = rest.find(&open) {
        let after = &rest[i + open.len()..];
        let ok = after.chars().next().map_or(false, |c| c.is_whitespace() || c == '/' || c == '>');
        match after.find('>') {
            Some(end) => {
                if ok {
                    out.push(&after[..end]);
                }
                rest = &after[end..];
            }
            None => break,
        }
    }
    out
}

/// Value of an attribute like `href="ch1.xhtml"` (single or double quotes).
fn attr(tag: &str, key: &str) -> Option<String> {
    let mut from = 0;
    while let Some(i) = tag[from..].find(key) {
        let start = from + i;
        let before_ok = start == 0 || tag[..start].ends_with(|c: char| c.is_whitespace());
        let rest = tag[start + key.len()..].trim_start();
        if before_ok && rest.starts_with('=') {
            let v = rest[1..].trim_start();
            let q = v.chars().next()?;
            if q == '"' || q == '\'' {
                let body = &v[1..];
                return body.find(q).map(|e| body[..e].to_string());
            }
        }
        from = start + key.len();
    }
    None
}

/// "My%20Chapter.xhtml" -> "My Chapter.xhtml"
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Joins a folder and a relative path, understanding "../" and "./".
fn join_path(dir: &str, rel: &str) -> String {
    let mut parts: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
    for p in rel.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}
