use std::io::Error;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, ERROR_SERVICE_ALREADY_RUNNING, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT};
use windows::Win32::Security::{OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_NONE, FILE_WRITE_DATA, OPEN_EXISTING, READ_CONTROL, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT, SYNCHRONIZE,
};
use windows::Win32::System::Services::{CloseServiceHandle, OpenSCManagerW, OpenServiceW, SC_MANAGER_CONNECT, SERVICE_START, StartServiceW};
use windows::core::PCWSTR;

use super::people::sid_text;
use super::pipe::Pipe;
use super::{Handle, code_of, wide};
use crate::protocol::{Answer, Command, VERSION};
use crate::rules::{PIPE_NAME, Refusal, SERVICE_NAME, SYSTEM_SID};

const START_PATIENCE: Duration = Duration::from_secs(6);
const ANSWER_PATIENCE: Duration = Duration::from_secs(10);
const WRITE_PATIENCE: Duration = Duration::from_secs(5);
const PAUSE: Duration = Duration::from_millis(50);
const RESTART_PATIENCE: Duration = Duration::from_secs(20);
const RESTART_PAUSE: Duration = Duration::from_millis(300);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    NotInstalled,
    FalseService,
    Refused(Refusal),
    Broken(String),
}

pub struct Link {
    pipe: Pipe,
    writing: Mutex<()>,
}

fn start_service() -> Result<(), Failure> {
    let name = wide(SERVICE_NAME);
    unsafe {
        let manager = OpenSCManagerW(None, None, SC_MANAGER_CONNECT).map_err(|error| Failure::Broken(code_of(&error)))?;
        let service = OpenServiceW(manager, PCWSTR(name.as_ptr()), SERVICE_START);
        let _ = CloseServiceHandle(manager);
        let service = service.map_err(|_| Failure::NotInstalled)?;
        let started = StartServiceW(service, None);
        let _ = CloseServiceHandle(service);
        match started {
            Err(error) if error.code() != ERROR_SERVICE_ALREADY_RUNNING.to_hresult() => Err(Failure::Broken(code_of(&error))),
            _ => Ok(()),
        }
    }
}

fn belongs_to_system(pipe: &Handle) -> bool {
    let mut owner = PSID::default();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    let read = unsafe { GetSecurityInfo(pipe.0, SE_KERNEL_OBJECT, OWNER_SECURITY_INFORMATION, Some(&mut owner), None, None, None, Some(&mut descriptor)) };
    let found = if read.is_ok() { sid_text(owner) } else { None };
    if !descriptor.0.is_null() {
        let _ = unsafe { LocalFree(Some(HLOCAL(descriptor.0))) };
    }
    found.as_deref() == Some(SYSTEM_SID)
}

fn broken(error: Error) -> Failure {
    Failure::Broken(error.kind().to_string())
}

impl Link {
    pub fn open() -> Result<Self, Failure> {
        let until = Instant::now() + RESTART_PATIENCE;
        let mut restarting = false;
        loop {
            match Self::try_open() {
                Err(Failure::Refused(Refusal::Restarting)) => restarting = true,
                Err(Failure::Broken(_)) if restarting => {}
                other => return other,
            }
            if Instant::now() >= until {
                return Err(Failure::Refused(Refusal::Restarting));
            }
            std::thread::sleep(RESTART_PAUSE);
        }
    }

    fn try_open() -> Result<Self, Failure> {
        start_service()?;
        let name = wide(PIPE_NAME);
        let access = FILE_READ_DATA.0 | FILE_WRITE_DATA.0 | FILE_READ_ATTRIBUTES.0 | READ_CONTROL.0 | SYNCHRONIZE.0;
        let until = Instant::now() + START_PATIENCE;
        let handle = loop {
            let opened = unsafe {
                CreateFileW(PCWSTR(name.as_ptr()), access, FILE_SHARE_NONE, None, OPEN_EXISTING, FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION, None)
            };
            match opened {
                Ok(handle) => break Handle(handle),
                Err(error) if [ERROR_FILE_NOT_FOUND.to_hresult(), ERROR_PIPE_BUSY.to_hresult()].contains(&error.code()) && Instant::now() < until => std::thread::sleep(PAUSE),
                Err(error) => return Err(Failure::Broken(code_of(&error))),
            }
        };
        if !belongs_to_system(&handle) {
            return Err(Failure::FalseService);
        }
        let link = Self { pipe: Pipe::new(handle).map_err(broken)?, writing: Mutex::default() };
        link.send(&Command::Hello(VERSION))?;
        match Answer::read(&mut link.pipe.reader(Some(ANSWER_PATIENCE))).map_err(broken)? {
            Answer::Ready(VERSION) => Ok(link),
            Answer::Refused(reason) => Err(Failure::Refused(reason)),
            _ => Err(Failure::Refused(Refusal::OtherVersion)),
        }
    }

    fn send(&self, command: &Command) -> Result<(), Failure> {
        let _one = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        command.write(&mut self.pipe.writer(WRITE_PATIENCE)).map_err(broken)
    }

    pub fn watch(&self, display: u16, max_width: u16) -> Result<(), Failure> {
        self.send(&Command::Watch { display, max_width })
    }

    pub fn input(&self, input: &Value) -> Result<(), Failure> {
        let content = serde_json::to_vec(input).unwrap_or_default();
        if crate::protocol::event_of_input(&content).is_none() {
            return Ok(());
        }
        self.send(&Command::Input(content))
    }

    pub fn release(&self) -> Result<(), Failure> {
        self.send(&Command::Release)
    }

    pub fn secure_attention(&self) -> Result<(), Failure> {
        self.send(&Command::SecureAttention)
    }

    pub fn seen(&self) -> Result<(), Failure> {
        self.send(&Command::Seen)
    }

    pub fn next(&self) -> Result<Answer, Failure> {
        Answer::read(&mut self.pipe.reader(None)).map_err(broken)
    }

    pub fn close(&self) {
        self.pipe.stop();
    }
}
