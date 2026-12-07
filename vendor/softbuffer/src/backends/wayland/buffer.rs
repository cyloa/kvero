use memmap2::MmapMut;
use std::{
    ffi::CStr,
    fs::File,
    os::unix::prelude::{AsFd, AsRawFd},
    slice,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use wayland_client::{
    protocol::{wl_buffer, wl_shm, wl_shm_pool, wl_surface},
    Connection, Dispatch, QueueHandle,
};

use super::State;

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn create_memfile() -> File {
    use rustix::fs::{MemfdFlags, SealFlags};

    let name = unsafe { CStr::from_bytes_with_nul_unchecked("softbuffer\0".as_bytes()) };
    let fd = rustix::fs::memfd_create(name, MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)
        .expect("Failed to create memfd to store buffer.");
    rustix::fs::fcntl_add_seals(&fd, SealFlags::SHRINK | SealFlags::SEAL)
        .expect("Failed to seal memfd.");
    File::from(fd)
}

#[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
fn create_memfile() -> File {
    use rustix::{fs::Mode, io::Errno, shm::OFlags};
    use std::iter;

    // Use a cached RNG to avoid hammering the thread local.
    let mut rng = fastrand::Rng::new();

    for _ in 0..=4 {
        let mut name = String::from("softbuffer-");
        name.extend(iter::repeat_with(|| rng.alphanumeric()).take(7));
        name.push('\0');

        let name = unsafe { CStr::from_bytes_with_nul_unchecked(name.as_bytes()) };
        // `CLOEXEC` is implied with `shm_open`
        let fd = rustix::shm::open(
            name,
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL,
            Mode::RWXU,
        );
        if !matches!(fd, Err(Errno::EXIST)) {
            let fd = fd.expect("Failed to create POSIX shm to store buffer.");
            let _ = rustix::shm::unlink(name);
            return File::from(fd);
        }
    }

    panic!("Failed to generate non-existent shm name")
}

// Kvero: the pool is the buffer's size rounded up to a whole page, not to a power of two,
// which could take up to twice the memory. `None` when it is more than a pool can be (its size
// is an i32 in the protocol): unchecked, that wrapped to a small pool for a huge buffer.
pub(super) fn get_pool_size(width: i32, height: i32) -> Option<i32> {
    const PAGE: i32 = 4096;
    let bytes = width.checked_mul(4)?.checked_mul(height)?;
    Some(bytes.checked_add(PAGE - 1)? / PAGE * PAGE)
}

// Kvero: a pool is replaced by a smaller one only when it is well over what the buffer
// needs, by half that again and by at least 2 MiB. Replacing it on every smaller size made a
// new memfd and pool on each frame of a resize drag; within this slack the pool is reused, and
// the idle give-back (`forget`) frees the pages a smaller buffer leaves untouched anyway.
const SHRINK_SLACK: i32 = 2 << 20;

fn shrinks(pool_size: i32, size: i32) -> bool {
    pool_size - size > (size / 2).max(SHRINK_SLACK)
}

unsafe fn map_file(file: &File) -> MmapMut {
    unsafe { MmapMut::map_mut(file.as_raw_fd()).expect("Failed to map shared memory") }
}

#[derive(Debug)]
pub(super) struct WaylandBuffer {
    qh: QueueHandle<State>,
    pool_shm: wl_shm::WlShm,
    tempfile: File,
    map: MmapMut,
    pool: wl_shm_pool::WlShmPool,
    pool_size: i32,
    buffer: wl_buffer::WlBuffer,
    pub width: i32,
    pub height: i32,
    released: Arc<AtomicBool>,
    pub age: u8,
}

impl WaylandBuffer {
    pub fn new(shm: &wl_shm::WlShm, width: i32, height: i32, qh: &QueueHandle<State>) -> Self {
        // Calculate size to use for shm pool
        let pool_size = get_pool_size(width, height).expect("Buffer size out of range");

        // Create an `mmap` shared memory
        let tempfile = create_memfile();
        tempfile.set_len(pool_size as u64).expect("Failed to size shared memory");
        let map = unsafe { map_file(&tempfile) };

        // Create wayland shm pool and buffer
        let pool = shm.create_pool(tempfile.as_fd(), pool_size, qh, ());
        let released = Arc::new(AtomicBool::new(true));
        let buffer = pool.create_buffer(
            0,
            width,
            height,
            width * 4,
            wl_shm::Format::Xrgb8888,
            qh,
            released.clone(),
        );

        Self {
            qh: qh.clone(),
            pool_shm: shm.clone(),
            map,
            tempfile,
            pool,
            pool_size,
            buffer,
            width,
            height,
            released,
            age: 0,
        }
    }

    pub fn resize(&mut self, width: i32, height: i32) {
        // If size is the same, there's nothing to do
        if self.width != width || self.height != height {
            let size = get_pool_size(width, height).expect("Buffer size out of range");
            if shrinks(self.pool_size, size) {
                // Kvero: a smaller window gets a new, smaller pool. A pool can't shrink (the
                // memfd is sealed against it, and wl_shm_pool only grows), so a window that was
                // once large would otherwise keep that memory until it closes. Kvero: only
                // when it is well over the size (see `shrinks`).
                *self = Self::new(&self.pool_shm, width, height, &self.qh);
                return;
            }

            // Destroy old buffer
            self.buffer.destroy();

            // Grow pool, if needed
            if size > self.pool_size {
                self.tempfile.set_len(size as u64).expect("Failed to size shared memory");
                self.pool.resize(size);
                self.pool_size = size;
                self.map = unsafe { map_file(&self.tempfile) };
            }

            // Create buffer with correct size
            self.buffer = self.pool.create_buffer(
                0,
                width,
                height,
                width * 4,
                wl_shm::Format::Xrgb8888,
                &self.qh,
                self.released.clone(),
            );
            self.width = width;
            self.height = height;
        }
    }

    pub fn attach(&self, surface: &wl_surface::WlSurface) {
        self.released.store(false, Ordering::SeqCst);
        surface.attach(Some(&self.buffer), 0, 0);
    }

    pub fn released(&self) -> bool {
        self.released.load(Ordering::SeqCst)
    }

    /// Kvero: frees the pages of the shared memory, which then reads as zeros. Only for a
    /// released buffer: the compositor reads the one it holds. Only on Linux, which can punch a
    /// hole in a memfd; elsewhere it does nothing.
    pub fn forget(&mut self) {
        #[cfg(target_os = "linux")]
        {
            use rustix::fs::FallocateFlags;
            let flags = FallocateFlags::PUNCH_HOLE | FallocateFlags::KEEP_SIZE;
            if rustix::fs::fallocate(&self.tempfile, flags, 0, self.pool_size as u64).is_ok() {
                self.age = 0;
            }
        }
    }

    fn len(&self) -> usize {
        self.width as usize * self.height as usize
    }

    pub unsafe fn mapped_mut(&mut self) -> &mut [u32] {
        // Kvero: never a slice past the end of the mapping.
        assert!(self.len() * 4 <= self.map.len(), "Buffer larger than its shared memory");
        unsafe { slice::from_raw_parts_mut(self.map.as_mut_ptr() as *mut u32, self.len()) }
    }
}

impl Drop for WaylandBuffer {
    fn drop(&mut self) {
        self.buffer.destroy();
        self.pool.destroy();
    }
}

impl Dispatch<wl_shm_pool::WlShmPool, ()> for State {
    fn event(
        _: &mut State,
        _: &wl_shm_pool::WlShmPool,
        _: wl_shm_pool::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
    }
}

impl Dispatch<wl_buffer::WlBuffer, Arc<AtomicBool>> for State {
    fn event(
        _: &mut State,
        _: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        released: &Arc<AtomicBool>,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        if let wl_buffer::Event::Release = event {
            released.store(true, Ordering::SeqCst);
        }
    }
}
