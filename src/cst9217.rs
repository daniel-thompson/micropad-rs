#![allow(dead_code)]

use embassy_rp::{
    gpio::{Input, Output},
    i2c::{Async, I2c},
    peripherals::I2C1,
};
use embassy_time::{Duration, Instant, Timer};
use embedded_hal_async::i2c::I2c as _;

const I2C_ADDR: u16 = 0x5a;
const CHIP_ID: u16 = 0x9217;

const DATA_REG: u16 = 0xd000;
const PROJECT_ID_REG: u16 = 0xd204;
const CMD_MODE_REG: u16 = 0xd101;
const CHECKCODE_REG: u16 = 0xd1fc;
const RESOLUTION_REG: u16 = 0xd1f8;

const ACK_VALUE: u8 = 0xab;
const MAX_TOUCH_POINTS: u8 = 2;
const DATA_LENGTH: u16 = (MAX_TOUCH_POINTS as u16) * 5 + 5;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Point {
    pub x: u16,
    pub y: u16,
}

pub type TouchData = heapless::Vec<Point, { MAX_TOUCH_POINTS as usize }>;

pub struct Cst9217 {
    i2c: I2c<'static, I2C1, Async>,
    rst: Output<'static>,
    interrupt: Input<'static>,
    cleared_at: Instant,
}

impl Cst9217 {
    pub fn new(
        i2c: I2c<'static, I2C1, Async>,
        rst: Output<'static>,
        interrupt: Input<'static>,
    ) -> Self {
        Self {
            i2c,
            rst,
            interrupt,
            cleared_at: Instant::now() - Duration::from_millis(2),
        }
    }

    /// Reset the CST9217
    pub async fn reset(&mut self) {
        self.rst.set_low();
        Timer::after(Duration::from_millis(10)).await;
        self.rst.set_high();
        Timer::after(Duration::from_millis(50)).await;
    }

    /// Initialize the CST9217
    pub async fn init(&mut self) {
        self.reset().await;
        Timer::after(Duration::from_millis(30)).await;
        if self.read_config().await == false {
            log::error!("Failed to read CST9217 configuration");
        } else {
            log::debug!("CST9217 configuration read successfully");
        }
    }

    pub async fn read_config(&mut self) -> bool {
        let _ = self
            .i2c
            .write(
                I2C_ADDR,
                &[(CMD_MODE_REG >> 8) as u8, CMD_MODE_REG as u8, 0xd1, 0x01],
            )
            .await;

        Timer::after(Duration::from_millis(10)).await;

        let mut data = [0u8; 4];
        let _ = self
            .i2c
            .write_read(
                I2C_ADDR,
                &[(CHECKCODE_REG >> 8) as u8, CHECKCODE_REG as u8],
                &mut data,
            )
            .await;
        log::info!(
            "Checkcode: 0x{:02x}{:02x}{:02x}{:02x}",
            data[0],
            data[1],
            data[2],
            data[3]
        );

        let _ = self
            .i2c
            .write_read(
                I2C_ADDR,
                &[(RESOLUTION_REG >> 8) as u8, RESOLUTION_REG as u8],
                &mut data,
            )
            .await;
        let res_x = ((data[1] as u16) << 8) | data[0] as u16;
        let res_y = ((data[3] as u16) << 8) | data[2] as u16;
        log::info!("Resolution X: {res_x}, Y: {res_y}");

        let _ = self
            .i2c
            .write_read(
                I2C_ADDR,
                &[(PROJECT_ID_REG >> 8) as u8, PROJECT_ID_REG as u8],
                &mut data,
            )
            .await;
        let chip_type = ((data[3] as u16) << 8) | data[2] as u16;
        let project_id = ((data[1] as u16) << 8) | data[0] as u16;
        log::info!("Chip Type: 0x{chip_type:04x}, ProjectID: 0x{project_id:04x}");

        chip_type == CHIP_ID
    }

    pub async fn read_data(&mut self) -> TouchData {
        // The lock_out_period prevents delays in clearing the interrupt from
        // provoking phantom interrupts
        let lock_out_period = Duration::from_millis(1);
        let now = Instant::now();
        if now - self.cleared_at < lock_out_period {
            Timer::after(lock_out_period).await;
        }

        // Wait for the interrupt to be triggered
        self.interrupt.wait_for_low().await;

        let mut data = [0u8; DATA_LENGTH as usize];
        let _ = self
            .i2c
            .write_read(
                I2C_ADDR,
                &[(DATA_REG >> 8) as u8, DATA_REG as u8],
                &mut data,
            )
            .await;

        let mut reply = heapless::Vec::new();

        if data[6] == ACK_VALUE {
            let points = (data[5] & 0x7f).min(MAX_TOUCH_POINTS) as usize;

            for i in 0..points {
                let offset = i * 5 + if i != 0 { 2 } else { 0 };
                let p = &data[offset..];
                let status = p[0] & 0x0f;

                if status == 0x06 {
                    let point = Point {
                        x: 466 - (((p[1] as u16) << 4) | ((p[3] as u16) >> 4)),
                        y: 466 - (((p[2] as u16) << 4) | ((p[3] as u16) & 0x0f)),
                    };
                    let _ = reply.push(point);
                }
            }
        }

        // Prime the lock out period
        self.cleared_at = Instant::now();

        reply
    }
}
