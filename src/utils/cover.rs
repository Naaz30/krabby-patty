use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// Thumbnail size in pixels. Width must be a multiple of 8.
pub const THUMB_W: usize = 200;
pub const THUMB_H: usize = 300;
/// One bit per pixel, 1 = white, 0 = black (same layout as the screen picture).
pub const THUMB_BYTES: usize = THUMB_W / 8 * THUMB_H;

/// The text files inside an EPUB (container.xml, the .opf) are small.
/// Anything bigger than this is not a normal book, so we give up.
const MAX_XML_BYTES: u64 = 512 * 1024;

/// What `prepare` did for one book.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prepared {
    /// A thumbnail was already saved from an earlier start.
    AlreadyDone,
    /// We just made a thumbnail.
    Made,
    /// No usable cover: the home page will draw a plain box with the title.
    Placeholder,
}

/// A short fixed name for the saved thumbnail, made from the book's file name
/// and size. Short 8-character names work on any SD card format, and if you
/// replace a book with a different file the name changes, so the old
/// thumbnail is not reused by mistake.
fn cache_file(books_dir: &Path, cache_dir: &Path, name: &str) -> PathBuf {
    let size = fs::metadata(books_dir.join(name)).map(|m| m.len()).unwrap_or(0);
    let mut h: u32 = 0x811C_9DC5; // FNV-1a hash
    for b in name.bytes().chain(size.to_le_bytes()) {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    cache_dir.join(format!("{:08x}.thb", h))
}

/// A saved file is: 1 byte (0 = placeholder, 1 = thumbnail) and, for 1, the
/// thumbnail bytes. A file of any other length is a half-written leftover.
fn read_cache(path: &Path) -> Option<Option<Vec<u8>>> {
    let data = fs::read(path).ok()?;
    match data.as_slice() {
        [0] => Some(None),
        [1, rest @ ..] if rest.len() == THUMB_BYTES => Some(Some(rest.to_vec())),
        _ => None,
    }
}

fn write_cache(path: &Path, thumb: Option<&[u8]>) -> io::Result<()> {
    // The SD card's file system can append to an old file instead of replacing it.
    let _ = fs::remove_file(path);
    let mut f = fs::File::create(path)?;
    match thumb {
        Some(t) => {
            f.write_all(&[1])?;
            f.write_all(t)?;
        }
        None => f.write_all(&[0])?,
    }
    Ok(())
}

/// Deletes the saved thumbnail of one book. Call this BEFORE deleting the book
/// itself (the saved name is made from the book's name and size).
pub fn delete_thumb(books_dir: &Path, cache_dir: &Path, name: &str) {
    let _ = fs::remove_file(cache_file(books_dir, cache_dir, name));
}

/// Loads the saved thumbnail for one book. `None` means "draw a placeholder"
/// (no cover, or not prepared yet).
pub fn load_thumb(books_dir: &Path, cache_dir: &Path, name: &str) -> Option<Vec<u8>> {
    read_cache(&cache_file(books_dir, cache_dir, name)).flatten()
}

/// Makes sure every book has a saved thumbnail (or a saved "no cover" note).
/// `budget` is how many bytes of memory we may use for decoding one picture.
/// Returns (made, placeholders, already_done).
pub fn prepare_all(
    books_dir: &Path,
    cache_dir: &Path,
    names: &[String],
    budget: usize,
) -> (usize, usize, usize) {
    let _ = fs::create_dir_all(cache_dir);
    let (mut made, mut placeholder, mut done) = (0, 0, 0);
    for name in names {
        match prepare(books_dir, cache_dir, name, budget) {
            Prepared::Made => made += 1,
            Prepared::Placeholder => placeholder += 1,
            Prepared::AlreadyDone => done += 1,
        }
    }
    (made, placeholder, done)
}

/// Makes the thumbnail for one book if it does not have one yet.
pub fn prepare(books_dir: &Path, cache_dir: &Path, name: &str, budget: usize) -> Prepared {
    let cache = cache_file(books_dir, cache_dir, name);
    if read_cache(&cache).is_some() {
        return Prepared::AlreadyDone;
    }
    let result = if name.to_ascii_lowercase().ends_with(".epub") {
        make_thumb(&books_dir.join(name), budget)
    } else {
        Err("not an epub")
    };
    match result {
        Ok(t) => {
            let _ = write_cache(&cache, Some(&t));
            Prepared::Made
        }
        Err(why) => {
            log::info!("no cover for {name}: {why}");
            let _ = write_cache(&cache, None);
            Prepared::Placeholder
        }
    }
}

type Why = &'static str;

/// Opens the EPUB, finds the cover picture, and turns it into a thumbnail.
pub fn make_thumb(epub: &Path, budget: usize) -> Result<Vec<u8>, Why> {
    let file = fs::File::open(epub).map_err(|_| "cannot open book")?;
    let mut zip = zip::ZipArchive::new(io::BufReader::new(file)).map_err(|_| "not a zip")?;

    let cover_path = find_cover_path(&mut zip)?;
    let lower = cover_path.to_ascii_lowercase();

    let gray = if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        // First look at the file header: progressive JPEGs need far too much memory.
        match jpeg_kind(zip.by_name(&cover_path).map_err(|_| "cover missing")?) {
            JpegKind::Baseline => {}
            JpegKind::Progressive => return Err("progressive jpeg"),
            JpegKind::Other => return Err("unsupported jpeg"),
        }
        jpeg_to_gray(zip.by_name(&cover_path).map_err(|_| "cover missing")?, budget)?
    } else if lower.ends_with(".png") {
        png_to_gray(zip.by_name(&cover_path).map_err(|_| "cover missing")?)?
    } else {
        return Err("cover is not a jpeg or png");
    };
    Ok(dither(&gray))
}

