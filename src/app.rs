use crate::{DISPLAY_QUEUE, DisplayAction, EVENT_QUEUE, Event, HID_QUEUE, hid::MuteMagicReport};

#[embassy_executor::task]
pub async fn application_task() {
    let mut prev_pressed = false;
    loop {
        match EVENT_QUEUE.receive().await {
            Event::Touch(points) => {
                let pressed = points.len() >= 1;

                if pressed != prev_pressed {
                    let report = if pressed {
                        MuteMagicReport::press()
                    } else {
                        MuteMagicReport::release()
                    };

                    let result = HID_QUEUE.try_send(report);
                    if let Err(err) = result {
                        log::warn!("HID_QUEUE overflow, failed to send: {err:?}");
                    }
                }
                prev_pressed = pressed;
            }

            Event::MuteMode(mute_command) => {
                let color = mute_command.color();
                let pulse = mute_command.pulse();

                let result = DISPLAY_QUEUE.try_send(if color == 0 {
                    DisplayAction::Off
                } else if pulse {
                    DisplayAction::Pulse(color)
                } else {
                    DisplayAction::Solid(color)
                });

                if let Err(err) = result {
                    log::warn!("DISPLAY_QUEUE overflow, failed to send: {err:?}");
                }
            }
        }
    }
}
