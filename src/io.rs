use core::cell::RefCell;

use embassy_usb::{
    class::cdc_acm::CdcAcmClass,
    driver::{Driver, EndpointError},
};
use nut_shell::CharIo;

/// An extension trait that provides a higher-level interface to CdcAcmClass
pub trait CdcAcmClassExt {
    /// Read a single packet into the supplied buffer
    async fn read<'a>(&mut self, buf: &'a mut [u8]) -> Result<&'a [u8], EndpointError>;

    /// Write a buffer, issuing multiple packets if required
    async fn write_all(&mut self, buf: &[u8]) -> Result<(), EndpointError>;
}

impl<'d, D: Driver<'d>> CdcAcmClassExt for CdcAcmClass<'d, D> {
    async fn read<'a>(&mut self, buf: &'a mut [u8]) -> Result<&'a [u8], EndpointError> {
        let len = self.read_packet(buf).await?;
        Ok(&buf[0..len])
    }

    async fn write_all(&mut self, buf: &[u8]) -> Result<(), EndpointError> {
        let max_packet_size = self.max_packet_size() as usize;
        let mut offset = 0;
        let mut chunk_size = 0;

        while offset < buf.len() {
            chunk_size = (buf.len() - offset).min(max_packet_size);
            let chunk = &buf[offset..offset + chunk_size];
            self.write_packet(chunk).await?;
            offset += chunk_size;
        }

        // USB bulk transactions must be terminated with a packet that is
        // shorter than max size otherwise it will not be processed by the host
        if chunk_size == max_packet_size {
            self.write_packet(b"").await?;
        }

        Ok(())
    }
}

pub struct OutputBuffer {
    buf: RefCell<heapless::Vec<u8, 512>>,
}

impl OutputBuffer {
    pub fn new() -> Self {
        Self {
            buf: RefCell::new(heapless::Vec::new()),
        }
    }

    pub async fn flush<E>(
        &self,
        mut write: impl AsyncFnMut(&[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        let mut buf = self.buf.borrow_mut();
        if !buf.is_empty() {
            write(&buf).await?;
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
