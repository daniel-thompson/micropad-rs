#![no_std]
#![no_main]

use core::{
    fmt::Write,
    sync::atomic::{AtomicU8, Ordering},
};

use crate::{
    amoled::Amoled,
    cst9217::{Cst9217, TouchData},
};
use defmt::unwrap;
use embassy_executor::Spawner;
use embassy_futures::join::join;
use embassy_rp::{
    binary_info, bind_interrupts,
    block::ImageDef,
    dma,
    gpio::{Level, Output},
    i2c, otp,
    peripherals::{DMA_CH0, DMA_CH1, I2C1, PIO0, USB},
    pio,
    pio_programs::spi::Spi,
    spi::{self},
    usb::{self, Driver},
};
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, channel::Channel};
use embassy_time::Timer;
use embassy_usb::{
    UsbDevice,
    class::{
        cdc_acm::{CdcAcmClass, State},
        hid::{
            HidBootProtocol, HidProtocolMode, HidReaderWriter, HidSubclass, ReportId,
            RequestHandler, State as HidState,
        },
    },
    control::OutResponse,
};
use static_cell::StaticCell;
use usbd_hid::descriptor::{KeyboardReport, SerializedDescriptor};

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
    //let mut prev_pressed = false;

    loop {
        display.clear(color).await;
        /*loop {
            let Event::Touch(points) = EVENT_QUEUE.receive().await else {
                continue;
            };

            let pressed = points.len() > 0;
            if pressed && !prev_pressed {
                prev_pressed = pressed;
                break;
            }
            prev_pressed = pressed;
        }*/
        Timer::after_secs(2).await;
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

struct MyRequestHandler {}

impl RequestHandler for MyRequestHandler {
    fn get_report(&mut self, id: ReportId, _buf: &mut [u8]) -> Option<usize> {
        log::info!("Get report for {:?}", id);
        None
    }

    fn set_report(&mut self, id: ReportId, data: &[u8]) -> OutResponse {
        log::info!("Set report for {:?}: {:?}", id, data);
        OutResponse::Accepted
    }

    fn get_protocol(&self) -> HidProtocolMode {
        let protocol = HidProtocolMode::from(HID_PROTOCOL_MODE.load(Ordering::Relaxed));
        log::info!("The current HID protocol mode is: {:?}", protocol);
        protocol
    }

    fn set_protocol(&mut self, protocol: HidProtocolMode) -> OutResponse {
        log::info!("Switching to HID protocol mode: {:?}", protocol);
        HID_PROTOCOL_MODE.store(protocol as u8, Ordering::Relaxed);
        OutResponse::Accepted
    }

    fn set_idle_ms(&mut self, id: Option<ReportId>, dur: u32) {
        log::info!("Set idle rate for {:?} to {:?}", id, dur);
    }

    fn get_idle_ms(&mut self, id: Option<ReportId>) -> Option<u32> {
        log::info!("Get idle rate for {:?}", id);
        None
    }
}

#[embassy_executor::task]
async fn hid_task(hid: HidReaderWriter<'static, Driver<'static, USB>, 1, 8>) -> ! {
    let mut request_handler = MyRequestHandler {};
    let (reader, mut writer) = hid.split();
    let mut prev_pressed = false;

    // Do stuff with the class!
    let in_fut = async {
        loop {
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

            if HID_PROTOCOL_MODE.load(Ordering::Relaxed) == HidProtocolMode::Boot as u8 {
                match writer.write(&[0, 0, 4, 0, 0, 0, 0, 0]).await {
                    Ok(()) => {}
                    Err(e) => log::warn!("Failed to send boot report: {:?}", e),
                };
            } else {
                // Create a report with the A key pressed. (no shift modifier)
                let report = KeyboardReport {
                    keycodes: [4, 0, 0, 0, 0, 0],
                    leds: 0,
                    modifier: 0,
                    reserved: 0,
                };
                // Send the report.
                match writer.write_serialize(&report).await {
                    Ok(()) => {}
                    Err(e) => log::warn!("Failed to send report: {:?}", e),
                };
            }

            // wait for key up

            if HID_PROTOCOL_MODE.load(Ordering::Relaxed) == HidProtocolMode::Boot as u8 {
                match writer.write(&[0, 0, 0, 0, 0, 0, 0, 0]).await {
                    Ok(()) => {}
                    Err(e) => log::warn!("Failed to send boot report: {:?}", e),
                };
            } else {
                let report = KeyboardReport {
                    keycodes: [0, 0, 0, 0, 0, 0],
                    leds: 0,
                    modifier: 0,
                    reserved: 0,
                };
                match writer.write_serialize(&report).await {
                    Ok(()) => {}
                    Err(e) => log::warn!("Failed to send report: {:?}", e),
                };
            }
        }
    };

    let out_fut = async {
        reader.run(false, &mut request_handler).await;
    };

    // Run everything concurrently.
    // If we had made everything `'static` above instead, we could do this using separate tasks instead.
    join(in_fut, out_fut).await;

    log::info!("hid_task is dead");
    loop {
        Timer::after_secs(1).await;
    }
}

static HID_PROTOCOL_MODE: AtomicU8 = AtomicU8::new(HidProtocolMode::Boot as u8);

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
        let _tp_int = peripherals.PIN_22;
        let tp_reset = peripherals.PIN_23;

        let i2c = i2c::I2c::new_async(
            peripherals.I2C1,
            tp_scl,
            tp_sda,
            Irqs,
            i2c::Config::default(),
        );

        Cst9217::new(i2c, Output::new(tp_reset, Level::High))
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

    static HID_STATE: StaticCell<HidState> = StaticCell::new();
    let hid_state = HID_STATE.init(HidState::new());
    // Create classes on the builder.
    let hid_config = embassy_usb::class::hid::Config {
        report_descriptor: KeyboardReport::desc(),
        request_handler: None,
        poll_ms: 60,
        max_packet_size: 64,
        hid_subclass: HidSubclass::Boot,
        hid_boot_protocol: HidBootProtocol::Keyboard,
    };
    let hid = HidReaderWriter::<_, 1, 8>::new(&mut builder, hid_state, hid_config);

    let usb = builder.build();
    spawner.spawn(unwrap!(usb_task(usb)));
    spawner.spawn(unwrap!(hid_task(hid)));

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
