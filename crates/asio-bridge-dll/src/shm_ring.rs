use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEMORY_BASIC_INFORMATION, MapViewOfFile,
    PAGE_READWRITE, UnmapViewOfFile, VirtualQuery,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, ReleaseMutex, SetEvent, WaitForSingleObject,
};

pub use protocol::{
    BPF, CHANNELS, DATA_EVENT_NAME, DEFAULT_RING_FRAMES, DRIVER_MUTEX_NAME, FORMAT_I32,
    HEADER_SIZE, INSTANCE_LOCK_FILE, MAGIC, SHM_NAME, TOTAL_MAPPING_BYTES, W_CHANNELS,
    W_DEVICE_RATE, W_FORMAT, W_GENERATION, W_MAGIC, W_RATE, W_READ_POS, W_TARGET_SAFETY_MS,
    W_WRITE_POS,
};

#[derive(Clone, Copy, Debug)]
pub struct HostAdapterConfig {
    pub sample_rate: u32,
    pub host_buffer_size: usize,
    pub codec_chunk_frames: usize,
}

impl HostAdapterConfig {
    pub fn codec_chunk_for_rate(sample_rate: u32) -> usize {
        // Fixed 10 ms quantum for the codec encoder (441 / 480 / 960 frames)
        ((sample_rate as usize) / 100).max(1)
    }

    pub fn new(sample_rate: u32, host_buffer_size: usize) -> Self {
        Self {
            sample_rate,
            host_buffer_size: host_buffer_size.max(1),
            codec_chunk_frames: Self::codec_chunk_for_rate(sample_rate),
        }
    }

    pub fn target_prefill_frames(&self, ring_frames: usize) -> usize {
        let base_60ms = ((self.sample_rate as usize) * 60) / 1000;
        let host_margin = self.host_buffer_size.saturating_mul(3);
        let codec_margin = self.codec_chunk_frames.saturating_mul(4);
        base_60ms
            .max(host_margin)
            .max(codec_margin)
            .min(ring_frames / 2)
    }
}

fn wide_str(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub struct ShmBridge {
    mapping: HANDLE,
    view: *mut u8,
    data_event: HANDLE,
    ring_frames: u64,
    ring_bytes: usize,
    write_pos: u64,
    interleave_buf: Vec<u8>,
}

// SAFETY: Shared memory view and Win32 event handle are safe to move to the worker thread.
unsafe impl Send for ShmBridge {}

impl ShmBridge {
    pub fn open() -> Result<Self, u32> {
        let shm_name = wide_str(SHM_NAME);
        // SAFETY: Valid null-terminated UTF-16 name and standard page-aligned mapping size.
        let mapping = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                ptr::null(),
                PAGE_READWRITE,
                0,
                TOTAL_MAPPING_BYTES as u32,
                shm_name.as_ptr(),
            )
        };
        if mapping.is_null() {
            // SAFETY: Thread-local Win32 error query.
            return Err(unsafe { GetLastError() });
        }

        // SAFETY: `mapping` is a valid file mapping handle.
        let view = unsafe { MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, TOTAL_MAPPING_BYTES) }
            .Value as *mut u8;
        if view.is_null() {
            // SAFETY: Cleanup valid mapping handle on failure.
            let err = unsafe { GetLastError() };
            unsafe {
                CloseHandle(mapping);
            }
            return Err(err);
        }

        let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `view` points to the base of a valid mapped view.
        let queried = unsafe {
            VirtualQuery(
                view as *const c_void,
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        let actual_size = if queried > 0 && mbi.RegionSize >= HEADER_SIZE + BPF {
            mbi.RegionSize
        } else {
            TOTAL_MAPPING_BYTES
        };

        let ring_frames = ((actual_size - HEADER_SIZE) / BPF) as u64;
        let ring_bytes = (ring_frames as usize) * BPF;

        let ev_name = wide_str(DATA_EVENT_NAME);
        // SAFETY: Valid null-terminated UTF-16 event name.
        let data_event = unsafe { CreateEventW(ptr::null(), 0, 0, ev_name.as_ptr()) };
        if data_event.is_null() {
            // SAFETY: Cleanup all handles on failure.
            let err = unsafe { GetLastError() };
            unsafe {
                UnmapViewOfFile(windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: view as *mut c_void,
                });
                CloseHandle(mapping);
            }
            return Err(err);
        }

        Ok(Self {
            mapping,
            view,
            data_event,
            ring_frames,
            ring_bytes,
            write_pos: 0,
            interleave_buf: Vec::with_capacity(4096 * BPF),
        })
    }
    #[inline]
    fn word(&self, idx: usize) -> &AtomicU64 {
        debug_assert!(idx * 8 < HEADER_SIZE);
        // SAFETY: `self.view` is page-aligned (4096 bytes) and `idx * 8 < HEADER_SIZE`.
        unsafe { &*(self.view.add(idx * 8) as *const AtomicU64) }
    }

    pub fn codec_sample_rate(&self) -> u32 {
        let rate = self.word(W_DEVICE_RATE).load(Ordering::Acquire) as u32;
        if (8000..=384_000).contains(&rate) { rate } else { 48_000 }
    }

