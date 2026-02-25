use core::fmt::Write;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::pipe::Pipe;
use embassy_time::Instant;
use log::{LevelFilter, Metadata, Record};

// Define the pipe capacity. Adjust this based on your RAM and log volume.
const LOG_PIPE_SIZE: usize = 1024;
pub static LOG_PIPE: Pipe<CriticalSectionRawMutex, LOG_PIPE_SIZE> = Pipe::new();

struct PipeLogger;

impl log::Log for PipeLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        // You can add logic here to filter modules or specific levels
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &Record) {
        if self.enabled(record.metadata()) {
            // Use a fixed-size stack buffer for the formatted string.
            // 256 bytes is usually enough for a standard log line.
            let mut buf = heapless::String::<256>::new();

            // Format the log: [LEVEL] message
            // Ignore formatting errors if the string exceeds the buffer size
            let now = Instant::now();
            let secs = now.as_secs();
            let micros = now.as_micros() % 1000000;
            let _ = core::write!(
                &mut buf,
                "[{:5}.{:06}] {} {}\r\n",
                secs,
                micros,
                record.level(),
                record.args()
            );

            let bytes = buf.as_bytes();
            let mut written = 0;

            // Attempt to write the log into the pipe
            while written < bytes.len() {
                // try_write is non-blocking. It writes as much as it can fit.
                match LOG_PIPE.try_write(&bytes[written..]) {
                    Ok(n) => written += n,
                    Err(_) => {
                        // The pipe is full.
                        // We break here and drop the rest of the log to prevent blocking
                        // the system or getting stuck in an infinite loop.
                        break;
                    }
                }
            }
        }
    }

    fn flush(&self) {
        // Not applicable for this pipe architecture
    }
}

static LOGGER: PipeLogger = PipeLogger;

/// Call this once at the start of your main() function
pub fn init() {
    log::set_logger(&LOGGER)
        .map(|()| log::set_max_level(LevelFilter::Debug))
        .unwrap();
}
