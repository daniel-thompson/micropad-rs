#![no_std]
#![no_main]

use core::{f32::consts::PI, fmt::Write};

use crate::{
    co5300::Co5300,
    cst9217::{Cst9217, TouchData},
    math::MathExt,
    qspi::Spi,
};
use defmt::unwrap;
use embassy_executor::Spawner;
use embassy_futures::{
    join::join,
    select::{Either, select},
};
use embassy_rp::{
    binary_info, bind_interrupts,
    block::ImageDef,
    dma,
    gpio::{Input, Level, Output, Pull},
    i2c, otp,
    peripherals::{DMA_CH0, DMA_CH1, I2C1, PIO0, USB},
    pio,
    spi::{self},
    usb::{self, Driver},
};
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, channel::Channel};
use embassy_time::{Instant, Timer};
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
use embedded_graphics::{pixelcolor::Rgb565, prelude::IntoStorage};
use static_cell::StaticCell;
use usbd_hid::descriptor::{AsInputReport, SerializedDescriptor, generator_prelude::*};

use {defmt_rtt as _, panic_probe as _};

mod co5300;
mod cst9217;
mod io;
mod logger;
mod math;
mod qspi;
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

#[derive(Debug, PartialEq, Eq)]
enum DisplayAction {
    Solid(u16),
    Pulse(u16),
    Off,
    Benchmark,
}

static DISPLAY_QUEUE: Channel<CriticalSectionRawMutex, DisplayAction, 4> = Channel::new();

const SPLASH: &[u8] = include_bytes!("../assets/splash.qoi");
const GEMINI: &[u8] = include_bytes!("../assets/gemini.qoi");

async fn display_benchmark(display: &mut Co5300) {
    let then = Instant::now();
    display.blit(0, 0, 466, 466, core::iter::repeat(0)).await;
    log::info!("blit 0x0000     {}µs", (Instant::now() - then).as_micros());

    if let Ok(image) = tinyqoi::Qoi::new(SPLASH) {
        let px = image.pixels().map(|p| Rgb565::from(p).into_storage());
        let then = Instant::now();
        display.blit(0, 0, 466, 466, px).await;
        log::info!("blit splash     {}µs", (Instant::now() - then).as_micros());
    }

    if let Ok(image) = tinyqoi::Qoi::new(GEMINI) {
        let px = image.pixels().map(|p| Rgb565::from(p).into_storage());
        let then = Instant::now();
        display.blit(0, 0, 466, 466, px).await;
        log::info!("blit pad #1     {}µs", (Instant::now() - then).as_micros());
    }
}

#[embassy_executor::task]
async fn amoled_task(mut display: Co5300) -> ! {
    let mut current_action = DisplayAction::Off;
    let mut pulse: f32 = 0.0;

    display.init().await;

    // render the splash image
    display.set_brightness(0).await;
    if let Ok(image) = tinyqoi::Qoi::new(SPLASH) {
        display
            .blit_screen(image.pixels().map(|p| Rgb565::from(p).into_storage()))
            .await;
        display.set_brightness(33).await;
    }

    loop {
        match select(DISPLAY_QUEUE.receive(), Timer::after_millis(25)).await {
            Either::First(action) => {
                if current_action != action {
                    //display.set_brightness(0).await;
                    match action {
                        DisplayAction::Solid(color) => {
                            pulse = 0.0;
                            display.fill_screen(color).await;
                        }
                        DisplayAction::Pulse(color) => {
                            pulse = PI / 2.0;
                            display.fill_screen(color).await;
                        }
                        DisplayAction::Off => {
                            pulse = 0.0;
                            display.fill_screen(0).await;
                        }
                        DisplayAction::Benchmark => {
                            pulse = 0.0;
                            display_benchmark(&mut display).await;
                        }
                    }
                    display.set_brightness(100).await;
                    current_action = action;
                }
            }
            Either::Second(_) => {
                if pulse != 0.0 {
                    display
                        .set_brightness(((pulse.qsin() + 1.0) * 15.0) as u8 + 70)
                        .await;
                    pulse += PI / 24.0;
                }
            }
        }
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

#[gen_hid_descriptor(
    (collection = APPLICATION, usage_page = BUTTON, usage = KEYBOARD) = {
        input_buffer=input;
        output_buffer=output;
    }
)]
pub struct MuteMagicReport {
    pub input_buffer: [u8; 8],
    pub output_buffer: [u8; 3],
}

impl MuteMagicReport {
    pub fn press() -> Self {
        Self {
            input_buffer: [0, 0, 0, 4, 0, 0, 0, 0],
            output_buffer: [0; 3],
        }
    }

    pub fn release() -> Self {
        Self {
            input_buffer: [0; 8],
            output_buffer: [0; 3],
        }
    }
}

#[derive(Debug)]
struct MyRequestHandler<F: Fn(ReportId, &[u8])> {
    set_report_fn: F,
}

impl<F: Fn(ReportId, &[u8])> MyRequestHandler<F> {
    pub fn new(set_report_fn: F) -> Self {
        Self { set_report_fn }
    }
}

impl<F: Fn(ReportId, &[u8])> RequestHandler for MyRequestHandler<F> {
    fn get_report(&mut self, id: ReportId, _buf: &mut [u8]) -> Option<usize> {
        log::debug!("Get report for {:?}", id);
        None
    }

