#![allow(non_snake_case)]

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, S_FALSE, S_OK};
use windows_sys::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, SetEvent, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
    WaitForSingleObject,
};
use windows_sys::core::GUID;

const RPC_E_CHANGED_MODE: i32 = 0x8001_0106_u32 as i32;

const AUDCLNT_SHAREMODE_SHARED: u32 = 0;
const AUDCLNT_STREAMFLAGS_EVENTCALLBACK: u32 = 0x0004_0000;
const AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM: u32 = 0x8000_0000;
const AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY: u32 = 0x0800_0000;
const AUDCLNT_BUFFERFLAGS_SILENT: u32 = 0x2;

const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const SPEAKER_FRONT_LEFT_RIGHT: u32 = 0x3;
const BUFFER_DURATION_100NS: i64 = 300_000; // 30 ms

const CLSID_MM_DEVICE_ENUMERATOR: GUID = GUID {
    data1: 0xBCDE_0395,
    data2: 0xE52F,
    data3: 0x467C,
    data4: [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
};

const IID_IMM_DEVICE_ENUMERATOR: GUID = GUID {
    data1: 0xA956_64D2,
    data2: 0x9614,
    data3: 0x4F35,
    data4: [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
};

const IID_I_AUDIO_CLIENT: GUID = GUID {
    data1: 0x1CB9_AD4C,
    data2: 0xDBFA,
    data3: 0x4C32,
    data4: [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2],
};

const IID_I_AUDIO_CAPTURE_CLIENT: GUID = GUID {
    data1: 0xC8AD_BD64,
    data2: 0xE71E,
    data3: 0x48A0,
    data4: [0xA4, 0xDE, 0x18, 0x5C, 0x39, 0x5C, 0xD3, 0x17],
};

const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID = GUID {
    data1: 0x0000_0003,
    data2: 0x0000,
    data3: 0x0010,
    data4: [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
};

const KSDATAFORMAT_SUBTYPE_PCM: GUID = GUID {
    data1: 0x0000_0001,
    data2: 0x0000,
    data3: 0x0010,
    data4: [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
};

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const FALLBACK_BUFFER_DURATION_100NS: i64 = 500_000; // 50 ms

#[repr(C, packed(1))]
struct WaveFormatExtensible {
    w_format_tag: u16,
    n_channels: u16,
    n_samples_per_sec: u32,
    n_avg_bytes_per_sec: u32,
    n_block_align: u16,
    w_bits_per_sample: u16,
    cb_size: u16,
    w_valid_bits_per_sample: u16,
    dw_channel_mask: u32,
    sub_format: GUID,
}

#[repr(C)]
struct IMMDeviceEnumeratorVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    enum_audio_endpoints: usize,
    get_default_audio_endpoint: usize,
    get_device: unsafe extern "system" fn(*mut c_void, *const u16, *mut *mut c_void) -> i32,
    register_endpoint_notification_callback: usize,
    unregister_endpoint_notification_callback: usize,
}

#[repr(C)]
struct IMMDeviceVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    activate: unsafe extern "system" fn(
        *mut c_void,
        *const GUID,
        u32,
        *mut c_void,
        *mut *mut c_void,
    ) -> i32,
    open_property_store: usize,
    get_id: usize,
    get_state: usize,
}

#[repr(C)]
struct IAudioClientVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    initialize: unsafe extern "system" fn(
        *mut c_void,
        u32,
        u32,
        i64,
        i64,
        *const WaveFormatExtensible,
        *const GUID,
    ) -> i32,
    get_buffer_size: usize,
    get_stream_latency: usize,
    get_current_padding: usize,
    is_format_supported: usize,
    get_mix_format: unsafe extern "system" fn(*mut c_void, *mut *mut WaveFormatExtensible) -> i32,
    get_device_period: usize,
    start: unsafe extern "system" fn(*mut c_void) -> i32,
    stop: unsafe extern "system" fn(*mut c_void) -> i32,
    reset: usize,
    set_event_handle: unsafe extern "system" fn(*mut c_void, HANDLE) -> i32,
    get_service: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32,
}

#[repr(C)]
struct IAudioCaptureClientVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_buffer: unsafe extern "system" fn(
        *mut c_void,
        *mut *mut u8,
        *mut u32,
        *mut u32,
        *mut u64,
        *mut u64,
    ) -> i32,
    release_buffer: unsafe extern "system" fn(*mut c_void, u32) -> i32,
    get_next_packet_size: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32,
}
pub struct CaptureRing {
    cap: usize,
    mask: usize,
    left: Box<[UnsafeCell<i32>]>,
    right: Box<[UnsafeCell<i32>]>,
    write_pos: AtomicU64,
    read_pos: AtomicU64,
    target_prefill: usize,
}

