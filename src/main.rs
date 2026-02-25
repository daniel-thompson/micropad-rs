#![no_std]
#![no_main]

use core::fmt::Write;

use crate::{
    amoled::Amoled,
    cst9217::{Cst9217, TouchData},
};
use defmt::unwrap;
use embassy_executor::Spawner;
use embassy_rp::{
    binary_info, bind_interrupts,
    block::ImageDef,
    dma,
    gpio::{Input, Level, Output, Pull},
    i2c, otp,
    peripherals::{DMA_CH0, DMA_CH1, I2C1, PIO0, USB},
    pio,
    pio_programs::spi::Spi,
    spi::{self},
    usb,
};
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, channel::Channel};
use embassy_time::{Duration, Timer};
use embassy_usb::{
    UsbDevice,
    class::cdc_acm::{CdcAcmClass, State},
};
use static_cell::StaticCell;

use {defmt_rtt as _, panic_probe as _};

mod amoled;
mod cst9217;
mod io;
mod logger;
mod shell;

/// Tell the Boot ROM about our application
#[unsafe(link_section = ".start_block")]
#[used]
pub static IMAGE_DEF: ImageDef = ImageDef::secure_exe();

bind_interrupts!(struct Irqs {
    DMA_IRQ_0 => dma::InterruptHandler<DMA_CH0>, dma::InterruptHandler<DMA_CH1>;
    I2C1_IRQ => i2c::InterruptHandler<I2C1>;
    PIO0_IRQ_0 => pio::InterruptHandler<PIO0>;
    USBCTRL_IRQ => usb::InterruptHandler<USB>;
});

enum Event {
    Touch(TouchData),
    _Nop,
}

static EVENT_QUEUE: Channel<CriticalSectionRawMutex, Event, 4> = Channel::new();

#[embassy_executor::task]
async fn amoled_task(mut display: Amoled) -> ! {
    display.init().await;

    let mut color = 0xe000;
    let mut prev_pressed = false;

    loop {
        display.clear(color).await;
        loop {
            let Event::Touch(points) = EVENT_QUEUE.receive().await else {
                continue;
            };
            let pressed = points.len() > 0;
            if pressed && !prev_pressed {
                prev_pressed = pressed;
                break;
            }
            prev_pressed = pressed;
        }
        color = (color >> 1) | ((color & 1) << 15);
    }
}

#[embassy_executor::task]
async fn touch_task(mut sensor: Cst9217) -> ! {
    sensor.init().await;
    let mut prev_points = sensor.read_data().await;

    loop {
        let points = sensor.read_data().await;
        if prev_points != points {
            EVENT_QUEUE.send(Event::Touch(points.clone())).await;

            log::debug!("{:?}", &points);
            prev_points = points;
        }
    }
}

#[embassy_executor::task]
async fn usb_task(mut usb: UsbDevice<'static, usb::Driver<'static, USB>>) -> ! {
    usb.run().await
}

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    logger::init();
    log::info!("Started main()");

    let peripherals = embassy_rp::init(Default::default());

    let display = {
        let lcd_cs = peripherals.PIN_10;
        let lcd_scl = peripherals.PIN_11;
        let lcd_sio0 = peripherals.PIN_12;
        let lcd_si1 = peripherals.PIN_13;
        //let lcd_si2 = peripherals.PIN_14;
        //let lcd_si3 = peripherals.PIN_15;
        let lcd_reset = peripherals.PIN_16;
        //let lcd_te = peripherals.PIN_17;

        let mut config = spi::Config::default();
        config.frequency = 33333333;

        let pio::Pio {
            mut common, sm0, ..
        } = pio::Pio::new(peripherals.PIO0, Irqs);

        let lcd_spi = Spi::new(
            &mut common,
            sm0,
            lcd_scl,
            lcd_sio0,
            lcd_si1,
            peripherals.DMA_CH0,
            peripherals.DMA_CH1,
            Irqs,
            config,
        );

        Amoled::new(
            lcd_spi,
            Output::new(lcd_cs, Level::High),
            Output::new(lcd_reset, Level::High),
        )
    };
    spawner.spawn(unwrap!(amoled_task(display)));

    let touch = {
        let tp_sda = peripherals.PIN_6;
        let tp_scl = peripherals.PIN_7;
        let tp_int = peripherals.PIN_22;
        let tp_reset = peripherals.PIN_23;

        let i2c = i2c::I2c::new_async(
            peripherals.I2C1,
            tp_scl,
            tp_sda,
            Irqs,
            i2c::Config::default(),
        );

        Cst9217::new(
            i2c,
            Output::new(tp_reset, Level::High),
            Input::new(tp_int, Pull::None),
        )
    };
    spawner.spawn(unwrap!(touch_task(touch)));

    let driver = usb::Driver::new(peripherals.USB, Irqs);

    let chip_id = {
        static CHIP_ID: StaticCell<heapless::String<16>> = StaticCell::new();
        let chip_id = CHIP_ID.init(heapless::String::new());
        write!(chip_id, "{:016x}", otp::get_chipid().unwrap_or(0)).ok();
        chip_id.as_str()
    };

    let usb_config = {
        let mut config = embassy_usb::Config::new(0xc0de, 0xcafe);
        config.manufacturer = Some("redfelineninja.org.uk");
        config.product = Some("Micropad");
        config.serial_number = Some(chip_id);
        config.max_power = 100;
        config.max_packet_size_0 = 64;

        // Required for windows compatibility.
        // https://developer.nordicsemi.com/nRF_Connect_SDK/doc/1.9.1/kconfig/CONFIG_CDC_ACM_IAD.html#help
        config.device_class = 0xef;
        config.device_sub_class = 0x02;
        config.device_protocol = 0x01;
        config.composite_with_iads = true;
        config
    };

    // Create embassy-usb DeviceBuilder using the driver and config.
    // It needs some buffers for building the descriptors.
    let mut builder = {
        static CONFIG_DESCRIPTOR: StaticCell<[u8; 256]> = StaticCell::new();
        static BOS_DESCRIPTOR: StaticCell<[u8; 256]> = StaticCell::new();
        static CONTROL_BUF: StaticCell<[u8; 64]> = StaticCell::new();

        let builder = embassy_usb::Builder::new(
            driver,
            usb_config,
            CONFIG_DESCRIPTOR.init([0; 256]),
            BOS_DESCRIPTOR.init([0; 256]),
            &mut [], // no msos descriptors
            CONTROL_BUF.init([0; 64]),
        );
        builder
    };

    let mut cdcacm = {
        static STATE: StaticCell<State> = StaticCell::new();
        let state = STATE.init(State::new());
        CdcAcmClass::new(&mut builder, state, 64)
    };

    let usb = builder.build();
    spawner.spawn(unwrap!(usb_task(usb)));

    loop {
        cdcacm.wait_connection().await;
        let _ = shell::handle_connection(&mut cdcacm).await;
        Timer::after_secs(1).await;
    }
}

#[unsafe(link_section = ".bi_entries")]
#[used]
pub static PICOTOOL_ENTRIES: [binary_info::EntryAddr; 4] = [
    binary_info::rp_program_name!(c"micropad"),
    binary_info::rp_program_description!(c"Tiny macropad for Waveshare RP2350-Touch-AMOLED-1.75"),
    binary_info::rp_cargo_version!(),
    binary_info::rp_program_build_attribute!(),
];
