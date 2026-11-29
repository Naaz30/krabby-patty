mod config;
mod driver;
mod storage;
mod app;
mod utils;

use std::num::NonZeroU32;
use std::path::Path;

use config::board::Board; //defines board wiring
use driver::it8951::{It8951Config, It8951Driver}; // waveshare display driver
use utils::cover;
use storage::sdmanager;
use app::book::Reader;
use app::home::{Home};
use embedded_hal::{delay::DelayNs, digital::InputPin, spi::SpiDevice};
use utils::gfx::{Framebuffer, Rotate};

use esp_idf_svc::fs::fatfs::Fatfs;
use esp_idf_svc::hal::{
    delay::{Delay, FreeRtos, TickType, BLOCK},
    gpio::{AnyIOPin, InterruptType, PinDriver, Pull},
    sd::{spi::SdSpiHostDriver, SdCardConfiguration, SdCardDriver},
    spi::{config::Config, Dma, SpiDeviceDriver, SpiDriver, SpiDriverConfig},
    task::notification::Notification,
    units::FromValueType, // gives 10_u32.MHz()
};
use esp_idf_svc::io::vfs::MountedFatfs;
use esp_idf_svc::sys;

const SCREEN_W: u16 = 1440;
const SCREEN_H: u16 = 1072;

/// The folder on the SD card where the books are.
const BOOKS_DIR: &str = "/sdcard";
/// Where the small cover pictures are saved (the name is short on purpose, for FAT).
const CACHE_DIR: &str = "/sdcard/THUMBS";
/// Where the "last page read" of each book is saved (short name, for FAT).
const PROGRESS_DIR: &str = "/sdcard/READ";

/// Draws the home page into the picture in memory, then sends it to the screen.
/// `mode` is how the screen refreshes: 2 = slow and clean, 1 = fast.
fn show_home<SPI, BUSY, D>(
    driver: &mut It8951Driver<SPI, BUSY, D>,
    home: &Home,
    fb: &mut Framebuffer,
    mode: u16,
) where
    SPI: SpiDevice,
    BUSY: InputPin,
    D: DelayNs,
{
    home.render(fb);
    if let Err(e) = driver.show_1bpp(fb.bytes(), SCREEN_W, SCREEN_H, mode) {
        log::error!("Could not draw the screen: {:?}", e);
    }
}

/// Draws the current page of the open book, then sends it to the screen.
fn show_reader<SPI, BUSY, D>(
    driver: &mut It8951Driver<SPI, BUSY, D>,
    reader: &Reader,
    fb: &mut Framebuffer,
    mode: u16,
) where
    SPI: SpiDevice,
    BUSY: InputPin,
    D: DelayNs,
{
    reader.render(fb);
    if let Err(e) = driver.show_1bpp(fb.bytes(), SCREEN_W, SCREEN_H, mode) {
        log::error!("Could not draw the screen: {:?}", e);
    }
}

/// Loads the cover thumbnails for the books on the current page (from the
/// saved files on the SD card) and frees the ones that are off screen.
fn load_page_thumbs(home: &mut Home) {
    home.drop_hidden_thumbs();
    for i in home.pending_thumbs() {
        let name = home.book_name(i).unwrap_or("").to_string();
        let thumb = cover::load_thumb(Path::new(BOOKS_DIR), Path::new(CACHE_DIR), &name);
        home.set_thumb(i, thumb); // None = no cover, the page draws a box instead
    }
}

/// Go to deep sleep and wake only when GPIO2 (power button) is pulled low.
fn sleep_until_power_click() -> ! {
    unsafe {
        sys::esp_sleep_enable_ext1_wakeup(
            1u64 << 2,
            sys::esp_sleep_ext1_wakeup_mode_t_ESP_EXT1_WAKEUP_ANY_LOW,
        );
        sys::esp_sleep_pd_config(
            sys::esp_sleep_pd_domain_t_ESP_PD_DOMAIN_RTC_PERIPH,
            sys::esp_sleep_pd_option_t_ESP_PD_OPTION_ON,
        );
        sys::rtc_gpio_pulldown_dis(2);
        sys::rtc_gpio_pullup_en(2);
        sys::esp_deep_sleep_start();
    }
}

fn dump_gpio(mask: u64) {
    unsafe {
        let out = sys::fdopen(1, c"w".as_ptr()); // 1 = the serial output
        if !out.is_null() {
            sys::gpio_dump_io_configuration(out, mask);
            sys::fflush(out);
        }
    }
}