// SAFETY: Single producer (`asio-capture-worker`) and single consumer (`asio-bridge-worker`),
// synchronized through monotonic `write_pos` / `read_pos` with Acquire/Release ordering.
unsafe impl Sync for CaptureRing {}

#[inline]
fn f32_to_i32(sample: f32) -> i32 {
    if !sample.is_finite() {
        return 0;
    }
    let clamped = sample.clamp(-1.0, 1.0);
    (f64::from(clamped) * 2_147_483_647.0).round() as i32
}

#[derive(Clone, Copy)]
enum SampleLayout {
    Float32,
    Pcm16,
    Pcm24In32,
    Pcm24Packed,
    Pcm32,
}

#[derive(Clone, Copy)]
struct PacketFormat {
    channels: usize,
    frame_bytes: usize,
    layout: SampleLayout,
}

unsafe fn parse_mix_format(fmt_ptr: *const WaveFormatExtensible) -> Option<PacketFormat> {
    if fmt_ptr.is_null() {
        return None;
    }
    // SAFETY: `fmt_ptr` was returned by `IAudioClient::GetMixFormat`.
    let tag = unsafe { ptr::addr_of!((*fmt_ptr).w_format_tag).read_unaligned() };
    let channels = unsafe { ptr::addr_of!((*fmt_ptr).n_channels).read_unaligned() } as usize;
    let bits = unsafe { ptr::addr_of!((*fmt_ptr).w_bits_per_sample).read_unaligned() };
    let block_align = unsafe { ptr::addr_of!((*fmt_ptr).n_block_align).read_unaligned() } as usize;
    if channels == 0 || block_align == 0 {
        return None;
    }

    let is_float = if tag == WAVE_FORMAT_IEEE_FLOAT {
        true
    } else if tag == WAVE_FORMAT_EXTENSIBLE {
        let sub = unsafe { ptr::addr_of!((*fmt_ptr).sub_format).read_unaligned() };
        sub.data1 == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT.data1
            && sub.data2 == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT.data2
            && sub.data3 == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT.data3
            && sub.data4 == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT.data4
    } else {
        false
    };

    let is_pcm = if tag == WAVE_FORMAT_PCM {
        true
    } else if tag == WAVE_FORMAT_EXTENSIBLE {
        let sub = unsafe { ptr::addr_of!((*fmt_ptr).sub_format).read_unaligned() };
        sub.data1 == KSDATAFORMAT_SUBTYPE_PCM.data1
            && sub.data2 == KSDATAFORMAT_SUBTYPE_PCM.data2
            && sub.data3 == KSDATAFORMAT_SUBTYPE_PCM.data3
            && sub.data4 == KSDATAFORMAT_SUBTYPE_PCM.data4
    } else {
        false
    };

    let layout = match (is_float, is_pcm, bits) {
        (true, _, 32) => SampleLayout::Float32,
        (_, true, 16) => SampleLayout::Pcm16,
        (_, true, 24) => SampleLayout::Pcm24Packed,
        (_, true, 32) => {
            let valid_bits = if tag == WAVE_FORMAT_EXTENSIBLE {
                unsafe { ptr::addr_of!((*fmt_ptr).w_valid_bits_per_sample).read_unaligned() }
            } else {
                32
            };
            if valid_bits == 24 {
                SampleLayout::Pcm24In32
            } else {
                SampleLayout::Pcm32
            }
        }
        _ => return None,
    };

    Some(PacketFormat {
        channels,
        frame_bytes: block_align,
        layout,
    })
}