#[allow(dead_code)]
    pub fn target_safety_ms(&self) -> u32 {
        (self.word(W_TARGET_SAFETY_MS).load(Ordering::Acquire) as u32).min(120)
    }

    pub fn set_target_safety_ms(&self, ms: u32) {
        self.word(W_TARGET_SAFETY_MS)
            .store(u64::from(ms.min(120)), Ordering::Release);
    }

    pub fn ring_frames(&self) -> usize {
        self.ring_frames as usize
    }

pub fn begin_stream(&mut self, cfg: HostAdapterConfig) -> Result<(), u32> {
    let device_rate = self.codec_sample_rate();
    if cfg.sample_rate != device_rate {
        return Err(device_rate);
    }

    self.word(W_MAGIC).store(0, Ordering::Release);
    let next_gen = self.word(W_GENERATION).load(Ordering::Acquire).wrapping_add(1);
    self.write_pos = 0;

    self.word(W_RATE).store(u64::from(cfg.sample_rate), Ordering::Release);
    self.word(W_CHANNELS).store(u64::from(CHANNELS), Ordering::Release);
    self.word(W_FORMAT).store(FORMAT_I32, Ordering::Release);
    self.word(W_WRITE_POS).store(0, Ordering::Release);
    self.word(W_READ_POS).store(0, Ordering::Release);

    let mut remaining = cfg.target_prefill_frames(self.ring_frames as usize);
    let chunk_cap = (self.interleave_buf.capacity() / BPF).max(1);

    while remaining > 0 {
        let n = remaining.min(chunk_cap);
        let bytes = n * BPF;
        self.interleave_buf.clear();
        self.interleave_buf.resize(bytes, 0);

        let ptr = self.interleave_buf.as_ptr();
        // SAFETY: `interleave_buf` is valid for `bytes` bytes and does not overlap the ring.
        let slice = unsafe { std::slice::from_raw_parts(ptr, bytes) };
        self.write_raw_bytes(slice, n as u64);
        remaining -= n;
    }

    self.word(W_GENERATION).store(next_gen, Ordering::Release);
    self.word(W_MAGIC).store(MAGIC, Ordering::Release);
    self.signal_data();
    Ok(())
}

    pub fn end_stream(&self) {
        self.word(W_MAGIC).store(0, Ordering::Release);
        self.signal_data();
    }

pub fn write_planar_i32(
    &mut self,
    left: *const i32,
    right: *const i32,
    frames: usize,
    keep_alive_lsb: bool,
) {
    if frames == 0 {
        return;
    }

    // If the host delivered a block larger than the ring, keep only the latest tail.
    let max_frames = self.ring_frames as usize;
    let (skip, count) = if frames > max_frames {
        (frames - max_frames, max_frames)
    } else {
        (0, frames)
    };

    let needed = count * BPF;
    self.interleave_buf.resize(needed, 0);

    for i in 0..count {
        let src_idx = skip + i;
        // SAFETY: Host input buffers are valid for `frames` `i32` elements.
        let mut l = if left.is_null() {
            0
        } else {
            unsafe { *left.add(src_idx) }
        };
        let mut r = if right.is_null() {
            0
        } else {
            unsafe { *right.add(src_idx) }
        };

        if keep_alive_lsb && l == 0 && r == 0 {
            // Sparse 1 LSB 24-bit pulse (-138 dBFS) every 256 frames instead of Fs/2
            let dither = if (self.write_pos.wrapping_add(i as u64) & 0xFF) == 0 {
                1 << 8
            } else {
                0
            };
            l = dither;
            r = dither;
        }

        let off = i * BPF;
        self.interleave_buf[off..off + 4].copy_from_slice(&l.to_le_bytes());
        self.interleave_buf[off + 4..off + 8].copy_from_slice(&r.to_le_bytes());
    }

    let buf_ptr = self.interleave_buf.as_ptr();
    // SAFETY: `interleave_buf` holds `needed` valid bytes and does not overlap the ring.
    let slice = unsafe { std::slice::from_raw_parts(buf_ptr, needed) };
    self.write_raw_bytes(slice, count as u64);
    self.signal_data();
}