fn main() {
    esp_idf_svc::sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();

    let cfg = It8951Config::default();
    let board = Board::take(); // the only place the chip's pins are taken

    // ---- Display ----
    // Reset the display chip: high 200 ms, low 10 ms, high 200 ms (GPIO9).
    let mut rst = PinDriver::output(board.display_rst).unwrap();
    rst.set_high().unwrap();
    FreeRtos::delay_ms(200);
    rst.set_low().unwrap();
    FreeRtos::delay_ms(10);
    rst.set_high().unwrap();
    FreeRtos::delay_ms(200);

    let bus = SpiDriver::new(
        board.display_spi,
        board.display_sclk,
        board.display_mosi,
        Some(board.display_miso),
        &SpiDriverConfig::new().dma(Dma::Auto(4096)),
    )
    .unwrap();
    let spi = SpiDeviceDriver::new(
        bus,
        Some(board.display_cs),
        &Config::new().baudrate(10_u32.MHz().into()),
    )
    .unwrap();
    // HRDY is driven by the display chip, so no pull-up or pull-down.
    let busy = PinDriver::input(board.display_busy, Pull::Floating).unwrap();

    let mut driver = It8951Driver::new(spi, busy, Delay::new_default(), cfg);

    // The first real test: does the chip answer? It should say 1448 x 1072.
    match driver.init() {
        Ok(info) => log::info!(
            "Display chip answered: {}x{}, image buffer at 0x{:08X}",
            info.panel_w,
            info.panel_h,
            info.img_buf_addr
        ),
        Err(e) => log::error!("Display init failed: {:?}", e),
    }


    dump_gpio(1 << 7);  

    
    // ---- SD card ----
    let sd_bus = SpiDriver::new(
        board.sd_spi,
        board.sd_sclk,
        board.sd_mosi,
        Some(board.sd_miso),
        &SpiDriverConfig::new().dma(Dma::Auto(4096)),
    )
    .unwrap();
    let sd_card = SdCardDriver::new_spi(
        SdSpiHostDriver::new(
            sd_bus,
            Some(board.sd_cs),
            AnyIOPin::none(),
            AnyIOPin::none(),
            AnyIOPin::none(),
            None,
        )
        .unwrap(),
        &SdCardConfiguration::new(),
    )
    .unwrap();
    // Keep `_mounted` alive: dropping it unmounts the card.
    let _mounted = MountedFatfs::mount(Fatfs::new_sdcard(0, sd_card).unwrap(), "/sdcard", 4).unwrap();

    // ---- Home page ----
    let books = match sdmanager::list_books() {
        Ok(books) => {
            log::info!("{} book(s) on the SD card", books.len());
            books
        }
        Err(e) => {
            log::error!("cannot read SD card: {e}");
            Vec::new()
        }
    };
   
    let budget = (unsafe { sys::heap_caps_get_largest_free_block(sys::MALLOC_CAP_8BIT) } / 3).min(1_000_000);
    log::info!("Preparing covers (memory budget {} bytes)", budget);
    let (made, placeholders, already) =
        cover::prepare_all(Path::new(BOOKS_DIR), Path::new(CACHE_DIR), &books, budget);
    log::info!("Covers: {made} new, {placeholders} without cover, {already} already done");

    let mut home = app::home::home(books);
    // Portrait: the page is drawn upright and turned sideways when stored.
    let mut fb = Framebuffer::new(SCREEN_W as u32, SCREEN_H as u32, Rotate::Cw90);
    load_page_thumbs(&mut home);
    show_home(&mut driver, &home, &mut fb, cfg.full_mode as u16); // first draw: slow and clean

    // ---- Buttons ----
    // Pressed = low (wired to GND), so turn on the internal pull-ups.
    let mut power_btn = PinDriver::input(board.btn_power, Pull::Up).unwrap(); // GPIO2: select / long press = sleep
    let mut down_btn = PinDriver::input(board.btn_page, Pull::Up).unwrap(); // GPIO1: move down
    let mut up_btn = PinDriver::input(board.btn_menu, Pull::Up).unwrap(); // GPIO3: move up

    let notification = Notification::new();
    // Each button leaves a different "note" (1, 2 or 4) so we know who woke us.
    unsafe {
        let n = notification.notifier();
        power_btn.set_interrupt_type(InterruptType::AnyEdge).unwrap();
        power_btn
            .subscribe(move || {
                n.notify_and_yield(NonZeroU32::new(1).unwrap());
            })
            .unwrap();

        let n = notification.notifier();
        down_btn.set_interrupt_type(InterruptType::AnyEdge).unwrap();
        down_btn
            .subscribe(move || {
                n.notify_and_yield(NonZeroU32::new(2).unwrap());
            })
            .unwrap();

        let n = notification.notifier();
        up_btn.set_interrupt_type(InterruptType::AnyEdge).unwrap();
        up_btn
            .subscribe(move || {
                n.notify_and_yield(NonZeroU32::new(4).unwrap());
            })
            .unwrap();
    }
    power_btn.enable_interrupt().unwrap();
    down_btn.enable_interrupt().unwrap();
    up_btn.enable_interrupt().unwrap();

    // None = we are on the library page. Some(..) = a book is open.
    let mut reader: Option<Reader> = None;

    loop {
        notification.wait(BLOCK); // sleep until a button changes
        FreeRtos::delay_ms(20); // let the contacts stop bouncing
        // An interrupt switches itself off after firing, so switch them back on.
        power_btn.enable_interrupt().unwrap();
        down_btn.enable_interrupt().unwrap();
        up_btn.enable_interrupt().unwrap();

        // Up and Down. (We only act when the button is held down, not when it is let go.)
        //   In the library: move the highlight (Up = previous book, Down = next book).
        //   In a book:      Down = next page, Up = previous page.
        let up = up_btn.is_low();
        let down = down_btn.is_low();
        if up || down {
            match reader.as_mut() {
                Some(r) => {
                    let changed = if down { r.next_page() } else { r.prev_page() };
                    if changed {
                        // Every few pages use the slow, clean refresh to wipe away ghosts.
                        let mode = if r.needs_full_refresh() { cfg.full_mode } else { cfg.fast_mode };
                        show_reader(&mut driver, r, &mut fb, mode as u16);
                    }
                }
                None => {
                    let old_page = home.page();
                    if up {
                        home.up();
                    }
                    if down {
                        home.down();
                    }
                    // A new page of covers needs the slow, clean refresh; moving the frame does not.
                    let mode = if home.page() != old_page { cfg.full_mode } else { cfg.fast_mode };
                    load_page_thumbs(&mut home);
                    show_home(&mut driver, &home, &mut fb, mode as u16);
                }
            }
            // Wait until the button is let go, so one press moves one step.
            while up_btn.is_low() || down_btn.is_low() {
                FreeRtos::delay_ms(10);
            }
            up_btn.enable_interrupt().unwrap();
            down_btn.enable_interrupt().unwrap();
            continue;
        }

        // Power button: short click = select, long press (1.5 s) = sleep.
        if power_btn.is_low() {
            let released = notification
                .wait(TickType::new_millis(1500).ticks())
                .is_some();
            power_btn.enable_interrupt().unwrap();

            if !released && power_btn.is_low() {
                log::info!("Long press: clearing screen and sleeping");
                driver.clear_screen(SCREEN_W, SCREEN_H).ok();
                driver.sleep().ok();
                while power_btn.is_low() {
                    FreeRtos::delay_ms(10);
                }
                sleep_until_power_click();
            }

            // A short click.
            if reader.is_some() {
                // In a book: close it and go back to the library. (The page you were
                // on is already saved: it is written after every page turn.)
                reader = None;
                show_home(&mut driver, &home, &mut fb, cfg.full_mode as u16);
            } else {
                // In the library: open the highlighted book.
                match home.activate() {
                    app::home::Action::OpenBook(i) => {
                        let name = home.book_name(i).unwrap_or("").to_string();
                        log::info!("Opening book {}: {}", i, name);
                        match Reader::open(Path::new(BOOKS_DIR), Path::new(PROGRESS_DIR), &name) {
                            Ok(r) => {
                                log::info!("Opened at {}%", r.percent());
                                show_reader(&mut driver, &r, &mut fb, cfg.full_mode as u16);
                                reader = Some(r);
                            }
                            Err(e) => log::error!("Cannot open {}: {}", name, e),
                        }
                    }
                    app::home::Action::None => {}
                }
            }
        }
    }
}