#[inline]
unsafe fn decode_sample_i32(ptr: *const u8, layout: SampleLayout) -> i32 {
    // SAFETY: Caller guarantees valid bytes for one sample in the WASAPI packet.
    unsafe {
        match layout {
            SampleLayout::Float32 => {
                let raw = ptr::read_unaligned(ptr as *const u32);
                f32_to_i32(f32::from_bits(raw))
            }
            SampleLayout::Pcm16 => {
                let s = i16::from_le_bytes([*ptr, *ptr.add(1)]);
                i32::from(s) << 16
            }
            SampleLayout::Pcm24Packed => i32::from_le_bytes([0, *ptr, *ptr.add(1), *ptr.add(2)]),
            SampleLayout::Pcm24In32 => {
                let v = i32::from_le_bytes([*ptr, *ptr.add(1), *ptr.add(2), *ptr.add(3)]);
                v << 8
            }
            SampleLayout::Pcm32 => {
                i32::from_le_bytes([*ptr, *ptr.add(1), *ptr.add(2), *ptr.add(3)])
            }
        }
    }
}

impl CaptureRing {
    pub const RING_CAPACITY: usize = 16_384; // power of two (~341 ms at 48 kHz, ~170 ms at 96 kHz)

    pub fn recommended_prefill_frames(sample_rate: u32, host_buffer_frames: usize) -> usize {
        let base_25ms = (sample_rate as usize) * 25 / 1000;
        let cushion_10ms = (sample_rate as usize) * 10 / 1000;
        let for_host = host_buffer_frames.saturating_add(cushion_10ms);
        base_25ms
            .max(for_host)
            .clamp(128, Self::RING_CAPACITY / 4)
    }

    pub fn new(sample_rate: u32, host_buffer_frames: usize) -> Self {
        let cap = Self::RING_CAPACITY;
        let left: Vec<UnsafeCell<i32>> = (0..cap).map(|_| UnsafeCell::new(0)).collect();
        let right: Vec<UnsafeCell<i32>> = (0..cap).map(|_| UnsafeCell::new(0)).collect();
        let target_prefill = Self::recommended_prefill_frames(sample_rate, host_buffer_frames);
        Self {
            cap,
            mask: cap - 1,
            left: left.into_boxed_slice(),
            right: right.into_boxed_slice(),
            write_pos: AtomicU64::new(0),
            read_pos: AtomicU64::new(0),
            target_prefill,
        }
    }

#[allow(dead_code)]
    pub fn target_prefill_frames(&self) -> usize {
        self.target_prefill
    }

    fn push_packet(&self, src: *const u8, frames: usize, silent: bool, fmt: PacketFormat) {
        if frames == 0 {
            return;
        }
        let sample_bytes = fmt.frame_bytes / fmt.channels;
        let wpos = self.write_pos.load(Ordering::Relaxed);
        for i in 0..frames {
            let slot = (wpos.wrapping_add(i as u64) as usize) & self.mask;
            let (l, r) = if silent || src.is_null() || sample_bytes == 0 {
                (0, 0)
            } else {
                // SAFETY: WASAPI packet contains `frames * fmt.frame_bytes` valid bytes.
                unsafe {
                    let frame_ptr = src.add(i * fmt.frame_bytes);
                    let ch0 = decode_sample_i32(frame_ptr, fmt.layout);
                    let ch1 = if fmt.channels >= 2 {
                        decode_sample_i32(frame_ptr.add(sample_bytes), fmt.layout)
                    } else {
                        ch0
                    };
                    (ch0, ch1)
                }
            };
            // SAFETY: Single producer owns slots starting at `write_pos`.
            unsafe {
                *self.left[slot].get() = l;
                *self.right[slot].get() = r;
            }
        }
        self.write_pos
            .store(wpos.wrapping_add(frames as u64), Ordering::Release);
    }

