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

/// Buffered I/O adapter for Embassy.
///
/// Implements the deferred flush pattern described in IO_DESIGN.md:
/// - `put_char()` and `write_str()` buffer to memory only
/// - Output is stored in an internal buffer accessed via RefCell
/// - The main async loop reads from transport and flushes buffer to transport
pub struct BufferedCharIo<'a> {
    output_buffer: &'a RefCell<heapless::Vec<u8, 512>>,
}

impl<'a> BufferedCharIo<'a> {
    pub fn new(output_buffer: &'a RefCell<heapless::Vec<u8, 512>>) -> Self {
        Self { output_buffer }
    }
}

impl<'a> CharIo for BufferedCharIo<'a> {
    type Error = ();

    fn get_char(&mut self) -> Result<Option<char>, Self::Error> {
        // Not used in async pattern - read happens externally
        Ok(None)
    }

    fn put_char(&mut self, c: char) -> Result<(), Self::Error> {
        self.output_buffer.borrow_mut().push(c as u8).ok();
        Ok(())
    }

    fn write_str(&mut self, s: &str) -> Result<(), Self::Error> {
        let mut buf = self.output_buffer.borrow_mut();
        for c in s.bytes() {
            buf.push(c).ok();
        }
        Ok(())
    }
}

async fn flush<'c, C: Driver<'c>>(
    output_buffer: &RefCell<heapless::Vec<u8, 512>>,
    cdcacm: &mut CdcAcmClass<'c, C>,
) -> Result<(), EndpointError> {
    if !output_buffer.borrow().is_empty() {
        let mut buf = output_buffer.borrow_mut();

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

pub async fn handle_connection<'c, C: Driver<'c>>(
    cdcacm: &mut CdcAcmClass<'c, C>,
) -> Result<(), EndpointError> {
    let output_buffer = RefCell::<heapless::Vec<u8, 512>>::new(heapless::Vec::new());
    let io = BufferedCharIo::new(&output_buffer);

    let mut usb_buf = [0u8; 64];
    let handler = PadHandler {};
    let mut shell: Shell<PadAccessLevel, BufferedCharIo, PadHandler, DefaultConfig> =
        Shell::new(&ROOT, handler, io);

    shell.activate().ok();

    // Wait for there to be someone listening to us!
    let mut len = cdcacm.read_packet(&mut usb_buf).await?;
    flush(&output_buffer, cdcacm).await?;

    loop {
        let input = &usb_buf[0..len];

        for &c in input {
            let _ = shell.process_char_async(c as char).await;
            flush(&output_buffer, cdcacm).await?;
        }

        len = cdcacm.read_packet(&mut usb_buf).await?;
    }
}
