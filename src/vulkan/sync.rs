//! Fences between Vulkan, GLES, clients and the display, as sync_files.
use smithay::{
    backend::renderer::sync::{Fence, Interrupted},
    reexports::rustix::{
        event::{PollFd, PollFlags, poll},
        ioctl::{self, Setter, Updater, opcode},
        time::Timespec,
    },
};
use std::{
    io,
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
};

fn signaled(fd: BorrowedFd<'_>, forever: bool) -> bool {
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    let now = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    matches!(poll(&mut fds, (!forever).then_some(&now)), Ok(n) if n > 0)
}

/// The end of one submission.
#[derive(Debug)]
pub struct SyncFile(pub OwnedFd);

impl Fence for SyncFile {
    fn is_signaled(&self) -> bool {
        signaled(self.0.as_fd(), false)
    }
    fn wait(&self) -> Result<(), Interrupted> {
        signaled(self.0.as_fd(), true)
            .then_some(())
            .ok_or(Interrupted)
    }
    fn is_exportable(&self) -> bool {
        true
    }
    fn export(&self) -> Option<OwnedFd> {
        self.0.try_clone().ok()
    }
}

// linux/dma-buf.h
#[repr(C)]
struct Sync {
    flags: u32,
    fd: i32,
}
const READ: u32 = 1;
const EXPORT: ioctl::Opcode = opcode::read_write::<Sync>(b'b', 2);
const IMPORT: ioctl::Opcode = opcode::write::<Sync>(b'b', 3);

/// What a reader of the buffer has to wait for: nothing, if its writers are
/// done.
pub fn writers(buffer: BorrowedFd<'_>) -> io::Result<Option<OwnedFd>> {
    let mut sync = Sync {
        flags: READ,
        fd: -1,
    };
    // SAFETY: a DMA-BUF; on success the kernel stores a new descriptor.
    let fd = unsafe {
        ioctl::ioctl(buffer, Updater::<EXPORT, _>::new(&mut sync))?;
        OwnedFd::from_raw_fd(sync.fd)
    };
    Ok((!signaled(fd.as_fd(), false)).then_some(fd))
}

/// Tells later writers of the buffer that a submission still reads it.
pub fn reads(buffer: BorrowedFd<'_>, fence: BorrowedFd<'_>) -> io::Result<()> {
    let sync = Sync {
        flags: READ,
        fd: fence.as_raw_fd(),
    };
    // SAFETY: a DMA-BUF and a sync_file. The kernel keeps its own reference.
    unsafe { ioctl::ioctl(buffer, Setter::<IMPORT, _>::new(sync))? };
    Ok(())
}
