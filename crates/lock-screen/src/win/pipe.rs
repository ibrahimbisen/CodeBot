use std::io::{Error, ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::{ERROR_IO_PENDING, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};

use super::Handle;

const LARGEST_PIECE: usize = 64 * 1024;

pub(crate) fn event(manual: bool) -> Result<Handle, Error> {
    unsafe { CreateEventW(None, manual, false, None) }.map(Handle).map_err(|error| Error::other(error.message()))
}

pub(crate) struct Pipe {
    handle: Handle,
    stop: Handle,
    stopped: AtomicBool,
}

impl Pipe {
    pub fn new(handle: Handle) -> Result<Self, Error> {
        Ok(Self { handle, stop: event(true)?, stopped: AtomicBool::new(false) })
    }

    pub fn raw(&self) -> HANDLE {
        self.handle.0
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        let _ = unsafe { SetEvent(self.stop.0) };
    }

    pub fn wait(&self, patience: Option<Duration>, start: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>) -> Result<usize, Error> {
        if self.stopped.load(Ordering::SeqCst) {
            return Err(ErrorKind::ConnectionAborted.into());
        }
        let done = event(true)?;
        let mut state = OVERLAPPED { hEvent: done.0, ..Default::default() };
        let started = start(&mut state);
        let mut ended = None;
        if let Err(error) = started {
            if error.code() != ERROR_IO_PENDING.to_hresult() {
                return Err(Error::from_raw_os_error(error.code().0 & 0xFFFF));
            }
            let limit = patience.map_or(INFINITE, |patience| patience.as_millis() as u32);
            let waited = unsafe { WaitForMultipleObjects(&[done.0, self.stop.0], false, limit) };
            if waited != WAIT_OBJECT_0 {
                let _ = unsafe { CancelIoEx(self.handle.0, Some(&state)) };
                ended = Some(if self.stopped.load(Ordering::SeqCst) { ErrorKind::ConnectionAborted } else { ErrorKind::TimedOut });
            }
        }
        let mut moved = 0u32;
        let result = unsafe { GetOverlappedResult(self.handle.0, &state, &mut moved, true) };
        match (result, ended) {
            (Ok(()), _) => Ok(moved as usize),
            (Err(_), Some(kind)) => Err(kind.into()),
            (Err(error), None) => Err(Error::from_raw_os_error(error.code().0 & 0xFFFF)),
        }
    }

    pub fn reader(&self, patience: Option<Duration>) -> PipeReader<'_> {
        PipeReader { pipe: self, patience }
    }

    pub fn writer(&self, patience: Duration) -> PipeWriter<'_> {
        PipeWriter { pipe: self, patience }
    }
}

pub(crate) struct PipeReader<'a> {
    pipe: &'a Pipe,
    patience: Option<Duration>,
}

impl Read for PipeReader<'_> {
    fn read(&mut self, into: &mut [u8]) -> Result<usize, Error> {
        if into.is_empty() {
            return Ok(0);
        }
        let length = into.len().min(LARGEST_PIECE);
        let handle = self.pipe.raw();
        self.pipe.wait(self.patience, |state| unsafe { ReadFile(handle, Some(&mut into[..length]), None, Some(state)) })
    }
}

pub(crate) struct PipeWriter<'a> {
    pipe: &'a Pipe,
    patience: Duration,
}

impl Write for PipeWriter<'_> {
    fn write(&mut self, from: &[u8]) -> Result<usize, Error> {
        if from.is_empty() {
            return Ok(0);
        }
        let length = from.len().min(LARGEST_PIECE);
        let handle = self.pipe.raw();
        self.pipe.wait(Some(self.patience), |state| unsafe { WriteFile(handle, Some(&from[..length]), None, Some(state)) })
    }

    fn flush(&mut self) -> Result<(), Error> {
        Ok(())
    }
}