/// Reads the small text file `name` from the zip.
fn read_text<R: Read + io::Seek>(zip: &mut zip::ZipArchive<R>, name: &str) -> Result<String, Why> {
    let f = zip.by_name(name).map_err(|_| "file missing in epub")?;
    let mut s = String::new();
    f.take(MAX_XML_BYTES).read_to_string(&mut s).map_err(|_| "unreadable text")?;
    Ok(s)
}

/// The EPUB says where its package file (.opf) is, and the .opf says which
/// picture is the cover. Returns the cover's path inside the zip.
fn find_cover_path<R: Read + io::Seek>(zip: &mut zip::ZipArchive<R>) -> Result<String, Why> {
    let container = read_text(zip, "META-INF/container.xml")?;
    let opf_path = tags(&container, "rootfile")
        .into_iter()
        .find_map(|t| attr(t, "full-path"))
        .ok_or("no opf listed")?;
    let opf = read_text(zip, &percent_decode(&opf_path))?;

    // Every <item .../> in the manifest: (id, href, media-type, properties)
    let items: Vec<(String, String, String, String)> = tags(&opf, "item")
        .into_iter()
        .map(|t| {
            (
                attr(t, "id").unwrap_or_default(),
                attr(t, "href").unwrap_or_default(),
                attr(t, "media-type").unwrap_or_default(),
                attr(t, "properties").unwrap_or_default(),
            )
        })
        .collect();

    // Way 1 (EPUB 3): an item marked "cover-image".
    let mut chosen = items.iter().find(|i| i.3.split_whitespace().any(|p| p == "cover-image"));

    // Way 2 (EPUB 2): <meta name="cover" content="the-item-id"/>
    if chosen.is_none() {
        let cover_id = tags(&opf, "meta")
            .into_iter()
            .find(|t| attr(t, "name").as_deref() == Some("cover"))
            .and_then(|t| attr(t, "content"));
        if let Some(id) = cover_id {
            chosen = items.iter().find(|i| i.0 == id);
        }
    }

    // Way 3 (guess): an image whose id or file name says "cover".
    if chosen.is_none() {
        chosen = items.iter().find(|i| {
            i.2.starts_with("image/")
                && (i.0.to_ascii_lowercase().contains("cover") || i.1.to_ascii_lowercase().contains("cover"))
        });
    }

    let href = &chosen.ok_or("no cover listed")?.1;
    let dir = match opf_path.rfind('/') {
        Some(i) => &opf_path[..i],
        None => "",
    };
    Ok(join_path(dir, &percent_decode(href)))
}