    fn set_report(&mut self, id: ReportId, data: &[u8]) -> OutResponse {
        log::debug!("Got report for {id:?}: {data:?}");
        (self.set_report_fn)(id, data);
        OutResponse::Accepted
    }

    fn get_protocol(&self) -> HidProtocolMode {
        HidProtocolMode::Report
    }

    fn set_protocol(&mut self, protocol: HidProtocolMode) -> OutResponse {
        log::debug!("Switching to HID protocol mode: {:?}", protocol);
        OutResponse::Accepted
    }

    fn set_idle_ms(&mut self, id: Option<ReportId>, dur: u32) {
        log::debug!("Set idle rate for {:?} to {:?}", id, dur);
    }

    fn get_idle_ms(&mut self, id: Option<ReportId>) -> Option<u32> {
        log::debug!("Get idle rate for {:?}", id);
        None
    }
}

/// Handle HID events
///
/// The maximum length of the input and output messages are 3 and 8
/// respectively.
#[embassy_executor::task]
async fn hid_task(hid: HidReaderWriter<'static, Driver<'static, USB>, 3, 8>) -> ! {
    let mut request_handler = MyRequestHandler::new(|_id, data| {
        let red = data[0] & 0x01 != 0;
        let green = data[0] & 0x02 != 0;
        let blue = data[0] & 0x04 != 0;
        let dim = data[0] & 0x10 != 0;
        let pulse = data[0] & 0x30 >= 0x20;

        let mut color = if red { 0xf800 } else { 0 }
            | if green { 0x07e0 } else { 0 }
            | if blue { 0x001f } else { 0 };
        if dim {
            color = (color & 0xe79c) >> 1;
        }

        let result = DISPLAY_QUEUE.try_send(if !red && !green && !blue {
            DisplayAction::Off
        } else if pulse {
            DisplayAction::Pulse(color)
        } else {
            DisplayAction::Solid(color)
        });

        if let Err(err) = result {
            log::warn!("DISPLAY_QUEUE overflow, failed to send: {err:?}");
        }
    });

    let (reader, mut writer) = hid.split();

    // Do stuff with the class!
    let in_fut = async {
        loop {
            loop {
                let Event::Touch(points) = EVENT_QUEUE.receive().await else {
                    continue;
                };

                if points.len() > 0 {
                    break;
                }
            }

            // Create a report with the A key pressed. (no shift modifier)
            log::debug!("Pressed");
            let report = MuteMagicReport::press();

            // Send the report.
            match writer.write_serialize(&report).await {
                Ok(()) => {}
                Err(e) => log::warn!("Failed to send report: {:?}", e),
            };

            // wait for key up
            loop {
                let Event::Touch(points) = EVENT_QUEUE.receive().await else {
                    continue;
                };

                if points.len() == 0 {
                    break;
                }
            }

            log::debug!("Released");
            let report = MuteMagicReport::release();
            match writer.write_serialize(&report).await {
                Ok(()) => {}
                Err(e) => log::warn!("Failed to send report: {:?}", e),
            };
        }
    };

    let out_fut = async {
        reader.run(false, &mut request_handler).await;
    };

    // Run everything concurrently.
    // If we had made everything `'static` above instead, we could do this using separate tasks instead.
    join(in_fut, out_fut).await;

    log::error!("hid_task is dead");
    loop {
        Timer::after_secs(1).await;
    }
}

#[embassy_executor::task]
async fn usb_task(mut usb: UsbDevice<'static, usb::Driver<'static, USB>>) -> ! {
    usb.run().await
}

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    logger::init();

    let peripherals = embassy_rp::init(Default::default());

    let display = {
        let lcd_cs = peripherals.PIN_10;
        let lcd_scl = peripherals.PIN_11;
        let lcd_sio0 = peripherals.PIN_12;
        let lcd_si1 = peripherals.PIN_13;
        let lcd_si2 = peripherals.PIN_14;
        let lcd_si3 = peripherals.PIN_15;
        let lcd_reset = peripherals.PIN_16;
        let lcd_te = peripherals.PIN_17;

        let mut config = spi::Config::default();
        // CO5300 is good for 50MHz but the RP2350 PIO caps out at 150MHz
        config.frequency = 150000000 / 4;

        let pio::Pio {
            mut common, sm0, ..
        } = pio::Pio::new(peripherals.PIO0, Irqs);

        let lcd_spi = Spi::new(
            &mut common,
            sm0,
            lcd_scl,
            lcd_sio0,
            lcd_si1,
            lcd_si2,
            lcd_si3,
            peripherals.DMA_CH0,
            peripherals.DMA_CH1,
            Irqs,
            config,
        );

        Co5300::new(
            lcd_spi,
            Output::new(lcd_cs, Level::High),
            Output::new(lcd_reset, Level::High),
            Some(Input::new(lcd_te, Pull::Up)),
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
        let mut config = embassy_usb::Config::new(0x1209, 0x5639);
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
        report_descriptor: MuteMagicReport::desc(),
        request_handler: None,
        poll_ms: 60,
        max_packet_size: 64,
        hid_subclass: HidSubclass::No,
        hid_boot_protocol: HidBootProtocol::None,
    };
    let hid = HidReaderWriter::<_, 3, 8>::new(&mut builder, hid_state, hid_config);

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
