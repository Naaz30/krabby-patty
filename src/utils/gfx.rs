use embedded_graphics::{
    draw_target::DrawTarget,
    geometry::{OriginDimensions, Size},
    pixelcolor::BinaryColor,
    Pixel,
};

/// How the page is turned before it is stored. The screen itself is wider
/// than it is tall; turning lets you hold the reader upright (portrait).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rotate {
    /// Keep it as the screen is wired: wide (landscape).
    None,
    /// Portrait, device turned 90 degrees clockwise (the screen's left edge is the top).
    Cw90,
    /// Portrait, device turned 90 degrees the other way (the screen's right edge is the top).
    Cw270,
}

pub struct Framebuffer {
    /// Size of the real screen picture (what is sent to the chip).
    width: u32,
    height: u32,
    bytes_per_row: usize,
    rotate: Rotate,
    data: Vec<u8>,
}

impl Framebuffer {
    /// A new, all-white picture. `width` and `height` are the REAL screen size
    /// (1440 x 1072) and `width` should be a multiple of 8. With a rotation,
    /// the page you draw on is the other way round (1072 wide, 1440 tall).
    pub fn new(width: u32, height: u32, rotate: Rotate) -> Self {
        let bytes_per_row = (width as usize + 7) / 8;
        Self { width, height, bytes_per_row, rotate, data: vec![0xFF; bytes_per_row * height as usize] }
    }

    /// The size you draw on (turned sideways when rotated).
    pub fn page_size(&self) -> (u32, u32) {
        match self.rotate {
            Rotate::None => (self.width, self.height),
            _ => (self.height, self.width),
        }
    }

    /// Turns a position on the page into a position on the real screen.
    /// Returns None if it is off the page.
    fn to_screen(&self, x: i32, y: i32) -> Option<(u32, u32)> {
        let (pw, ph) = self.page_size();
        if x < 0 || y < 0 || x as u32 >= pw || y as u32 >= ph {
            return None;
        }
        let (x, y) = (x as u32, y as u32);
        Some(match self.rotate {
            Rotate::None => (x, y),
            Rotate::Cw90 => (y, self.height - 1 - x),
            Rotate::Cw270 => (self.width - 1 - y, x),
        })
    }

    /// Wipes the picture to white.
    pub fn clear_white(&mut self) {
        self.data.fill(0xFF);
    }

    /// The raw bytes, ready to send to the screen chip.
    pub fn bytes(&self) -> &[u8] {
        &self.data
    }

    /// Width of the page you draw on.
    pub fn width(&self) -> u32 {
        self.page_size().0
    }

    /// Height of the page you draw on.
    pub fn height(&self) -> u32 {
        self.page_size().1
    }

    /// True if the pixel (page position) is black (used by the tests and the preview).
    pub fn is_black(&self, x: u32, y: u32) -> bool {
        let (sx, sy) = self.to_screen(x as i32, y as i32).expect("pixel off the page");
        let byte = self.data[sy as usize * self.bytes_per_row + (sx / 8) as usize];
        byte & (0x80 >> (sx % 8)) == 0
    }
}

impl OriginDimensions for Framebuffer {
    fn size(&self) -> Size {
        let (w, h) = self.page_size();
        Size::new(w, h)
    }
}

impl DrawTarget for Framebuffer {
    /// `BinaryColor::On` means "ink" (black), `Off` means "paper" (white).
    type Color = BinaryColor;
    type Error = core::convert::Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(p, color) in pixels {
            // Anything drawn off the edge of the page is ignored.
            let Some((sx, sy)) = self.to_screen(p.x, p.y) else { continue };
            let i = sy as usize * self.bytes_per_row + (sx / 8) as usize;
            let mask = 0x80u8 >> (sx % 8);
            match color {
                BinaryColor::On => self.data[i] &= !mask, // black
                BinaryColor::Off => self.data[i] |= mask, // white
            }
        }
        Ok(())
    }
}