fn write_raw_bytes(&mut self, data: &[u8], frames: u64) {
    debug_assert!(data.len() <= self.ring_bytes);
    let off = ((self.write_pos % self.ring_frames) as usize) * BPF;
    let first = data.len().min(self.ring_bytes - off);

    // SAFETY: `self.view + HEADER_SIZE + off` is guaranteed to lie within the mapped ring.
    unsafe {
        ptr::copy_nonoverlapping(data.as_ptr(), self.view.add(HEADER_SIZE + off), first);
        if first < data.len() {
            ptr::copy_nonoverlapping(
                data.as_ptr().add(first),
                self.view.add(HEADER_SIZE),
                data.len() - first,
            );
        }
    }

    self.write_pos = self.write_pos.wrapping_add(frames);
    self.word(W_WRITE_POS).store(self.write_pos, Ordering::Release);
}

    #[inline]
    fn signal_data(&self) {
        // SAFETY: `self.data_event` is a valid Win32 event handle.
        unsafe {
            SetEvent(self.data_event);
        }
    }
}

impl Drop for ShmBridge {
    fn drop(&mut self) {
        if !self.view.is_null() && !self.data_event.is_null() {
            self.end_stream();
        }
        // SAFETY: Release valid Win32 handles owned by `ShmBridge`.
        unsafe {
            if !self.data_event.is_null() {
                CloseHandle(self.data_event);
            }
            if !self.view.is_null() {
                UnmapViewOfFile(windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.view as *mut c_void,
                });
            }
            if !self.mapping.is_null() {
                CloseHandle(self.mapping);
            }
        }
    }
}

/// Thread-bound RAII guard for the kernel driver mutex (`DRIVER_MUTEX_NAME`).
/// Both `WaitForSingleObject` and `ReleaseMutex` execute on the exact same `asio-bridge-worker` OS thread.
pub struct StreamLock {
    mutex: HANDLE,
}

impl StreamLock {
    pub fn acquire() -> Option<Self> {
        let mutex_name = wide_str(DRIVER_MUTEX_NAME);
        // SAFETY: Valid null-terminated UTF-16 mutex name.
        let mutex = unsafe { CreateMutexW(ptr::null(), 0, mutex_name.as_ptr()) };
        if mutex.is_null() {
            return None;
        }
        // SAFETY: Wait on valid kernel mutex handle on the worker thread.
        let wait = unsafe { WaitForSingleObject(mutex, 500) };
        if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
            Some(Self { mutex })
        } else {
            // SAFETY: Close handle if timed out without acquiring ownership.
            unsafe {
                CloseHandle(mutex);
            }
            None
        }
    }
}

impl Drop for StreamLock {
    fn drop(&mut self) {
        if !self.mutex.is_null() {
            // SAFETY: Released on the exact same OS thread that acquired `self.mutex`.
            unsafe {
                ReleaseMutex(self.mutex);
                CloseHandle(self.mutex);
            }
        }
    }
}

use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_TEMPORARY, FILE_FLAG_DELETE_ON_CLOSE,
};

/// Cross-process driver instance ownership lock.
/// Not bound to an OS thread and released by the Windows kernel even on process crash.
pub struct InstanceLock {
    file: HANDLE,
}

// SAFETY: File handle is not bound to an OS thread and is closed only in `Drop`.
unsafe impl Send for InstanceLock {}
unsafe impl Sync for InstanceLock {}

impl InstanceLock {
    pub fn try_acquire() -> Option<Self> {
        let mut dir = std::env::temp_dir();
        dir.push(INSTANCE_LOCK_FILE);
        let path_w = wide_str(&dir.to_string_lossy());
        // SAFETY: Valid UTF-16 path; `dwShareMode = 0` enforces exclusive single-process ownership.
        let file = unsafe {
            CreateFileW(
                path_w.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                ptr::null(),
                CREATE_ALWAYS,
                FILE_ATTRIBUTE_TEMPORARY | FILE_FLAG_DELETE_ON_CLOSE,
                ptr::null_mut(),
            )
        };
        if file == INVALID_HANDLE_VALUE || file.is_null() {
            None
        } else {
            Some(Self { file })
        }
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        if !self.file.is_null() && self.file != INVALID_HANDLE_VALUE {
            // SAFETY: Closing the handle releases the bridge for other DAWs.
            unsafe {
                CloseHandle(self.file);
            }
        }
    }
}
