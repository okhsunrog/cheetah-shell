//! Read a completed KMS input fence without waiting on the rendering thread.
//! Linux include/uapi/linux/sync_file.h, SYNC_IOC_FILE_INFO.
use smithay::reexports::rustix::ioctl::{self, Updater, opcode};
use std::os::fd::BorrowedFd;

#[derive(Default, Clone, Copy)]
#[repr(C)]
struct Fence {
    object: [u8; 32],
    driver: [u8; 32],
    status: i32,
    flags: u32,
    timestamp_ns: u64,
}

#[derive(Default)]
#[repr(C)]
struct FileInfo {
    name: [u8; 32],
    status: i32,
    flags: u32,
    count: u32,
    pad: u32,
    fences: u64,
}
const FILE_INFO: ioctl::Opcode = opcode::read_write::<FileInfo>(b'>', 4);
const _: () = assert!(size_of::<FileInfo>() == 56 && size_of::<Fence>() == 80);

fn latest(info: &FileInfo, fences: &[Fence]) -> Option<u64> {
    let entries = fences.get(..info.count as usize)?;
    if info.status != 1 || entries.iter().any(|f| f.status != 1 || f.timestamp_ns == 0) {
        return None;
    }
    entries.iter().map(|f| f.timestamp_ns).max()
}

pub(super) fn completion_us(fd: BorrowedFd<'_>) -> Option<u64> {
    // EGL typically exports one fence. A larger merge can fall back to CPU
    // timing instead of allocating or issuing another ioctl on the flip path.
    let mut fences = [Fence::default(); 4];
    let mut info = FileInfo {
        count: fences.len() as u32,
        fences: fences.as_mut_ptr() as u64,
        ..Default::default()
    };
    // SAFETY: fd is the exported sync_file. Both repr(C) layouts match Linux.
    // The count bounds the kernel write to the live array for this call only.
    unsafe { ioctl::ioctl(fd, Updater::<FILE_INFO, _>::new(&mut info)) }.ok()?;
    Some(latest(&info, &fences)? / 1000)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn merged_fences_require_every_signal() {
        let mut info = FileInfo {
            count: 2,
            status: 1,
            ..Default::default()
        };
        let mut fences = [Fence {
            status: 1,
            timestamp_ns: 90,
            ..Default::default()
        }; 2];
        fences[1].timestamp_ns = 70;
        assert_eq!(latest(&info, &fences), Some(90));
        fences[1].status = 0;
        assert_eq!(latest(&info, &fences), None);
        fences[1].status = 1;
        info.count = 3;
        assert_eq!(latest(&info, &fences), None);
        info.count = 0;
        assert_eq!(latest(&info, &fences), None);
    }

    #[test]
    #[ignore = "requires a local DRM render node in CHEETAH_TEST_RENDER_NODE"]
    fn read_exported_sync_file() {
        use smithay::reexports::drm::{self, control::Device};
        use std::{fs::File, os::fd::AsFd};
        struct Render(File);
        impl AsFd for Render {
            fn as_fd(&self) -> BorrowedFd<'_> {
                self.0.as_fd()
            }
        }
        impl drm::Device for Render {}
        impl Device for Render {}
        let path = std::env::var_os("CHEETAH_TEST_RENDER_NODE").unwrap();
        let dev = Render(File::open(path).unwrap());
        let handle = dev.create_syncobj(true).unwrap();
        let sync = dev.syncobj_to_fd(handle, true).unwrap();
        dev.destroy_syncobj(handle).unwrap();
        let timestamp = completion_us(sync.as_fd()).unwrap();
        assert!(timestamp > 0);
        eprintln!("sync_file timestamp {timestamp} us");
    }
}