    #[allow(dead_code)]
    pub fn push_interleaved_f32(&self, src: *const f32, frames: usize, silent: bool) {
        self.push_packet(
            src as *const u8,
            frames,
            silent,
            PacketFormat {
                channels: 2,
                frame_bytes: 8,
                layout: SampleLayout::Float32,
            },
        );
    }

    pub fn read_planar(&self, dst_l: &mut [i32], dst_r: &mut [i32]) {
        let count = dst_l.len().min(dst_r.len());
        if count == 0 {
            return;
        }

        let wpos = self.write_pos.load(Ordering::Acquire);
        let mut rpos = self.read_pos.load(Ordering::Relaxed);
        let avail = wpos.saturating_sub(rpos) as usize;
        let high_water = self.target_prefill.saturating_mul(3).min(self.cap - count);

        // Trim clock drift accumulation back to nominal cushion.
        if avail > high_water {
            rpos = wpos.saturating_sub(self.target_prefill as u64);
        }

        let ready = (wpos.saturating_sub(rpos) as usize).min(count);
        for i in 0..ready {
            let slot = (rpos.wrapping_add(i as u64) as usize) & self.mask;
            // SAFETY: Consumer reads slots strictly below acquired `wpos`.
            unsafe {
                dst_l[i] = *self.left[slot].get();
                dst_r[i] = *self.right[slot].get();
            }
        }
        if ready < count {
            dst_l[ready..count].fill(0);
            dst_r[ready..count].fill(0);
        }

        self.read_pos
            .store(rpos.wrapping_add(ready as u64), Ordering::Release);
    }
}
fn wide_str(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn stereo_f32_format(sample_rate: u32) -> WaveFormatExtensible {
    let channels: u16 = 2;
    let bits: u16 = 32;
    let block_align = channels * (bits / 8);
    WaveFormatExtensible {
        w_format_tag: WAVE_FORMAT_EXTENSIBLE,
        n_channels: channels,
        n_samples_per_sec: sample_rate,
        n_avg_bytes_per_sec: sample_rate * u32::from(block_align),
        n_block_align: block_align,
        w_bits_per_sample: bits,
        cb_size: 22,
        w_valid_bits_per_sample: bits,
        dw_channel_mask: SPEAKER_FRONT_LEFT_RIGHT,
        sub_format: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    }
}

pub struct WasapiCaptureSession {
    ring: Arc<CaptureRing>,
    stop: Arc<AtomicBool>,
    event: HANDLE,
    worker: Option<JoinHandle<()>>,
}

// SAFETY: Event handle is only signaled via `SetEvent` and closed in `Drop` after worker join.
unsafe impl Send for WasapiCaptureSession {}

impl WasapiCaptureSession {
    pub fn start(
        endpoint_id: String,
        sample_rate: u32,
        host_buffer_frames: usize,
    ) -> Option<Self> {
        // SAFETY: Create unnamed auto-reset event to wake capture loop immediately on stop.
        let event = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
        if event.is_null() {
            return None;
        }

        let ring = Arc::new(CaptureRing::new(sample_rate, host_buffer_frames));
        let stop = Arc::new(AtomicBool::new(false));
        let ring_w = ring.clone();
        let stop_w = stop.clone();
        let event_addr = event as usize;

        let worker = thread::Builder::new()
            .name("asio-capture-worker".into())
            .spawn(move || {
                capture_thread_main(
                    &endpoint_id,
                    sample_rate,
                    event_addr as HANDLE,
                    ring_w,
                    stop_w,
                );
            })
            .ok()?;

        Some(Self {
            ring,
            stop,
            event,
            worker: Some(worker),
        })
    }

    pub fn ring(&self) -> Arc<CaptureRing> {
        self.ring.clone()
    }
}

impl Drop for WasapiCaptureSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if !self.event.is_null() {
            // SAFETY: Wake capture worker from `WaitForSingleObject`.
            unsafe {
                SetEvent(self.event);
            }
        }
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
        if !self.event.is_null() {
            // SAFETY: Worker has exited; safe to close event handle.
            unsafe {
                CloseHandle(self.event);
            }
        }
    }
}

