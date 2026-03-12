use core::fmt::Write;
use embassy_futures::select::{Either, select};
use embassy_rp::{otp, rom_data::reset_to_usb_boot};
use embassy_time::{Duration, Timer};
use embassy_usb::{
    class::cdc_acm::CdcAcmClass,
    driver::{Driver, EndpointError},
};
use nut_shell::{
    AccessLevel, CliError, CommandHandler, CommandKind, CommandMeta, DefaultConfig, Directory,
    Node, Response, Shell,
};

use crate::{
    DISPLAY_QUEUE, DisplayAction,
    io::{CdcAcmClassExt, OutputBuffer},
    logger::LOG_PIPE,
};

#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, AccessLevel)]
pub enum PadAccessLevel {
    User = 0,
    Admin = 1,
}

pub struct PadHandler {}

impl PadHandler {
    fn new() -> Self {
        Self {}
    }

    fn system_info(&self) -> Result<Response<DefaultConfig>, CliError> {
        let mut msg = heapless::String::<128>::new();
        write!(msg, "Device: Raspberry Pi Pico 2\r\n").ok();
        write!(msg, "Chip: RP2350\r\n").ok();
        write!(msg, "ID: {:16x}\r\n", otp::get_chipid().unwrap_or(0)).ok();
        Ok(Response::success(&msg).indented())
    }

    fn system_bootloader(&self) -> Result<Response<DefaultConfig>, CliError> {
        reset_to_usb_boot(0, 0);
        Err(CliError::IoError)
    }

    fn log_level(&self, args: &[&str]) -> Result<Response<DefaultConfig>, CliError> {
        let level = args[0];
        if level == "off" {
            log::set_max_level(log::LevelFilter::Off);
        } else if level == "error" {
            log::set_max_level(log::LevelFilter::Error);
        } else if level == "warn" {
            log::set_max_level(log::LevelFilter::Warn);
        } else if level == "info" {
            log::set_max_level(log::LevelFilter::Info);
        } else if level == "debug" {
            log::set_max_level(log::LevelFilter::Debug);
        } else if level == "trace" {
            log::set_max_level(log::LevelFilter::Trace);
        } else if level == "" {
            let mut msg = heapless::String::<128>::new();
            write!(
                msg,
                "Bad log level: must be off/error/warn/info/debug/trace\r\n"
            )
            .ok();
            return Err(CliError::CommandFailed(msg));
        }

        Ok(Response::success(""))
    }
}

pub const CMD_INFO: CommandMeta<PadAccessLevel> = CommandMeta {
    id: "system_info",
    name: "info",
    description: "Show device information",
    access_level: PadAccessLevel::User,
    kind: CommandKind::Sync,
    min_args: 0,
    max_args: 0,
};

pub const CMD_BOOTLOADER: CommandMeta<PadAccessLevel> = CommandMeta {
    id: "system_bootloader",
    name: "bootloader",
    description: "Reboot into the USB bootloader",
    access_level: PadAccessLevel::User,
    kind: CommandKind::Sync,
    min_args: 0,
    max_args: 0,
};

pub const CMD_DELAY: CommandMeta<PadAccessLevel> = CommandMeta {
    id: "system_delay",
    name: "delay",
    description: "Async delay demonstration (seconds)",
    access_level: PadAccessLevel::User,
    kind: CommandKind::Async,
    min_args: 1,
    max_args: 1,
};

pub const CMD_LOGLEVEL: CommandMeta<PadAccessLevel> = CommandMeta {
    id: "system_loglevel",
    name: "loglevel",
    description: "Set the system-wide log level",
    access_level: PadAccessLevel::User,
    kind: CommandKind::Sync,
    min_args: 1,
    max_args: 1,
};

const SYSTEM_DIR: Directory<PadAccessLevel> = Directory {
    name: "system",
    children: &[Node::Command(&CMD_INFO), Node::Command(&CMD_BOOTLOADER)],
    access_level: PadAccessLevel::User,
};

pub const CMD_TEST_BENCH: CommandMeta<PadAccessLevel> = CommandMeta {
    id: "test_bench",
    name: "benchmark",
    description: "Run a display drawing benchmark",
    access_level: PadAccessLevel::User,
    kind: CommandKind::Async,
    min_args: 0,
    max_args: 0,
};

pub const CMD_TEST_TEAR: CommandMeta<PadAccessLevel> = CommandMeta {
    id: "test_tear",
    name: "tear",
    description: "Run a display tear test",
    access_level: PadAccessLevel::User,
    kind: CommandKind::Async,
    min_args: 0,
    max_args: 0,
};

