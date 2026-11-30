use esp_idf_svc::hal::{
    gpio::{Gpio1, Gpio10, Gpio11, Gpio12, Gpio13, Gpio2, Gpio3, Gpio4, Gpio5, Gpio6, Gpio7, Gpio8, Gpio9},
    peripherals::Peripherals,
    spi::{SPI2, SPI3},
    modem::Modem,
};

/// Every pin of the DIY e-reader, with a name for what it does.
/// To change the wiring, change it here and nowhere else.
pub struct Board {
    // Display (Waveshare 6" HD, IT8951) on SPI2
    pub display_spi: SPI2<'static>,
    pub display_sclk: Gpio12<'static>,
    pub display_mosi: Gpio11<'static>,
    pub display_miso: Gpio13<'static>,
    pub display_cs: Gpio10<'static>,
    pub display_rst: Gpio9<'static>,
    pub display_busy: Gpio8<'static>, // HRDY

    // SD card on its own bus, SPI3
    pub sd_spi: SPI3<'static>,
    pub sd_sclk: Gpio4<'static>,
    pub sd_mosi: Gpio5<'static>,
    pub sd_miso: Gpio6<'static>,
    pub sd_cs: Gpio7<'static>,

    // Buttons, wired to GND when pressed (active-low)
    pub btn_page: Gpio1<'static>,  // next page
    pub btn_power: Gpio2<'static>, // confirm / hold to sleep
    pub btn_menu: Gpio3<'static>,  // previous / menu

    // The Wi-Fi radio (for the upload mode)
    pub modem: Modem<'static>,
}

impl Board {
    pub fn take() -> Self {
        let p = Peripherals::take().unwrap();
        Self {
            display_spi: p.spi2,
            display_sclk: p.pins.gpio12,
            display_mosi: p.pins.gpio11,
            display_miso: p.pins.gpio13,
            display_cs: p.pins.gpio10,
            display_rst: p.pins.gpio9,
            display_busy: p.pins.gpio8,

            sd_spi: p.spi3,
            sd_sclk: p.pins.gpio4,
            sd_mosi: p.pins.gpio5,
            sd_miso: p.pins.gpio6,
            sd_cs: p.pins.gpio7,

            btn_page: p.pins.gpio1,
            btn_power: p.pins.gpio2,
            btn_menu: p.pins.gpio3,

            modem: p.modem,
        }
    }
}