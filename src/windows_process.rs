use std::{
    io,
    os::windows::{
        io::{AsRawHandle, OwnedHandle},
        process::CommandExt,
    },
    process::{Child, Command},
};
pub trait ProcessGroup {
    fn process_group(&mut self, group: i32) -> &mut Self;
}
impl ProcessGroup for Command {
    fn process_group(&mut self, group: i32) -> &mut Self {
        debug_assert_eq!(group, 0);
        self.creation_flags(0x200)
    }
}

pub struct Process {
    pub child: Child,
    job: OwnedHandle,
}
impl Process {
    pub fn new(mut child: Child) -> io::Result<Self> {
        match crate::sandbox::windows::job(&child) {
            Ok(job) => Ok(Self { child, job }),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(error)
            }
        }
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::System::JobObjects::TerminateJobObject(self.job.as_raw_handle(), 1);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct Pipe<T>(pub T);
impl<T: io::Read + AsRawHandle> io::Read for Pipe<T> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        read_available(&mut self.0, buffer)
    }
}

pub fn read_available(
    pipe: &mut (impl io::Read + AsRawHandle),
    buffer: &mut [u8],
) -> io::Result<usize> {
    use std::ptr::null_mut;
    let mut available = 0;
    // Peek before reading so a silent child cannot block cancellation or deadlines.
    if unsafe {
        windows_sys::Win32::System::Pipes::PeekNamedPipe(
            pipe.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut available,
            null_mut(),
        )
    } == 0
    {
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::BrokenPipe {
            return Ok(0);
        }
        return Err(err);
    }
    if available == 0 {
        return Err(io::ErrorKind::WouldBlock.into());
    }
    let n = buffer.len().min(available as usize);
    pipe.read(&mut buffer[..n])
}
