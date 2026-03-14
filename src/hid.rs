use embassy_futures::join::join;
use embassy_rp::{peripherals::USB, usb::Driver};
use embassy_time::Timer;
use embassy_usb::{
    class::hid::{
        Config as HidConfig, HidBootProtocol, HidProtocolMode, HidReaderWriter, HidSubclass,
        ReportId, RequestHandler,
    },
    control::OutResponse,
};
use usbd_hid::descriptor::{AsInputReport, SerializedDescriptor, generator_prelude::*};

use crate::{DISPLAY_QUEUE, DisplayAction, EVENT_QUEUE, Event};

#[derive(Debug)]
struct HidRequestHandler<F: Fn(ReportId, &[u8])> {
    set_report_fn: F,
}

impl<F: Fn(ReportId, &[u8])> HidRequestHandler<F> {
    pub fn new(set_report_fn: F) -> Self {
        Self { set_report_fn }
    }
}

impl<F: Fn(ReportId, &[u8])> RequestHandler for HidRequestHandler<F> {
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

pub fn custom_config_new() -> HidConfig<'static> {
    HidConfig {
        report_descriptor: MuteMagicReport::desc(),
        request_handler: None,
        poll_ms: 60,
        max_packet_size: 64,
        hid_subclass: HidSubclass::No,
        hid_boot_protocol: HidBootProtocol::None,
    }
}

/// Handle HID events
///
/// The maximum length of the input and output messages are 3 and 8
/// respectively.
#[embassy_executor::task]
pub async fn custom_task(hid: HidReaderWriter<'static, Driver<'static, USB>, 3, 8>) -> ! {
    let mut request_handler = HidRequestHandler::new(|_id, data| {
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
