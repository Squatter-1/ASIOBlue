#![windows_subsystem = "windows"]
#![allow(non_snake_case)]

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};

use protocol::settings::{
    BridgeSettings, CaptureEndpoint, SAFETY_LABELS, SAFETY_PRESETS_MS, enumerate_active_captures,
    load_settings, normalize_safety_ms, save_settings, wide_str,
};
use protocol::{
    CONFIG_EVENT_NAME, HEADER_SIZE, SHM_NAME, W_CORE_READY, W_DEVICE_BITS, W_DEVICE_RATE,
    W_QUEUE_DEPTH, W_READ_POS, W_WRITE_POS,
};
use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, DEFAULT_GUI_FONT, GetStockObject, HBRUSH,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{
    FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile,
};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, CBS_DROPDOWNLIST,
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetMessageW,
    GetWindowLongPtrW, IDC_ARROW, IsDialogMessageW, LoadCursorW, MSG, PostQuitMessage,
    RegisterClassExW, SPI_GETWORKAREA, SW_SHOW, SendMessageW, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, SystemParametersInfoW, TranslateMessage, WM_CLOSE,
    WM_COMMAND, WM_CREATE, WM_DESTROY, WM_SETFONT, WNDCLASSEXW, WS_CAPTION, WS_CHILD,
    WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

const ID_COMBO_INPUT: usize = 101;
const ID_COMBO_SAFETY: usize = 102;
const ID_BTN_OK: usize = 1;
const ID_BTN_CANCEL: usize = 2;

struct ShmStatus {
    core_ready: bool,
    codec_rate: u32,
    codec_bits: u32,
    in_flight: u64,
    queue_depth: u64,
}

fn read_shm_status() -> ShmStatus {
    let mut out = ShmStatus {
        core_ready: false,
        codec_rate: 48_000,
        codec_bits: 24,
        in_flight: 0,
        queue_depth: 0,
    };
    let name = wide_str(SHM_NAME);
    unsafe {
        let hmap = OpenFileMappingW(FILE_MAP_READ, 0, name.as_ptr());
        if hmap.is_null() {
            return out;
        }
        let view = MapViewOfFile(hmap, FILE_MAP_READ, 0, 0, HEADER_SIZE).Value as *const u8;
        if !view.is_null() {
            let word = |idx: usize| -> u64 {
                (*(view.add(idx * 8) as *const AtomicU64)).load(Ordering::Acquire)
            };
            let rate = word(W_DEVICE_RATE) as u32;
            let bits = word(W_DEVICE_BITS) as u32;
            let wpos = word(W_WRITE_POS);
            let rpos = word(W_READ_POS);
            out.core_ready = word(W_CORE_READY) != 0;
            if (8_000..=384_000).contains(&rate) {
                out.codec_rate = rate;
            }
            if bits == 16 || bits == 24 {
                out.codec_bits = bits;
            }
            out.in_flight = wpos.saturating_sub(rpos);
            out.queue_depth = word(W_QUEUE_DEPTH);
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: view as *mut c_void,
            });
        }
        CloseHandle(hmap);
    }
    out
}

fn notify_config_changed() {
    let name = wide_str(CONFIG_EVENT_NAME);
    unsafe {
        let ev = CreateEventW(ptr::null(), 0, 0, name.as_ptr());
        if !ev.is_null() {
            SetEvent(ev);
            CloseHandle(ev);
        }
    }
}