/// All the tags of one kind, e.g. every `<item ...>` (just the text inside the brackets).
fn tags<'a>(xml: &'a str, name: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let open = format!("<{}", name);
    let mut rest = xml;
    while let Some(i) = rest.find(&open) {
        let after = &rest[i + open.len()..];
        // make sure it is exactly this tag name (not <itemref> when looking for <item>)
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

/// Value of an attribute like `href="cover.jpg"` (single or double quotes).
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

/// "My%20Cover.jpg" -> "My Cover.jpg"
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

/// A grey picture: one byte per pixel, 0 = black, 255 = white.
struct Gray {
    w: usize,
    h: usize,
    px: Vec<u8>,
}

/// The size the cover will have inside the thumbnail box, keeping its shape.
fn fit(w: usize, h: usize) -> (usize, usize) {
    let (w, h) = (w.max(1), h.max(1));
    if w * THUMB_H > h * THUMB_W {
        (THUMB_W, (h * THUMB_W / w).max(1)) // wider than the box: fill the width
    } else {
        ((w * THUMB_H / h).max(1), THUMB_H) // taller: fill the height
    }
}

/// What kind of JPEG a file is.
#[derive(Debug, PartialEq, Eq)]
enum JpegKind {
    /// Stored top to bottom: easy on memory.
    Baseline,
    /// Stored in several passes over the whole picture: too big for us.
    Progressive,
    /// Something else we do not handle.
    Other,
}

/// Reads just the JPEG's headers (not the picture) to see which kind it is.
fn jpeg_kind<R: Read>(mut r: R) -> JpegKind {
    let mut two = [0u8; 2];
    if r.read_exact(&mut two).is_err() || two != [0xFF, 0xD8] {
        return JpegKind::Other;
    }
    loop {
        // find the next marker: 0xFF followed by a code
        let mut b = [0u8; 1];
        loop {
            if r.read_exact(&mut b).is_err() {
                return JpegKind::Other;
            }
            if b[0] == 0xFF {
                break;
            }
        }
        let mut code = 0xFF;
        while code == 0xFF {
            if r.read_exact(&mut b).is_err() {
                return JpegKind::Other;
            }
            code = b[0];
        }
        match code {
            0xC0 | 0xC1 => return JpegKind::Baseline,
            0xC2 => return JpegKind::Progressive,
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return JpegKind::Other,
            0x00 | 0x01 | 0xD0..=0xD8 => {} // markers without a length
            0xDA | 0xD9 => return JpegKind::Other, // the picture data started before any frame header
            _ => {
                let mut len = [0u8; 2];
                if r.read_exact(&mut len).is_err() {
                    return JpegKind::Other;
                }
                let skip = u16::from_be_bytes(len).saturating_sub(2) as u64;
                if io::copy(&mut r.by_ref().take(skip), &mut io::sink()).unwrap_or(0) != skip {
                    return JpegKind::Other;
                }
            }
        }
    }
}

/// Decodes a baseline JPEG at 1/1, 1/2, 1/4 or 1/8 size (the decoder can do
/// this while reading, which saves a lot of memory), then shrinks it to fit.
fn jpeg_to_gray<R: Read>(r: R, budget: usize) -> Result<Gray, Why> {
    let mut dec = jpeg_decoder::Decoder::new(r);
    dec.read_info().map_err(|_| "bad jpeg")?;
    let info = dec.info().ok_or("bad jpeg")?;
    let (w, h) = (info.width as usize, info.height as usize);
    let bytes_per_px = match info.pixel_format {
        jpeg_decoder::PixelFormat::L8 => 1,
        jpeg_decoder::PixelFormat::L16 => 2,
        jpeg_decoder::PixelFormat::RGB24 => 3,
        jpeg_decoder::PixelFormat::CMYK32 => return Err("cmyk jpeg"),
    };

    // The cover will be drawn at this size, so decoding larger than this is wasted.
    let (tw, th) = fit(w, h);
    // Pick the biggest shrink (1, 2, 4 or 8) that still leaves enough pixels.
    let mut denom = 1;
    for d in [2usize, 4, 8] {
        if w / d >= tw && h / d >= th {
            denom = d;
        }
    }
    // Too big for our memory? Shrink more, even if the thumbnail gets blurrier.
    let mut too_big = true;
    for d in [denom, 2, 4, 8] {
        if d < denom {
            continue;
        }
        if (w / d + 1) * (h / d + 1) * bytes_per_px <= budget {
            denom = d;
            too_big = false;
            break;
        }
    }
    if too_big {
        return Err("cover too big for memory");
    }

    if denom > 1 {
        dec.scale((w / denom) as u16, (h / denom) as u16).map_err(|_| "bad jpeg")?;
    }
    let pixels = dec.decode().map_err(|_| "bad jpeg")?;
    let out = dec.info().ok_or("bad jpeg")?;
    let (sw, sh) = (out.width as usize, out.height as usize);

    let gray: Vec<u8> = match out.pixel_format {
        jpeg_decoder::PixelFormat::L8 => pixels,
        jpeg_decoder::PixelFormat::L16 => pixels.chunks_exact(2).map(|p| p[0]).collect(),
        jpeg_decoder::PixelFormat::RGB24 => pixels
            .chunks_exact(3)
            .map(|p| ((77 * p[0] as u32 + 150 * p[1] as u32 + 29 * p[2] as u32) >> 8) as u8)
            .collect(),
        _ => return Err("cmyk jpeg"),
    };
    if gray.len() < sw * sh {
        return Err("bad jpeg");
    }
    Ok(shrink(&gray, sw, sh))
}

/// Shrinks (or stretches) a grey picture to fit the thumbnail box.
/// Each new pixel is the average of the old pixels it covers.
fn shrink(src: &[u8], sw: usize, sh: usize) -> Gray {
    let (tw, th) = fit(sw, sh);
    let mut px = vec![255u8; tw * th];
    for dy in 0..th {
        let y0 = dy * sh / th;
        let y1 = ((dy + 1) * sh / th).max(y0 + 1).min(sh);
        for dx in 0..tw {
            let x0 = dx * sw / tw;
            let x1 = ((dx + 1) * sw / tw).max(x0 + 1).min(sw);
            let mut sum = 0u32;
            for y in y0..y1 {
                for x in x0..x1 {
                    sum += src[y * sw + x] as u32;
                }
            }
            px[dy * tw + dx] = (sum / ((y1 - y0) * (x1 - x0)) as u32) as u8;
        }
    }
    Gray { w: tw, h: th, px }
}

/// Reads a PNG one row at a time and shrinks as it goes, so even a huge PNG
/// only needs a little memory. (PNGs stored in interlaced passes are skipped.)
fn png_to_gray<R: Read>(r: R) -> Result<Gray, Why> {
    let mut dec = png::Decoder::new(r);
    dec.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = dec.read_info().map_err(|_| "bad png")?;
    let info = reader.info();
    if info.interlaced {
        return Err("interlaced png");
    }
    let (sw, sh) = (info.width as usize, info.height as usize);
    if sw == 0 || sh == 0 {
        return Err("bad png");
    }
    let (color, _) = reader.output_color_type();
    let channels = color.samples();
    let (tw, th) = fit(sw, sh);

    let mut px = vec![255u8; tw * th];
    let mut sum = vec![0u32; tw];
    let mut cnt = vec![0u32; tw];
    let mut current = 0usize; // which new row we are collecting

    let flush = |row: usize, sum: &mut Vec<u32>, cnt: &mut Vec<u32>, px: &mut Vec<u8>| {
        for dx in 0..tw {
            if cnt[dx] > 0 {
                px[row * tw + dx] = (sum[dx] / cnt[dx]) as u8;
            }
            sum[dx] = 0;
            cnt[dx] = 0;
        }
    };

    let mut y = 0usize;
    while let Some(row) = reader.next_row().map_err(|_| "bad png")? {
        let data = row.data();
        let dy = y * th / sh;
        if dy != current {
            flush(current, &mut sum, &mut cnt, &mut px);
            current = dy;
        }
        for x in 0..sw {
            let p = &data[x * channels..x * channels + channels];
            // grey value, with see-through pixels shown on white paper
            let (g, a) = match color {
                png::ColorType::Grayscale => (p[0] as u32, 255u32),
                png::ColorType::GrayscaleAlpha => (p[0] as u32, p[1] as u32),
                png::ColorType::Rgb => ((77 * p[0] as u32 + 150 * p[1] as u32 + 29 * p[2] as u32) >> 8, 255),
                png::ColorType::Rgba => ((77 * p[0] as u32 + 150 * p[1] as u32 + 29 * p[2] as u32) >> 8, p[3] as u32),
                png::ColorType::Indexed => return Err("indexed png"),
            };
            let g = (g * a + 255 * (255 - a)) / 255;
            let dx = x * tw / sw;
            sum[dx] += g;
            cnt[dx] += 1;
        }
        y += 1;
    }
    if y == 0 {
        return Err("bad png");
    }
    flush(current, &mut sum, &mut cnt, &mut px);
    Ok(Gray { w: tw, h: th, px })
}

/// Turns the grey picture into black and white dots (Floyd-Steinberg
/// dithering: each pixel's rounding error is passed on to its neighbours, so
/// greys look like fine dot patterns). The picture is centred in the box;
/// the rest stays white.
fn dither(g: &Gray) -> Vec<u8> {
    let mut out = vec![0xFFu8; THUMB_BYTES];
    let (ox, oy) = ((THUMB_W - g.w) / 2, (THUMB_H - g.h) / 2);
    let mut err_now = vec![0i32; g.w + 2];
    let mut err_next = vec![0i32; g.w + 2];
    for y in 0..g.h {
        for x in 0..g.w {
            let want = g.px[y * g.w + x] as i32 + err_now[x + 1] / 16;
            let (black, got) = if want < 128 { (true, 0) } else { (false, 255) };
            let e = want - got;
            err_now[x + 2] += e * 7;
            err_next[x] += e * 3;
            err_next[x + 1] += e * 5;
            err_next[x + 2] += e;
            if black {
                let (px, py) = (ox + x, oy + y);
                out[py * (THUMB_W / 8) + px / 8] &= !(0x80 >> (px % 8));
            }
        }
        std::mem::swap(&mut err_now, &mut err_next);
        err_next.iter_mut().for_each(|v| *v = 0);
    }
    out
}