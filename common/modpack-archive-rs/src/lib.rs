//! File formats shared by the Modpack V2 launcher and dm-master.
#![forbid(unsafe_code)]

mod directory;
pub mod rdipack3;
pub mod zip_profile;

use std::io::{self, Write};

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn check(condition: bool, message: &'static str) -> io::Result<()> {
    if condition {
        Ok(())
    } else {
        Err(invalid(message))
    }
}

struct Limited<W> {
    inner: W,
    remaining: u64,
}

impl<W: Write> Write for Limited<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        check(
            data.len() as u64 <= self.remaining,
            "archive output limit exceeded",
        )?;
        let n = self.inner.write(data)?;
        self.remaining -= n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
