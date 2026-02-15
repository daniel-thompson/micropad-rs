use core::cell::RefCell;
use core::fmt::Write;
use embassy_time::{Duration, Timer};
use embassy_usb::{
    class::cdc_acm::CdcAcmClass,
    driver::{Driver, EndpointError},
};
use nut_shell::{
    AccessLevel, CliError, CommandHandler, CommandKind, CommandMeta, DefaultConfig, Directory,
    Node, Response, Shell, io::CharIo,
};

#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, AccessLevel)]
pub enum PadAccessLevel {
    User = 0,
    Admin = 1,
}

pub struct PadHandler {}

impl PadHandler {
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

struct OutputBuffer {
    buf: RefCell<heapless::Vec<u8, 512>>,
}

impl OutputBuffer {
    fn new() -> Self {
        Self {
            buf: RefCell::new(heapless::Vec::new()),
        }
    }

    async fn flush<'c, C: Driver<'c>>(
        &self,
        cdcacm: &mut CdcAcmClass<'c, C>,
    ) -> Result<(), EndpointError> {
        let mut buf = self.buf.borrow_mut();
        if !buf.is_empty() {
            let mut offset = 0;
            while offset < buf.len() {
                let chunk_size = (buf.len() - offset).min(64);
                let chunk = &buf[offset..offset + chunk_size];
                cdcacm.write_packet(chunk).await?;
                offset += chunk_size;
            }
            buf.clear();
        }

        Ok(())
    }
}

impl CharIo for &OutputBuffer {
    type Error = ();

    fn get_char(&mut self) -> Result<Option<char>, Self::Error> {
        // Should never be called for async
        Err(())
    }

    fn put_char(&mut self, c: char) -> Result<(), Self::Error> {
        self.buf.borrow_mut().push(c as u8).map_err(|_| ())
    }

    fn write_str(&mut self, s: &str) -> Result<(), Self::Error> {
        let mut buf = self.buf.borrow_mut();
        for c in s.bytes() {
            buf.push(c).map_err(|_| ())?;
        }
        Ok(())
    }
}

pub async fn handle_connection<'c, C: Driver<'c>>(
    cdcacm: &mut CdcAcmClass<'c, C>,
) -> Result<(), EndpointError> {
    let output_buffer = OutputBuffer::new();

    let mut usb_buf = [0u8; 64];
    let handler = PadHandler {};
    let mut shell: Shell<PadAccessLevel, &OutputBuffer, PadHandler, DefaultConfig> =
        Shell::new(&ROOT, handler, &output_buffer);

    shell.activate().ok();

    // Wait for there to be someone listening to us!
    let mut len = cdcacm.read_packet(&mut usb_buf).await?;
    output_buffer.flush(cdcacm).await?;

    loop {
        let input = &usb_buf[0..len];

        for &c in input {
            if shell.process_char_async(c as char).await.is_err() {
                cdcacm
                    .write_packet(b"Error whilst processing character (overflow?)\r\n")
                    .await?;
            };
            output_buffer.flush(cdcacm).await?;
        }

        len = cdcacm.read_packet(&mut usb_buf).await?;
    }
}
