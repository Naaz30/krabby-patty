use embedded_hal::delay::DelayNs;
use embedded_hal::digital::InputPin;
use embedded_hal::spi::{Operation, SpiDevice};


// settings for the display driver
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct It8951Config {
    pub miso: i8, // SPI MISO (IT8951 register / device-info reads)
    pub spi_hz: u32, // SPI clock in Hz
    pub vcom_mv: u16, // VCOM magnitude in mV (e.g. 2300 = -2.30 V); 0 = keep panel OTP
 
    // full refresh (GC16), clears screen and draws the new screen using 16 shades of grey. no left overs.
    pub full_mode: u8, 

    // partial refresh, changes black to white or white to black, only used two those shades, can result in left overs, but much faster
    pub fast_mode: u8, 
    
    // after these many fast_mode refreshes, do a full_mode to clear residue.
    pub ghost_clear_interval: u16,

    /// used only if CMD_DEV_INFO returns no buffer address
    pub img_buf_fallback_addr: u32,
}

impl It8951Config {
    /// The ready-made settings for Waveshare 6" screen wired
    /// to the ESP32-S3. Using one named set means the pin numbers and screen
    /// settings are written down once, not scattered around the code.
    pub const DIY_ESP32S3: Self = Self {
        miso: 13,                           // SCLK 12, MOSI 11, CS 10, RST 9, HRDY 8
        spi_hz: 10_000_000,                 // 10 MHz
        vcom_mv: 2860,                      // -2.86 V from the panel label
        full_mode: 2,                       // GC16 (clearing refresh)
        fast_mode: 1,                       // DU (2-level B/W)
        ghost_clear_interval: 8,            // GC16 clear every 8 partial refreshes
        img_buf_fallback_addr: 0x0012_36E0, // Waveshare address; prefer CMD_DEV_INFO
    };
}

impl Default for It8951Config {
    fn default() -> Self {
        Self::DIY_ESP32S3
    }
}


// Every message to the chip starts with a "label" saying what kind of
// message it is: a command, data going in, or data coming out.
const PRE_CMD: u16 = 0x6000; // "this is a command"
const PRE_WR: u16 = 0x0000; // "this is data for you"
const PRE_RD: u16 = 0x1000; // "send me data"

/// Most 16-bit words we ever read in one go (the device-info reply is 20).
const MAX_READ_WORDS: usize = 20;

const CMD_SYS_RUN: u16 = 0x0001; // command: wake the chip up
const CMD_SLEEP: u16 = 0x0003; // command: put the chip to sleep
const CMD_REG_RD: u16 = 0x0010; // command: read one of the chip's notes
const CMD_REG_WR: u16 = 0x0011; // command: write one of the chip's notes
const CMD_DEV_INFO: u16 = 0x0302; // command: tell me about yourself
const CMD_VCOM: u16 = 0x0039; // command: set the screen voltage
const REG_I80CPCR: u16 = 0x0004; // note inside the chip: "accept image data in big chunks"
const CMD_DPY_AREA: u16 = 0x0034; // refresh screen now command
const REG_LUTAFSR: u16 = 0x1224; // a note inside the chip: still drawing?
const CMD_LD_IMG_AREA: u16 = 0x0021; // command: "a picture for this rectangle is coming"
const CMD_LD_IMG_END: u16 = 0x0022; // command: "that was the whole picture"
const REG_LISAR_LO: u16 = 0x0208; // note: where in the chip's memory pictures go (low half)
const REG_LISAR_HI: u16 = 0x020A; // note: same address (high half)
/// Picture format word: big-endian bytes, 4 bits per pixel, no rotation.
const IMG_FORMAT_4BPP: u16 = 0x0120;

/// How long to wait for HRDY to go high before giving up.
const READY_TIMEOUT_MS: u32 = 3000;
/// Poll interval while waiting for HRDY.
const READY_POLL_US: u32 = 100;

/// The things that can go wrong, so the caller can tell them apart:
/// a problem sending data, a problem reading a pin, or waiting too long.
#[derive(Debug)]
pub enum Error<SpiE, PinE> {
    Spi(SpiE),
    Pin(PinE),
    /// HRDY stayed low for `READY_TIMEOUT_MS`.
    Timeout,
    /// The chip's reply about its own size made no sense (0 or 65535 usually
    /// means it did not answer at all.
    BadDeviceInfo { width: u16, height: u16 },
}

