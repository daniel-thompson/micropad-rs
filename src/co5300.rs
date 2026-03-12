#![allow(dead_code)]

use embassy_rp::{
    gpio::{Input, Output},
    peripherals::PIO0,
    spi::Async,
};
use embassy_time::Timer;

use crate::qspi::Spi;

const WIDTH: usize = 466;
const HEIGHT: usize = 466;

const REG_WRITE: u8 = 0x02;
//const PIXEL_WRITE: u8 = 0x02;
const PIXEL_WRITE: u8 = 0x12;
const PIXEL_WRITE_QUAD3: u8 = (((PIXEL_WRITE >> 7) & 1) << 4) | ((PIXEL_WRITE >> 6) & 1);
const PIXEL_WRITE_QUAD2: u8 = (((PIXEL_WRITE >> 5) & 1) << 4) | ((PIXEL_WRITE >> 4) & 1);
const PIXEL_WRITE_QUAD1: u8 = (((PIXEL_WRITE >> 3) & 1) << 4) | ((PIXEL_WRITE >> 2) & 1);
const PIXEL_WRITE_QUAD0: u8 = (((PIXEL_WRITE >> 1) & 1) << 4) | (PIXEL_WRITE & 1);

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

pub struct Co5300 {
    spi: Spi<'static, PIO0, 0, Async>,
    cs: Output<'static>,
    reset: Output<'static>,
    teo: Option<Input<'static>>,
}

impl Co5300 {
    pub fn new(
        spi: Spi<'static, PIO0, 0, Async>,
        cs: Output<'static>,
        reset: Output<'static>,
        teo: Option<Input<'static>>,
    ) -> Self {
        Self {
            spi,
            cs,
            reset,
            teo,
        }
    }

    async fn reg_write(&mut self, buf: &[u8]) {
        let mut vec = heapless::Vec::<u8, 256>::new();
        for byte in buf.iter() {
            let _ = vec.push((((*byte >> 7) & 1) << 4) | ((*byte >> 6) & 1));
            let _ = vec.push((((*byte >> 5) & 1) << 4) | ((*byte >> 4) & 1));
            let _ = vec.push((((*byte >> 3) & 1) << 4) | ((*byte >> 2) & 1));
            let _ = vec.push((((*byte >> 1) & 1) << 4) | (*byte & 1));
        }

        self.cs.set_low();
        let _ = self.spi.write(&vec).await;
        self.cs.set_high();
    }

    // Sets the start position and size of the display area
    async fn set_window(&mut self, x_start: u32, y_start: u32, x_end: u32, y_end: u32) {
        let x_start = x_start + 6;
        let x_end = x_end + 6 - 1;
        let y_end = y_end - 1;

        self.reg_write(&[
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

        self.reg_write(&[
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

        self.reg_write(&[REG_WRITE, 0, CMD_RAMWR, 0]).await;
    }

    /// Initialize the display
    pub async fn init(&mut self) {
        // Hard reset the panel
        self.reset.set_high();
        Timer::after_millis(1).await;
        self.reset.set_low();
        Timer::after_millis(1).await;
        self.reset.set_high();
        Timer::after_millis(5).await;

        self.reg_write(&[REG_WRITE, 0, CMD_SLPOUT, 0]).await;
        Timer::after_millis(120).await;

        // 0x80 -> SPI write SRAM enable
        self.reg_write(&[REG_WRITE, 0, CMD_SET_SPI_MODE, 0, 0x80])
            .await;

        self.reg_write(&[REG_WRITE, 0, CMD_STESL, 0, 0x01, 0xd7])
            .await;
        self.reg_write(&[REG_WRITE, 0, CMD_TEON, 0, 0x00]).await;

        // Brightness control block on, display dimming control off
        self.reg_write(&[REG_WRITE, 0, CMD_WRCTRLD, 0, 0x20]).await;

        self.reg_write(&[REG_WRITE, 0, CMD_DISPON, 0]).await;
        // TODO: can't see anything in the docs that requires this
        Timer::after_millis(10).await;

        self.reg_write(&[REG_WRITE, 0, CMD_WRDISBV, 0, 0xa0]).await;
        self.reg_write(&[REG_WRITE, 0, CMD_INVOFF, 0]).await;
        self.reg_write(&[REG_WRITE, 0, CMD_MADCTL, 0, 0x00]).await;
        self.reg_write(&[REG_WRITE, 0, CMD_COLMOD, 0, 0x05]).await;
    }

    /// Set display brightness
    pub async fn set_brightness(&mut self, brightness: u8) {
        let brightness = (brightness.min(100) as u16 * 255 / 100) as u8;
        self.reg_write(&[REG_WRITE, 0, CMD_WRDISBV, 0, brightness])
            .await;
    }

    pub async fn blit(
        &mut self,
        x_start: u32,
        y_start: u32,
        x_end: u32,
        y_end: u32,
        pixels: impl Iterator<Item = u16>,
    ) {
        self.set_window(x_start, y_start, x_end, y_end).await;

        self.cs.set_low();

        let _ = self
            .spi
            .write(&[
                PIXEL_WRITE_QUAD3,
                PIXEL_WRITE_QUAD2,
                PIXEL_WRITE_QUAD1,
                PIXEL_WRITE_QUAD0,
                0,
                CMD_RAMWR,
                0,
            ])
            .await;

        let width = (x_end - x_start) as usize;
        let height = (y_end - y_start) as usize;
        let _ = self
            .spi
            .write_multibyte_iter(pixels.take(width * height).map(|x| x.to_be_bytes()))
            .await;

        self.cs.set_high();
    }

    pub async fn blit_screen(&mut self, pixels: impl Iterator<Item = u16>) {
        // Wait for the display to start reading the first line from its
        // internal RAM. This prevents tearing.
        if let Some(teo) = self.teo.as_mut() {
            teo.wait_for_falling_edge().await;
        }

        self.blit(0, 0, WIDTH as u32, HEIGHT as u32, pixels).await;
    }

    /// Clear screen
    pub async fn fill_screen(&mut self, color: u16) {
        self.blit_screen(core::iter::repeat(color)).await;
    }

    /// Send data to AMOLED to complete partial refresh
    pub async fn display(
        &mut self,
        x_start: u32,
        y_start: u32,
        x_end: u32,
        y_end: u32,
        image: &[u8],
    ) {
        self.set_window(x_start, y_start, x_end, y_end).await;

        self.cs.set_low();
        let _ = self
            .spi
            .write(&[
                PIXEL_WRITE_QUAD3,
                PIXEL_WRITE_QUAD2,
                PIXEL_WRITE_QUAD1,
                PIXEL_WRITE_QUAD0,
                0,
                CMD_RAMWR,
                0,
            ])
            .await;
        let _ = self.spi.write(image).await;
        self.cs.set_high();
    }

    /// Send data to AMOLED to complete full screen refresh
    pub async fn display_screen(&mut self, image: &[u8; 2 * WIDTH * HEIGHT]) {
        // Wait for the display to start reading the first line from its
        // internal RAM. This prevents tearing.
        if let Some(teo) = self.teo.as_mut() {
            teo.wait_for_falling_edge().await;
        }

        self.display(0, 0, WIDTH as u32, HEIGHT as u32, image).await;
    }
}