fn capture_thread_main(
    endpoint_id: &str,
    sample_rate: u32,
    event: HANDLE,
    ring: Arc<CaptureRing>,
    stop: Arc<AtomicBool>,
) {
    // SAFETY: Elevate capture thread and initialize COM MTA.
    let com_hr = unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        CoInitializeEx(ptr::null(), COINIT_MULTITHREADED as u32)
    };
    let need_uninit = com_hr == S_OK || com_hr == S_FALSE;
    if com_hr != S_OK && com_hr != S_FALSE && com_hr != RPC_E_CHANGED_MODE {
        return;
    }

    while !stop.load(Ordering::Acquire) {
        // SAFETY: Standard WASAPI shared-mode capture with native GetMixFormat and fallbacks.
        unsafe {
            let mut enum_ptr: *mut c_void = ptr::null_mut();
            let mut dev_ptr: *mut c_void = ptr::null_mut();
            let mut client_ptr: *mut c_void = ptr::null_mut();
            let mut cap_ptr: *mut c_void = ptr::null_mut();

            if CoCreateInstance(
                &CLSID_MM_DEVICE_ENUMERATOR,
                ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_IMM_DEVICE_ENUMERATOR,
                &mut enum_ptr,
            ) == S_OK
                && !enum_ptr.is_null()
            {
                let evtbl = &**(enum_ptr as *const *const IMMDeviceEnumeratorVtbl);
                let id_w = wide_str(endpoint_id);
                if (evtbl.get_device)(enum_ptr, id_w.as_ptr(), &mut dev_ptr) == S_OK
                    && !dev_ptr.is_null()
                {
                    let dvtbl = &**(dev_ptr as *const *const IMMDeviceVtbl);
                    if (dvtbl.activate)(
                        dev_ptr,
                        &IID_I_AUDIO_CLIENT,
                        CLSCTX_INPROC_SERVER,
                        ptr::null_mut(),
                        &mut client_ptr,
                    ) == S_OK
                        && !client_ptr.is_null()
                    {
                        let clvtbl = &**(client_ptr as *const *const IAudioClientVtbl);
                        let wfx = stereo_f32_format(sample_rate);
                        let stereo_pkt = PacketFormat {
                            channels: 2,
                            frame_bytes: 8,
                            layout: SampleLayout::Float32,
                        };
                        let convert_flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;

                        let mut initialized = false;
                        let mut use_event = false;
                        let mut active_fmt = stereo_pkt;

                        // 1) Primary: native device GetMixFormat (avoid extra AUTOCONVERTPCM)
                        let mut mix_ptr: *mut WaveFormatExtensible = ptr::null_mut();
                        if (clvtbl.get_mix_format)(client_ptr, &mut mix_ptr) == S_OK
                            && !mix_ptr.is_null()
                        {
                            if let Some(parsed) = parse_mix_format(mix_ptr) {
                                let m_rate =
                                    ptr::addr_of!((*mix_ptr).n_samples_per_sec).read_unaligned();
                                let flags = if m_rate != sample_rate {
                                    ptr::addr_of_mut!((*mix_ptr).n_samples_per_sec)
                                        .write_unaligned(sample_rate);
                                    let avg =
                                        sample_rate.saturating_mul(parsed.frame_bytes as u32);
                                    ptr::addr_of_mut!((*mix_ptr).n_avg_bytes_per_sec)
                                        .write_unaligned(avg);
                                    convert_flags
                                } else {
                                    0
                                };

                                if (clvtbl.initialize)(
                                    client_ptr,
                                    AUDCLNT_SHAREMODE_SHARED,
                                    flags,
                                    FALLBACK_BUFFER_DURATION_100NS,
                                    0,
                                    mix_ptr,
                                    ptr::null(),
                                ) == S_OK
                                {
                                    active_fmt = parsed;
                                    initialized = true;
                                }
                            }
                            CoTaskMemFree(mix_ptr as *const c_void);
                        }
                        // 2) Fallback A: stereo f32 + EVENTCALLBACK
                        if !initialized
                            && (clvtbl.initialize)(
                                client_ptr,
                                AUDCLNT_SHAREMODE_SHARED,
                                AUDCLNT_STREAMFLAGS_EVENTCALLBACK | convert_flags,
                                BUFFER_DURATION_100NS,
                                0,
                                &wfx,
                                ptr::null(),
                            ) == S_OK
                            && (clvtbl.set_event_handle)(client_ptr, event) == S_OK
                        {
                            initialized = true;
                            use_event = true;
                        }

                        // 3) Fallback B: stereo f32 + polling
                        if !initialized
                            && (clvtbl.initialize)(
                                client_ptr,
                                AUDCLNT_SHAREMODE_SHARED,
                                convert_flags,
                                FALLBACK_BUFFER_DURATION_100NS,
                                0,
                                &wfx,
                                ptr::null(),
                            ) == S_OK
                        {
                            initialized = true;
                        }

                        if initialized
                            && (clvtbl.get_service)(
                                client_ptr,
                                &IID_I_AUDIO_CAPTURE_CLIENT,
                                &mut cap_ptr,
                            ) == S_OK
                            && !cap_ptr.is_null()
                            && (clvtbl.start)(client_ptr) == S_OK
                        {
                            let cpvtbl = &**(cap_ptr as *const *const IAudioCaptureClientVtbl);
                            'stream: while !stop.load(Ordering::Acquire) {
                                if use_event {
                                    WaitForSingleObject(event, 20);
                                } else {
                                    thread::sleep(std::time::Duration::from_millis(3));
                                }
                                if stop.load(Ordering::Acquire) {
                                    break;
                                }
                                let mut pkt_frames: u32 = 0;
                                loop {
                                    let hr_next =
                                        (cpvtbl.get_next_packet_size)(cap_ptr, &mut pkt_frames);
                                    if hr_next != S_OK {
                                        break 'stream;
                                    }
                                    if pkt_frames == 0 {
                                        break;
                                    }
                                    let mut data: *mut u8 = ptr::null_mut();
                                    let mut frames: u32 = 0;
                                    let mut buf_flags: u32 = 0;
                                    if (cpvtbl.get_buffer)(
                                        cap_ptr,
                                        &mut data,
                                        &mut frames,
                                        &mut buf_flags,
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                    ) == S_OK
                                    {
                                        let silent = (buf_flags & AUDCLNT_BUFFERFLAGS_SILENT) != 0;
                                        ring.push_packet(
                                            data as *const u8,
                                            frames as usize,
                                            silent,
                                            active_fmt,
                                        );
                                        (cpvtbl.release_buffer)(cap_ptr, frames);
                                    } else {
                                        break 'stream;
                                    }
                                }
                            }
                            (clvtbl.stop)(client_ptr);
                        }

                        if !cap_ptr.is_null() {
                            let cpvtbl = &**(cap_ptr as *const *const IAudioCaptureClientVtbl);
                            (cpvtbl.release)(cap_ptr);
                        }
                        (clvtbl.release)(client_ptr);
                    }
                    (dvtbl.release)(dev_ptr);
                }
                (evtbl.release)(enum_ptr);
            }
        }

        // Wait 200 ms before reopening (endpoint sample rate change or USB reconnect).
        for _ in 0..10 {
            if stop.load(Ordering::Acquire) {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    if need_uninit {
        // SAFETY: Balance `CoInitializeEx`.
        unsafe {
            CoUninitialize();
        }
    }
}
