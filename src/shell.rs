use core::fmt::Write;
use embassy_time::{Duration, Timer};
use embassy_usb::{
    class::cdc_acm::CdcAcmClass,
    driver::{Driver, EndpointError},
};
use nut_shell::{
    AccessLevel, CliError, CommandHandler, CommandKind, CommandMeta, DefaultConfig, Directory,
    Node, Response, Shell,
};

use crate::io::{CdcAcmClassExt, OutputBuffer};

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
        Ok(Response::success(&msg).indented())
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

pub const CMD_DELAY: CommandMeta<PadAccessLevel> = CommandMeta {
    id: "system_delay",
    name: "delay",
    description: "Async delay demonstration (seconds)",
    access_level: PadAccessLevel::User,
    kind: CommandKind::Async,
    min_args: 1,
    max_args: 1,
};

const SYSTEM_DIR: Directory<PadAccessLevel> = Directory {
    name: "system",
    children: &[Node::Command(&CMD_INFO)],
    access_level: PadAccessLevel::User,
};

pub const ROOT: Directory<PadAccessLevel> = Directory {
    name: "/",
    children: &[Node::Directory(&SYSTEM_DIR), Node::Command(&CMD_DELAY)],
    access_level: PadAccessLevel::User,
};

impl CommandHandler<DefaultConfig> for PadHandler {
    fn execute_sync(&self, id: &str, _args: &[&str]) -> Result<Response<DefaultConfig>, CliError> {
        match id {
            "system_info" => self.system_info(),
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
            _ => Err(CliError::CommandNotFound),
        }
    }
}

pub async fn handle_connection<'c, C: Driver<'c>>(
    cdcacm: &mut CdcAcmClass<'c, C>,
) -> Result<(), EndpointError> {
    let mut input_buffer = [0u8; 64];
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

        input = cdcacm.read(&mut input_buffer).await?;
    }
}