/// What the chip tells us about itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Screen width in pixels (panel should say 1448).
    pub panel_w: u16,
    /// Screen height in pixels (panel should say 1072).
    pub panel_h: u16,
    /// Where in the chip's memory the picture goes.
    pub img_buf_addr: u32,
}

// ---------------------------------------------------------------------------
// The driver
// ---------------------------------------------------------------------------

pub struct It8951Driver<SPI, BUSY, D> {
    spi: SPI,
    busy: BUSY,
    delay: D,
    cfg: It8951Config,
    img_addr: u32,
}

impl<SPI, BUSY, D> It8951Driver<SPI, BUSY, D>
where
    SPI: SpiDevice,
    BUSY: InputPin,
    D: DelayNs,
{
    /// Creates the driver. You hand it the data connection, the ready wire,
    /// a delay timer and the settings, and it keeps them for later.
    pub fn new(spi: SPI, busy: BUSY, delay: D, cfg: It8951Config) -> Self {
        let img_addr = cfg.img_buf_fallback_addr;
        Self { spi, busy, delay, cfg, img_addr }
    }

    /// Lets other code look at the settings without changing them.
    pub fn config(&self) -> &It8951Config {
        &self.cfg
    }

    /// Waits until the chip says it is ready for the next message.
    /// The chip ignores anything sent while it is busy, so we check first.
    /// If it never becomes ready (for example a loose wire), we stop after
    /// 3 seconds and report an error instead of hanging forever.
    ///
    /// The IT8951 holds HRDY low while it is busy and will ignore anything sent
    /// in that time, so every write polls this first.
    pub fn wait_ready(&mut self) -> Result<(), Error<SPI::Error, BUSY::Error>> {
        let mut waited_us: u32 = 0;
        loop {
            if self.busy.is_high().map_err(Error::Pin)? {
                return Ok(());
            }
            if waited_us >= READY_TIMEOUT_MS * 1000 {
                return Err(Error::Timeout);
            }
            self.delay.delay_us(READY_POLL_US);
            waited_us += READY_POLL_US;
        }
    }

    /// Sets the screen's contrast voltage (VCOM). Every panel has its own
    /// correct value, printed on its label.
    pub fn set_vcom(&mut self, mv: u16) -> Result<(), Error<SPI::Error, BUSY::Error>> {
        if mv == 0 {
            return Ok(()); // keep factory OTP VCOM
        }
        self.write_command(CMD_VCOM)?;
        self.write_data(0x0001)?; // 1 = set
        self.write_data(mv)?;
        Ok(())
    }

    /// Waits until the screen has finished changing the picture.
    /// Updating e-paper takes a moment, and the chip can accept new messages
    /// while the picture is still changing. This checks the chip's own
    /// "still drawing?" note, so we never start a new update on top of an
    /// unfinished one (which would smear the picture).
    pub fn wait_display_ready(&mut self) -> Result<(), Error<SPI::Error, BUSY::Error>> {
        let mut waited_us: u32 = 0;
        while self.read_reg(REG_LUTAFSR)? != 0 {
            if waited_us >= READY_TIMEOUT_MS * 1000 {
                return Err(Error::Timeout);
            }
            self.delay.delay_us(READY_POLL_US);
            waited_us += READY_POLL_US;
        }
        Ok(())
    }

    /// Tells the screen "show the picture you have stored now".
    /// Sending an image to the chip does not change the screen by itself;
    /// this is what makes it appear. You say which rectangle to refresh
    /// (x, y = top-left corner, w, h = size) and how (mode: slow or fast).
    pub fn display_area(&mut self, x: u16, y: u16, w: u16, h: u16, mode: u16)
    -> Result<(), Error<SPI::Error, BUSY::Error>>
    {
        self.write_command(CMD_DPY_AREA)?;
        self.write_data(x)?;
        self.write_data(y)?;
        self.write_data(w)?;
        self.write_data(h)?;
        self.write_data(mode)?;
        Ok(())
    }

    /// Starts up the chip. 
    /// ask the chip about itself, switch on its fast image loading, and send
    /// the screen voltage. Returns what the chip said about itself
    ///
    /// Call this after the reset pulse on the RST pin.
    pub fn init(&mut self) -> Result<DeviceInfo, Error<SPI::Error, BUSY::Error>> {
        self.wait_ready()?;
        self.write_command(CMD_SYS_RUN)?;
        let info = self.get_device_info()?;
        self.write_reg(REG_I80CPCR, 0x0001)?;
        self.set_vcom(self.cfg.vcom_mv)?;
        self.img_addr = info.img_buf_addr; // remember where pictures go
        Ok(info)
    }

    pub fn get_device_info(&mut self) -> Result<DeviceInfo, Error<SPI::Error, BUSY::Error>> {
        self.write_command(CMD_DEV_INFO)?;
        let mut info = [0u16; 20]; // width, height, address (2 words), then text we ignore
        self.read_words(&mut info)?;
        let (w, h) = (info[0], info[1]);
        if w == 0 || w > 2048 || h == 0 || h > 2048 {
            return Err(Error::BadDeviceInfo { width: w, height: h });
        }
        let mut addr = ((info[3] as u32) << 16) | info[2] as u32;
        if addr == 0 {
            addr = self.cfg.img_buf_fallback_addr;
        }
        Ok(DeviceInfo { panel_w: w, panel_h: h, img_buf_addr: addr })
    }

    /// Shows a black-and-white picture on the screen.
    ///
    /// `bits` is the picture with one bit per pixel (8 pixels per byte,
    /// leftmost pixel first, 1 = white, 0 = black), exactly what `Framebuffer`
    /// keeps. `w` must be a multiple of 8 and `bits` must hold w*h/8 bytes.
    ///
    /// The chip wants 4 bits per pixel, so each pixel is widened here
    /// (white -> 15, black -> 0). Then we send the picture to the chip's
    /// memory and finally tell it to refresh the screen with `mode`
    /// (2 = slow and clean, 1 = fast black/white).
    pub fn show_1bpp(&mut self, bits: &[u8], w: u16, h: u16, mode: u16)
    -> Result<(), Error<SPI::Error, BUSY::Error>>
    {
        let row_in = (w as usize) / 8;
        assert!(w % 8 == 0 && bits.len() >= row_in * h as usize, "picture size does not match");

        // Widen 1 bit -> 4 bits. Two pixels fit in one byte, first pixel in the high half.
        let mut wide: Vec<u8> = Vec::with_capacity(row_in * 4 * h as usize);
        for &b in &bits[..row_in * h as usize] {
            for pair in 0..4 {
                let first = if b & (0x80 >> (2 * pair)) != 0 { 0xF0 } else { 0x00 };
                let second = if b & (0x40 >> (2 * pair)) != 0 { 0x0F } else { 0x00 };
                wide.push(first | second);
            }
        }

        // 1. Tell the chip where in its memory the picture goes.
        self.write_reg(REG_LISAR_LO, (self.img_addr & 0xFFFF) as u16)?;
        self.write_reg(REG_LISAR_HI, (self.img_addr >> 16) as u16)?;

        // 2. Say "a picture is coming" and which rectangle it covers.
        self.write_command(CMD_LD_IMG_AREA)?;
        self.write_data(IMG_FORMAT_4BPP)?;
        self.write_data(0)?; // x
        self.write_data(0)?; // y
        self.write_data(w)?;
        self.write_data(h)?;

        // 3. Send the pixels. The "this is data" label goes first, then every
        //    row, all in one go
        self.wait_ready()?;
        let label = PRE_WR.to_be_bytes();
        let mut ops: Vec<Operation<'_, u8>> = Vec::with_capacity(1 + h as usize);
        ops.push(Operation::Write(&label));
        for row in wide.chunks(row_in * 4) {
            ops.push(Operation::Write(row));
        }
        self.spi.transaction(&mut ops).map_err(Error::Spi)?;
        drop(ops);

        // 4. Say "that was all", then make it appear and wait until done.
        self.write_command(CMD_LD_IMG_END)?;
        self.display_area(0, 0, w, h, mode)?;
        self.wait_display_ready()
    }

    /// Puts the display chip to sleep to save power.
    pub fn sleep(&mut self) -> Result<(), Error<SPI::Error, BUSY::Error>> {
        self.write_command(CMD_SLEEP)
    }

    /// Clears the whole screen to white. Mode 0 ("INIT") whitens the panel
    /// whatever picture is stored, so we do not need to send one.
    pub fn clear_screen(&mut self, w: u16, h: u16) -> Result<(), Error<SPI::Error, BUSY::Error>> {
        self.display_area(0, 0, w, h, 0)?;
        self.wait_display_ready()
    }

    /// Writes a value into one of the chip's internal notes (registers).
    fn write_reg(&mut self, reg: u16, value: u16) -> Result<(), Error<SPI::Error, BUSY::Error>> {
        self.write_command(CMD_REG_WR)?;
        self.write_data(reg)?;
        self.write_data(value)
    }

    /// Reads one of the chip's internal notes (registers).
    fn read_reg(&mut self, reg: u16) -> Result<u16, Error<SPI::Error, BUSY::Error>> {
        self.write_command(CMD_REG_RD)?;
        self.write_data(reg)?;
        self.read_data()
    }

    /// Reads one 16-bit answer from the chip.
    fn read_data(&mut self) -> Result<u16, Error<SPI::Error, BUSY::Error>> {
        let mut one = [0u16; 1];
        self.read_words(&mut one)?;
        Ok(one[0])
    }

    /// Reads several 16-bit answers in one go. Sends the "send me data" label,
    /// then the chip first sends one throw-away word (the chip needs a moment),
    /// and then the real words. All of it happens with the chip switched on
    /// once.
    fn read_words(&mut self, out: &mut [u16]) -> Result<(), Error<SPI::Error, BUSY::Error>> {
        self.wait_ready()?;
        let n = out.len().min(MAX_READ_WORDS);
        let len = 2 + 2 * n; // one throw-away word, then n real words
        let zeros = [0u8; 2 + 2 * MAX_READ_WORDS]; // we send zeros while reading
        let mut rx = [0u8; 2 + 2 * MAX_READ_WORDS];
        self.spi
            .transaction(&mut [
                Operation::Write(&PRE_RD.to_be_bytes()),
                Operation::Transfer(&mut rx[..len], &zeros[..len]),
            ])
            .map_err(Error::Spi)?;
        for i in 0..n {
            out[i] = u16::from_be_bytes([rx[2 + 2 * i], rx[3 + 2 * i]]);
        }
        Ok(())
    }

    /// Sends one command to the chip, such as "set voltage" or "refresh".
    /// Commands and plain data look the same on the wire, so each is sent
    /// with its own label; this one adds the "this is a command" label.
    fn write_command(&mut self, cmd: u16) -> Result<(), Error<SPI::Error, BUSY::Error>> {
        self.write_word(PRE_CMD, cmd)
    }

    /// Sends one piece of data that belongs to the command just sent
    /// (for example the voltage number). Adds the "this is data" label.
    fn write_data(&mut self, data: u16) -> Result<(), Error<SPI::Error, BUSY::Error>> {
        self.write_word(PRE_WR, data)
    }

    /// The one place where bytes actually go out to the chip. Every message
    /// is a label followed by a value, and both must go out in one go: if the
    /// chip heard the label alone, it would get confused. So we pack them into
    /// one 4-byte package and send it together. (The data connection
    /// automatically switches the chip on for the whole package.)
    ///
    /// One 32-bit frame: preamble word then value word, CS low for both.
    /// SpiDevice::write asserts CS for the whole 4-byte transfer.
    fn write_word(&mut self, preamble: u16, value: u16) -> Result<(), Error<SPI::Error, BUSY::Error>> {
        self.wait_ready()?;
        let mut buf = [0u8; 4];
        buf[0..2].copy_from_slice(&preamble.to_be_bytes()); // MSB first
        buf[2..4].copy_from_slice(&value.to_be_bytes());
        self.spi.write(&buf).map_err(Error::Spi)
    }
}