const TEST_DIR: Directory<PadAccessLevel> = Directory {
    name: "test",
    children: &[
        Node::Command(&CMD_TEST_BENCH),
        Node::Command(&CMD_TEST_TEAR),
    ],
    access_level: PadAccessLevel::User,
};

pub const ROOT: Directory<PadAccessLevel> = Directory {
    name: "/",
    children: &[
        Node::Directory(&SYSTEM_DIR),
        Node::Directory(&TEST_DIR),
        Node::Command(&CMD_DELAY),
        Node::Command(&CMD_LOGLEVEL),
    ],
    access_level: PadAccessLevel::User,
};

impl CommandHandler<DefaultConfig> for PadHandler {
    fn execute_sync(&self, id: &str, args: &[&str]) -> Result<Response<DefaultConfig>, CliError> {
        match id {
            "system_info" => self.system_info(),
            "system_bootloader" => self.system_bootloader(),
            "system_loglevel" => self.log_level(args),
            _ => Err(CliError::CommandNotFound),
        }
    }

    async fn execute_async(
        &self,
        id: &str,
        args: &[&str],
    ) -> Result<Response<DefaultConfig>, CliError> {
        match id {
            "system_delay" => {
                // Parse delay duration
                let seconds = args[0].parse::<u64>().map_err(|_| {
                    let mut expected = heapless::String::<32>::new();
                    expected.push_str("positive integer").ok();
                    CliError::InvalidArgumentFormat {
                        arg_index: 0,
                        expected,
                    }
                })?;

                if seconds > 60 {
                    let mut msg = heapless::String::<128>::new();
                    write!(msg, "Maximum delay is 60 seconds").ok();
                    return Err(CliError::CommandFailed(msg));
                }

                // Async delay using Embassy timer
                Timer::after(Duration::from_secs(seconds)).await;

                let mut msg = heapless::String::<64>::new();
                write!(msg, "Delayed for {} second(s)", seconds).ok();
                Ok(Response::success(&msg).indented().indented())
            }
            "test_bench" => {
                DISPLAY_QUEUE.send(DisplayAction::Benchmark).await;
                Ok(Response::success(""))
            }
            "test_tear" => {
                let mut color = 0xe000;
                for _ in 0..250 {
                    DISPLAY_QUEUE.send(DisplayAction::Solid(color)).await;
                    color = (color >> 15) | (color << 1);
                }
                Ok(Response::success(""))
            }
            _ => Err(CliError::CommandNotFound),
        }
    }
}

pub async fn handle_connection<'c, C: Driver<'c>>(
    cdcacm: &mut CdcAcmClass<'c, C>,
) -> Result<(), EndpointError> {
    let mut input_buffer = [0u8; 64];
    let mut log_buffer = [0u8; 64];
    let output_buffer = OutputBuffer::new();

    // Wait for there to be someone ready to listen to us...
    let mut input = cdcacm.read(&mut input_buffer).await?;

    let mut shell: Shell<PadAccessLevel, &OutputBuffer, PadHandler, DefaultConfig> =
        Shell::new(&ROOT, PadHandler::new(), &output_buffer);
    shell.activate().ok();
    output_buffer
        .flush(async |buf| cdcacm.write_all(buf).await)
        .await?;

    loop {
        for &c in input {
            if shell.process_char_async(c as char).await.is_err() {
                cdcacm
                    .write_packet(b"Error whilst processing character (overflow?)\r\n")
                    .await?;
            };
            output_buffer
                .flush(async |buf| cdcacm.write_all(buf).await)
                .await?;
        }

        input = loop {
            match select(
                cdcacm.read(&mut input_buffer),
                LOG_PIPE.read(&mut log_buffer),
            )
            .await
            {
                Either::First(input) => {
                    // receiving characters sends us around the outer loop to
                    // handle them
                    break input;
                }
                Either::Second(n) => {
                    // characters in LOG_PIPE are handled by the inner loop
                    let buf = &log_buffer[..n];
                    let mut max_len = buf.len() == log_buffer.len();
                    cdcacm.write_packet(buf).await?;

                    loop {
                        let Ok(n) = LOG_PIPE.try_read(&mut log_buffer) else {
                            break;
                        };

                        let buf = &log_buffer[..n];
                        cdcacm.write_packet(buf).await?;
                        max_len = buf.len() == log_buffer.len();
                    }

                    // send an empty packet if needed
                    if max_len {
                        cdcacm.write_packet(&[]).await?;
                    }
                }
            }
        }?;
    }
}
