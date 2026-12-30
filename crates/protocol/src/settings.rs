use std::ffi::c_void;
use std::ptr;

use windows_sys::Win32::Foundation::{S_FALSE, S_OK};
use windows_sys::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW,
};
use windows_sys::core::GUID;

pub const REG_SUBKEY: &str = r"Software\ASIOBlue\Bridge";
pub const VAL_INPUT_ID: &str = "InputEndpointId";
pub const VAL_SAFETY_MS: &str = "SafetyMs";

pub const SAFETY_PRESETS_MS: [u32; 5] = [
    0u32,
    15u32,
    30u32,
    60u32,
    120u32,
];

pub const SAFETY_LABELS: [&str; 5] = [
    "0 ms (Min Latency / MIDI)",
    "15 ms (Light Cushion)",
    "30 ms (Balanced)",
    "60 ms (Long Playback)",
    "120 ms (Max Cushion)",
];

const E_CAPTURE: u32 = 1;
const DEVICE_STATE_ACTIVE: u32 = 0x0000_0001;
const STGM_READ: u32 = 0;
const VT_LPWSTR: u16 = 31;
const RPC_E_CHANGED_MODE: i32 = 0x8001_0106_u32 as i32;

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

#[repr(C)]
struct PropertyKey {
    fmtid: GUID,
    pid: u32,
}

const PKEY_DEVICE_FRIENDLY_NAME: PropertyKey = PropertyKey {
    fmtid: GUID {
        data1: 0xA45C_254E,
        data2: 0xDF1C,
        data3: 0x4EFD,
        data4: [0x80, 0x20, 0x67, 0xD1, 0x46, 0xA8, 0x50, 0xE0],
    },
    pid: 14,
};

#[repr(C)]
struct PropVariant {
    vt: u16,
    reserved1: u16,
    reserved2: u16,
    reserved3: u16,
    ptr_val: *mut u16,
    pad: usize,
}

#[repr(C)]
struct IMMDeviceEnumeratorVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    enum_audio_endpoints:
        unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> i32,
    get_default_audio_endpoint: usize,
    get_device: usize,
    register_endpoint_notification_callback: usize,
    unregister_endpoint_notification_callback: usize,
}

#[repr(C)]
struct IMMDeviceCollectionVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_count: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32,
    item: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32,
}

#[repr(C)]
struct IMMDeviceVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    activate: usize,
    open_property_store: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32,
    get_id: unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> i32,
    get_state: usize,
}

#[repr(C)]
struct IPropertyStoreVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_count: usize,
    get_at: usize,
    get_value:
        unsafe extern "system" fn(*mut c_void, *const PropertyKey, *mut PropVariant) -> i32,
    set_value: usize,
    commit: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureEndpoint {
    pub id: String,
    pub friendly_name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BridgeSettings {
    pub input_endpoint_id: Option<String>,
    pub safety_ms: u32,
}

pub fn wide_str(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn utf16_ptr_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
}

pub fn normalize_safety_ms(ms: u32) -> u32 {
    SAFETY_PRESETS_MS
        .into_iter()
        .min_by_key(|p| p.abs_diff(ms))
        .unwrap_or(0)
}
pub fn load_settings() -> BridgeSettings {
    let subkey = wide_str(REG_SUBKEY);
    let mut hkey: HKEY = ptr::null_mut();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) } != 0 {
        return BridgeSettings::default();
    }

    let mut out = BridgeSettings::default();
    let id_name = wide_str(VAL_INPUT_ID);
    let mut reg_type: u32 = 0;
    let mut byte_len: u32 = 0;
    if unsafe {
        RegQueryValueExW(
            hkey,
            id_name.as_ptr(),
            ptr::null(),
            &mut reg_type,
            ptr::null_mut(),
            &mut byte_len,
        )
    } == 0
        && reg_type == REG_SZ
        && byte_len >= 2
    {
        let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
        if unsafe {
            RegQueryValueExW(
                hkey,
                id_name.as_ptr(),
                ptr::null(),
                &mut reg_type,
                buf.as_mut_ptr() as *mut u8,
                &mut byte_len,
            )
        } == 0
        {
            let trimmed = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let parsed = String::from_utf16_lossy(&buf[..trimmed]);
            if !parsed.is_empty() {
                out.input_endpoint_id = Some(parsed);
            }
        }
    }

    let ms_name = wide_str(VAL_SAFETY_MS);
    let mut raw_ms: u32 = 0;
    let mut ms_bytes = std::mem::size_of::<u32>() as u32;
    if unsafe {
        RegQueryValueExW(
            hkey,
            ms_name.as_ptr(),
            ptr::null(),
            &mut reg_type,
            &mut raw_ms as *mut u32 as *mut u8,
            &mut ms_bytes,
        )
    } == 0
        && reg_type == REG_DWORD
    {
        out.safety_ms = normalize_safety_ms(raw_ms);
    }

    unsafe {
        RegCloseKey(hkey);
    }
    out
}