struct DialogState {
    endpoints: Vec<CaptureEndpoint>,
    combo_input: HWND,
    combo_safety: HWND,
    accepted: bool,
    selected_input_idx: usize,
    selected_safety_idx: usize,
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => {
            let create_ptr = *(lparam as *const *mut DialogState);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create_ptr as isize);
            0
        }
        WM_COMMAND => {
            let ctrl_id = wparam & 0xFFFF;
            let st_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DialogState;
            if !st_ptr.is_null() {
                let st = &mut *st_ptr;
                if ctrl_id == ID_BTN_OK {
                    let in_sel = SendMessageW(st.combo_input, CB_GETCURSEL, 0, 0);
                    let ms_sel = SendMessageW(st.combo_safety, CB_GETCURSEL, 0, 0);
                    if in_sel >= 0 {
                        st.selected_input_idx = in_sel as usize;
                    }
                    if ms_sel >= 0 {
                        st.selected_safety_idx = (ms_sel as usize).min(SAFETY_PRESETS_MS.len() - 1);
                    }
                    st.accepted = true;
                    DestroyWindow(hwnd);
                    return 0;
                }
                if ctrl_id == ID_BTN_CANCEL {
                    DestroyWindow(hwnd);
                    return 0;
                }
            }
            0
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
fn main() {
    let current = load_settings();
    let status = read_shm_status();
    let endpoints = enumerate_active_captures();

    let initial_input_idx = current
        .input_endpoint_id
        .as_deref()
        .and_then(|id| endpoints.iter().position(|e| e.id == id))
        .map_or(0, |pos| pos + 1);
    let initial_safety_idx = SAFETY_PRESETS_MS
        .iter()
        .position(|&p| p == normalize_safety_ms(current.safety_ms))
        .unwrap_or(0);

    let mut dlg = DialogState {
        endpoints,
        combo_input: ptr::null_mut(),
        combo_safety: ptr::null_mut(),
        accepted: false,
        selected_input_idx: initial_input_idx,
        selected_safety_idx: initial_safety_idx,
    };

    let (win_w, win_h) = (448, 256);
    let mut work = RECT {
        left: 0,
        top: 0,
        right: 1280,
        bottom: 720,
    };
    unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            (&mut work as *mut RECT) as *mut c_void,
            0,
        );
    }
    let pos_x = (work.left + ((work.right - work.left).max(win_w) - win_w) / 2).max(24);
    let pos_y = (work.top + ((work.bottom - work.top).max(win_h) - win_h) / 2).max(24);

    let class_name = wide_str("ASIOBlueSetupClass");
    let title = wide_str("ASIOBlue Setup");

    unsafe {
        let hinst = GetModuleHandleW(ptr::null());
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: ptr::null_mut(),
            hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
            hbrBackground: (COLOR_BTNFACE as usize + 1) as HBRUSH,
            lpszMenuName: ptr::null(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: ptr::null_mut(),
        };
        RegisterClassExW(&wc);

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            pos_x,
            pos_y,
            win_w,
            win_h,
            ptr::null_mut(),
            ptr::null_mut(),
            hinst,
            (&mut dlg as *mut DialogState) as *const c_void,
        );
        if hwnd.is_null() {
            return;
        }

        let static_cls = wide_str("STATIC");
        let combo_cls = wide_str("COMBOBOX");
        let btn_cls = wide_str("BUTTON");
        let status_text = wide_str(&format!(
            "Core: {}   |   Codec: {} Hz / {}-bit   |   In-flight: {} fr (Q: {})",
            if status.core_ready {
                "CONNECTED"
            } else {
                "WAITING"
            },
            status.codec_rate,
            status.codec_bits,
            status.in_flight,
            status.queue_depth,
        ));
        let lbl_in = wide_str("Input Port (WASAPI Shared -> DAW Inputs 1+2):");
        let lbl_ms = wide_str("Ring Safety Cushion (W_TARGET_SAFETY_MS):");
        let txt_ok = wide_str("OK");
        let txt_cancel = wide_str("Cancel");

        let gui_font = GetStockObject(DEFAULT_GUI_FONT as i32) as usize;
        let apply_font = |ctrl: HWND| {
            if !ctrl.is_null() && gui_font != 0 {
                SendMessageW(ctrl, WM_SETFONT, gui_font, 1);
            }
        };

        let h_status = CreateWindowExW(
            0,
            static_cls.as_ptr(),
            status_text.as_ptr(),
            WS_CHILD | WS_VISIBLE,
            16,
            14,
            402,
            24,
            hwnd,
            ptr::null_mut(),
            hinst,
            ptr::null(),
        );
        apply_font(h_status);

        let h_lbl_in = CreateWindowExW(
            0,
            static_cls.as_ptr(),
            lbl_in.as_ptr(),
            WS_CHILD | WS_VISIBLE,
            16,
            44,
            402,
            18,
            hwnd,
            ptr::null_mut(),
            hinst,
            ptr::null(),
        );
        apply_font(h_lbl_in);

        dlg.combo_input = CreateWindowExW(
            0,
            combo_cls.as_ptr(),
            ptr::null(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_VSCROLL | (CBS_DROPDOWNLIST as u32),
            16,
            64,
            402,
            220,
            hwnd,
            ID_COMBO_INPUT as _,
            hinst,
            ptr::null(),
        );
        apply_font(dlg.combo_input);
        let none_entry = wide_str("None (Output Only - 0 in / 2 out)");
        SendMessageW(dlg.combo_input, CB_ADDSTRING, 0, none_entry.as_ptr() as LPARAM);
        for ep in &dlg.endpoints {
            let entry = wide_str(&ep.friendly_name);
            SendMessageW(dlg.combo_input, CB_ADDSTRING, 0, entry.as_ptr() as LPARAM);
        }
        SendMessageW(dlg.combo_input, CB_SETCURSEL, initial_input_idx, 0);

        let h_lbl_ms = CreateWindowExW(
            0,
            static_cls.as_ptr(),
            lbl_ms.as_ptr(),
            WS_CHILD | WS_VISIBLE,
            16,
            104,
            402,
            18,
            hwnd,
            ptr::null_mut(),
            hinst,
            ptr::null(),
        );
        apply_font(h_lbl_ms);

        dlg.combo_safety = CreateWindowExW(
            0,
            combo_cls.as_ptr(),
            ptr::null(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_VSCROLL | (CBS_DROPDOWNLIST as u32),
            16,
            124,
            402,
            180,
            hwnd,
            ID_COMBO_SAFETY as _,
            hinst,
            ptr::null(),
        );
        apply_font(dlg.combo_safety);
        for label in SAFETY_LABELS {
            let entry = wide_str(label);
            SendMessageW(dlg.combo_safety, CB_ADDSTRING, 0, entry.as_ptr() as LPARAM);
        }
        SendMessageW(dlg.combo_safety, CB_SETCURSEL, initial_safety_idx, 0);

        let h_ok = CreateWindowExW(
            0,
            btn_cls.as_ptr(),
            txt_ok.as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | (BS_DEFPUSHBUTTON as u32),
            242,
            172,
            84,
            28,
            hwnd,
            ID_BTN_OK as _,
            hinst,
            ptr::null(),
        );
        apply_font(h_ok);

        let h_cancel = CreateWindowExW(
            0,
            btn_cls.as_ptr(),
            txt_cancel.as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | (BS_PUSHBUTTON as u32),
            334,
            172,
            84,
            28,
            hwnd,
            ID_BTN_CANCEL as _,
            hinst,
            ptr::null(),
        );
        apply_font(h_cancel);

        SetWindowPos(hwnd, ptr::null_mut(), pos_x, pos_y, win_w, win_h, 0);
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            if IsDialogMessageW(hwnd, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    if !dlg.accepted {
        return;
    }

    let chosen = dlg
        .selected_input_idx
        .checked_sub(1)
        .and_then(|idx| dlg.endpoints.get(idx));
    let new_settings = BridgeSettings {
        input_endpoint_id: chosen.map(|e| e.id.clone()),
        safety_ms: SAFETY_PRESETS_MS[dlg.selected_safety_idx],
    };
    save_settings(&new_settings);
    if new_settings != current {
        notify_config_changed();
    }
}
