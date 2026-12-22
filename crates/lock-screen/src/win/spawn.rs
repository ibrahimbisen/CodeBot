use std::ffi::c_void;
use std::fs::File;
use std::os::windows::io::{FromRawHandle, RawHandle};
use std::path::Path;

use windows::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation};
use windows::Win32::Security::{
    CreateRestrictedToken, DISABLE_MAX_PRIVILEGE, DuplicateTokenEx, SECURITY_ATTRIBUTES, SecurityImpersonation, SetTokenInformation, TOKEN_ALL_ACCESS, TokenPrimary, TokenSessionId,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CreateProcessAsUserW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcessToken, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW,
    TerminateProcess, UpdateProcThreadAttribute,
};
use windows::core::{PCWSTR, PWSTR, Result};

use super::{Handle, wide};

const DESKTOP: &str = r"winsta0\Winlogon";
const PIPE_BYTES: u32 = 256 * 1024;

pub(crate) struct Helper {
    pub to: File,
    pub from: Option<File>,
    process: Handle,
    _job: Handle,
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = unsafe { TerminateProcess(self.process.0, 0) };
    }
}

fn file_of(handle: Handle) -> File {
    let raw = handle.0.0 as RawHandle;
    std::mem::forget(handle);
    unsafe { File::from_raw_handle(raw) }
}

fn pipe_pair() -> Result<(Handle, Handle)> {
    let attributes = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: std::ptr::null_mut(), bInheritHandle: true.into() };
    let (mut read, mut write) = (HANDLE::default(), HANDLE::default());
    unsafe { CreatePipe(&mut read, &mut write, Some(&attributes), PIPE_BYTES) }?;
    Ok((Handle(read), Handle(write)))
}

fn keep_here(handle: &Handle) -> Result<()> {
    unsafe { SetHandleInformation(handle.0, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)) }
}

fn token_for(session: u32) -> Result<Handle> {
    let mut own = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own) }?;
    let own = Handle(own);
    let mut moved = HANDLE::default();
    unsafe { DuplicateTokenEx(own.0, TOKEN_ALL_ACCESS, None, SecurityImpersonation, TokenPrimary, &mut moved) }?;
    let moved = Handle(moved);
    unsafe { SetTokenInformation(moved.0, TokenSessionId, (&raw const session).cast(), size_of::<u32>() as u32) }?;
    let mut plain = HANDLE::default();
    unsafe { CreateRestrictedToken(moved.0, DISABLE_MAX_PRIVILEGE, None, None, None, &mut plain) }?;
    Ok(Handle(plain))
}

fn closing_job() -> Result<Handle> {
    let job = Handle(unsafe { CreateJobObjectW(None, PCWSTR::null()) }?);
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    unsafe { SetInformationJobObject(job.0, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32) }?;
    Ok(job)
}

pub(crate) fn start(program: &Path, session: u32) -> Result<Helper> {
    let token = token_for(session)?;
    let job = closing_job()?;
    let (helper_reads, we_write) = pipe_pair()?;
    let (we_read, helper_writes) = pipe_pair()?;
    keep_here(&we_write)?;
    keep_here(&we_read)?;

    let mut length = 0usize;
    let _ = unsafe { InitializeProcThreadAttributeList(None, 1, None, &mut length) };
    let mut space = vec![0u64; length.div_ceil(8)];
    let list = LPPROC_THREAD_ATTRIBUTE_LIST(space.as_mut_ptr().cast::<c_void>());
    unsafe { InitializeProcThreadAttributeList(Some(list), 1, None, &mut length) }?;
    let passed = [helper_reads.0, helper_writes.0];
    let updated = unsafe { UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize, Some(passed.as_ptr().cast()), size_of_val(&passed), None, None) };

    let mut desktop = wide(DESKTOP);
    let application = wide(&program.to_string_lossy());
    let mut line = wide(&format!("\"{}\" desktop", program.display()));
    let startup = STARTUPINFOEXW {
        StartupInfo: STARTUPINFOW {
            cb: size_of::<STARTUPINFOEXW>() as u32,
            lpDesktop: PWSTR(desktop.as_mut_ptr()),
            dwFlags: STARTF_USESTDHANDLES,
            hStdInput: helper_reads.0,
            hStdOutput: helper_writes.0,
            ..Default::default()
        },
        lpAttributeList: list,
    };
    let mut made = PROCESS_INFORMATION::default();
    let started = updated.and_then(|()| unsafe {
        CreateProcessAsUserW(
            Some(token.0),
            PCWSTR(application.as_ptr()),
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            true,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW | CREATE_SUSPENDED,
            None,
            PCWSTR::null(),
            &startup.StartupInfo,
            &mut made,
        )
    });
    unsafe { DeleteProcThreadAttributeList(list) };
    started?;
    let thread = Handle(made.hThread);
    let helper = Helper { to: file_of(we_write), from: Some(file_of(we_read)), process: Handle(made.hProcess), _job: job };
    unsafe { AssignProcessToJobObject(helper._job.0, helper.process.0) }?;
    unsafe { ResumeThread(thread.0) };
    Ok(helper)
}