pub fn save_settings(settings: &BridgeSettings) {
    let subkey = wide_str(REG_SUBKEY);
    let mut hkey: HKEY = ptr::null_mut();
    if unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            ptr::null(),
            &mut hkey,
            ptr::null_mut(),
        )
    } != 0
    {
        return;
    }

    let id_name = wide_str(VAL_INPUT_ID);
    match &settings.input_endpoint_id {
        Some(id) if !id.is_empty() => {
            let id_w = wide_str(id);
            unsafe {
                RegSetValueExW(
                    hkey,
                    id_name.as_ptr(),
                    0,
                    REG_SZ,
                    id_w.as_ptr() as *const u8,
                    (id_w.len() * 2) as u32,
                );
            }
        }
        _ => unsafe {
            RegDeleteValueW(hkey, id_name.as_ptr());
        },
    }

    let ms_name = wide_str(VAL_SAFETY_MS);
    let ms = normalize_safety_ms(settings.safety_ms);
    unsafe {
        RegSetValueExW(
            hkey,
            ms_name.as_ptr(),
            0,
            REG_DWORD,
            &ms as *const u32 as *const u8,
            std::mem::size_of::<u32>() as u32,
        );
        RegCloseKey(hkey);
    }
}

pub fn enumerate_active_captures() -> Vec<CaptureEndpoint> {
    let mut result = Vec::new();
    let com_hr = unsafe { CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32) };
    let need_uninit = com_hr == S_OK || com_hr == S_FALSE;
    if com_hr != S_OK && com_hr != S_FALSE && com_hr != RPC_E_CHANGED_MODE {
        return result;
    }

    let mut enum_ptr: *mut c_void = ptr::null_mut();
    let hr = unsafe {
        CoCreateInstance(
            &CLSID_MM_DEVICE_ENUMERATOR,
            ptr::null_mut(),
            CLSCTX_INPROC_SERVER,
            &IID_IMM_DEVICE_ENUMERATOR,
            &mut enum_ptr,
        )
    };
    if hr == S_OK && !enum_ptr.is_null() {
        unsafe {
            let evtbl = &**(enum_ptr as *const *const IMMDeviceEnumeratorVtbl);
            let mut coll_ptr: *mut c_void = ptr::null_mut();
            if (evtbl.enum_audio_endpoints)(enum_ptr, E_CAPTURE, DEVICE_STATE_ACTIVE, &mut coll_ptr)
                == S_OK
                && !coll_ptr.is_null()
            {
                let cvtbl = &**(coll_ptr as *const *const IMMDeviceCollectionVtbl);
                let mut count: u32 = 0;
                if (cvtbl.get_count)(coll_ptr, &mut count) == S_OK {
                    for idx in 0..count {
                        let mut dev_ptr: *mut c_void = ptr::null_mut();
                        if (cvtbl.item)(coll_ptr, idx, &mut dev_ptr) != S_OK || dev_ptr.is_null() {
                            continue;
                        }
                        let dvtbl = &**(dev_ptr as *const *const IMMDeviceVtbl);
                        let mut raw_id: *mut u16 = ptr::null_mut();
                        let id = if (dvtbl.get_id)(dev_ptr, &mut raw_id) == S_OK
                            && !raw_id.is_null()
                        {
                            let s = utf16_ptr_to_string(raw_id);
                            CoTaskMemFree(raw_id as *const c_void);
                            s
                        } else {
                            String::new()
                        };

                        let mut friendly_name = String::new();
                        let mut store_ptr: *mut c_void = ptr::null_mut();
                        if (dvtbl.open_property_store)(dev_ptr, STGM_READ, &mut store_ptr) == S_OK
                            && !store_ptr.is_null()
                        {
                            let svtbl = &**(store_ptr as *const *const IPropertyStoreVtbl);
                            let mut pv: PropVariant = std::mem::zeroed();
                            if (svtbl.get_value)(store_ptr, &PKEY_DEVICE_FRIENDLY_NAME, &mut pv)
                                == S_OK
                                && pv.vt == VT_LPWSTR
                                && !pv.ptr_val.is_null()
                            {
                                friendly_name = utf16_ptr_to_string(pv.ptr_val);
                                CoTaskMemFree(pv.ptr_val as *const c_void);
                            }
                            (svtbl.release)(store_ptr);
                        }

                        (dvtbl.release)(dev_ptr);
                        if !id.is_empty() {
                            if friendly_name.is_empty() {
                                friendly_name = id.clone();
                            }
                            result.push(CaptureEndpoint { id, friendly_name });
                        }
                    }
                }
                (cvtbl.release)(coll_ptr);
            }
            (evtbl.release)(enum_ptr);
        }
    }

    if need_uninit {
        unsafe { CoUninitialize() };
    }
    result
}

pub fn resolve_active_capture(saved_id: Option<&str>) -> Option<CaptureEndpoint> {
    let target = saved_id.filter(|s| !s.is_empty())?;
    enumerate_active_captures()
        .into_iter()
        .find(|ep| ep.id == target)
}
