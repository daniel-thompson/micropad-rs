#![allow(dead_code)]

use embassy_rp::{gpio::Output, peripherals::PIO0, pio_programs::spi::Spi, spi::Async};
use embassy_time::{Duration, Timer};

const WIDTH: usize = 466;
const HEIGHT: usize = 466;

const REG_WRITE: u8 = 0x02;
const PIXEL_WRITE: u8 = 0x02;

/// Sleep out
const CMD_SLPOUT: u8 = 0x11;

/// Display inversion off
const CMD_INVOFF: u8 = 0x20;

/// Display on
const CMD_DISPON: u8 = 0x29;

/// Set column start address
const CMD_CASET: u8 = 0x2a;

/// Set row start address
const CMD_RASET: u8 = 0x2b;

/// Memory start write
const CMD_RAMWR: u8 = 0x2c;

/// Tearing effect line on
const CMD_TEON: u8 = 0x35;

/// Memory data access control
const CMD_MADCTL: u8 = 0x36;

/// Interface pixel format
const CMD_COLMOD: u8 = 0x3a;

/// Set tearing effect scan line
const CMD_STESL: u8 = 0x44;

/// Write display brightness
const CMD_WRDISBV: u8 = 0x51;

/// Write CTRL display
const CMD_WRCTRLD: u8 = 0x53;

/// Set SPI mode
const CMD_SET_SPI_MODE: u8 = 0xc4;

pub struct Amoled {
    spi: Spi<'static, PIO0, 0, Async>,
    cs: Output<'static>,
    reset: Output<'static>,
}

impl Amoled {
    pub fn new(
        spi: Spi<'static, PIO0, 0, Async>,
        cs: Output<'static>,
        reset: Output<'static>,
    ) -> Self {
        Self { spi, cs, reset }
    }

    async fn write(&mut self, buf: &[u8]) {
        self.cs.set_low();
        let _ = self.spi.write(&buf).await;
        self.cs.set_high();
    }

    // Sets the start position and size of the display area
    pub async fn set_window(&mut self, x_start: u32, y_start: u32, x_end: u32, y_end: u32) {
        let x_start = x_start + 6;
        let x_end = x_end + 6 - 1;
        let y_end = y_end - 1;

        self.write(&[
            REG_WRITE,
            0,
            CMD_CASET,
            0,
            (x_start >> 8) as u8,
            x_start as u8,
            (x_end >> 8) as u8,
            x_end as u8,
        ])
        .await;

        self.write(&[
            REG_WRITE,
            0,
            CMD_RASET,
            0,
            (y_start >> 8) as u8,
            y_start as u8,
            (y_end >> 8) as u8,
            y_end as u8,
        ])
        .await;

        self.write(&[REG_WRITE, 0, CMD_RAMWR, 0]).await;
    }

    /// Initialize the lcd register
    pub async fn init_reg(&mut self) {
        self.write(&[REG_WRITE, 0, CMD_SLPOUT, 0]).await;
        // TODO: this is probably wrong (the doc says it
        //       only needs to be 5ms)
        Timer::after(Duration::from_millis(120)).await;

        // 0x80 -> SPI write SRAM enable
        self.write(&[REG_WRITE, 0, CMD_SET_SPI_MODE, 0, 0x80]).await;

        self.write(&[REG_WRITE, 0, CMD_STESL, 0, 0x01, 0xd7]).await;
        self.write(&[REG_WRITE, 0, CMD_TEON, 0, 0x00]).await;

        // Brightness control block on, display dimming control off
        self.write(&[REG_WRITE, 0, CMD_WRCTRLD, 0, 0x20]).await;

        self.write(&[REG_WRITE, 0, CMD_DISPON, 0]).await;
        // TODO: can't see anything in the docs that requires this
        Timer::after(Duration::from_millis(10)).await;

        self.write(&[REG_WRITE, 0, CMD_WRDISBV, 0, 0xa0]).await;
        self.write(&[REG_WRITE, 0, CMD_INVOFF, 0]).await;
        self.write(&[REG_WRITE, 0, CMD_MADCTL, 0, 0x00]).await;
        self.write(&[REG_WRITE, 0, CMD_COLMOD, 0, 0x05]).await;
    }

    /// Reset the LCD
    pub async fn reset(&mut self) {
        self.reset.set_high();
        Timer::after(Duration::from_millis(50)).await;
        self.reset.set_low();
        Timer::after(Duration::from_millis(50)).await;
        self.reset.set_high();
        Timer::after(Duration::from_millis(300)).await;
    }

    /// Initialize the LCD
    pub async fn init(&mut self) {
        self.reset().await;
        self.init_reg().await;
    }

    /// Set AMOLED brightness
    pub async fn set_brightness(&mut self, brightness: u8) {
        let brightness = (brightness.min(100) as u16 * 255 / 100) as u8;
        self.write(&[REG_WRITE, 0, CMD_WRDISBV, 0, brightness])
            .await;
    }

    /// Clear screen
    pub async fn clear(&mut self, color: u16) {
        let mut line = [0u8; WIDTH * 2];
        for i in 0..WIDTH {
            line[2 * i] = (color >> 8) as u8;
            line[2 * i + 1] = color as u8;
        }

        self.set_window(0, 0, WIDTH as u32, HEIGHT as u32).await;

        self.cs.set_low();
        let _ = self.spi.write(&[PIXEL_WRITE, 0, CMD_RAMWR, 0]).await;
        for _ in 0..HEIGHT {
            let _ = self.spi.write(&line).await;
        }
        self.cs.set_high();
    }

    /// Send data to AMOLED to complete full screen refresh
    pub async fn display(&mut self, image: &[u8; 2 * WIDTH * HEIGHT]) {
        self.set_window(0, 0, WIDTH as u32, HEIGHT as u32).await;

        self.cs.set_low();
        let _ = self.spi.write(&[PIXEL_WRITE, 0, CMD_RAMWR, 0]).await;
        let _ = self.spi.write(image).await;
        self.cs.set_high();
    }

    /// Send data to AMOLED to complete partial refresh
    pub async fn display_window(
        &mut self,
        x_start: u32,
        y_start: u32,
        x_end: u32,
        y_end: u32,
        image: &[u8],
    ) {
        self.set_window(x_start, y_start, x_end, y_end).await;

        self.cs.set_low();
        let _ = self.spi.write(&[PIXEL_WRITE, 0, CMD_RAMWR, 0]).await;
        let _ = self.spi.write(image).await;
        self.cs.set_high();
    }
}
