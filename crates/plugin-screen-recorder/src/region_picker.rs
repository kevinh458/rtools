use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, CreateSolidBrush,
    DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, FrameRect, InvalidateRect,
    PAINTSTRUCT, PS_SOLID, Rectangle, SRCCOPY, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, VK_ESCAPE};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetMessageW, GetSystemMetrics, IDC_CROSS, LWA_ALPHA, LoadCursorW, MSG, PostQuitMessage,
    RegisterClassW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SW_SHOW, SetLayeredWindowAttributes, ShowWindow, TranslateMessage, WM_ERASEBKGND,
    WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

struct PickerState {
    origin_x: i32,
    origin_y: i32,
    dragging: bool,
    start: POINT,
    current: POINT,
    result: Option<(i32, i32, u32, u32)>,
}

static PICKER_ACTIVE: AtomicBool = AtomicBool::new(false);
static PICKER_STATE: Mutex<PickerState> = Mutex::new(PickerState {
    origin_x: 0,
    origin_y: 0,
    dragging: false,
    start: POINT { x: 0, y: 0 },
    current: POINT { x: 0, y: 0 },
    result: None,
});

/// Opens a native fullscreen translucent Win32 overlay so the user can drag-select
/// any rectangular region across single or multiple monitors.
/// Returns `Some((screen_x, screen_y, width, height))` in physical pixels, or `None` if cancelled.
pub fn pick_screen_region_blocking() -> Option<(i32, i32, u32, u32)> {
    if PICKER_ACTIVE.swap(true, Ordering::SeqCst) {
        return None;
    }

    let vx = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    let vy = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
    let vw = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) }.max(640);
    let vh = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) }.max(480);

    if let Ok(mut st) = PICKER_STATE.lock() {
        *st = PickerState {
            origin_x: vx,
            origin_y: vy,
            dragging: false,
            start: POINT { x: 0, y: 0 },
            current: POINT { x: 0, y: 0 },
            result: None,
        };
    }

    let class_name: Vec<u16> = OsStr::new("RToolsRegionPickerClass")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let title: Vec<u16> = OsStr::new("RTools 框选录制区域")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(picker_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: std::ptr::null_mut(),
            hIcon: std::ptr::null_mut(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_CROSS),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            vx,
            vy,
            vw,
            vh,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        );

        if hwnd.is_null() {
            PICKER_ACTIVE.store(false, Ordering::SeqCst);
            return None;
        }

        // Translucent dark veil so the desktop remains clearly visible underneath
        SetLayeredWindowAttributes(hwnd, 0, 115, LWA_ALPHA);
        ShowWindow(hwnd, SW_SHOW);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    let result = PICKER_STATE.lock().ok().and_then(|st| st.result);
    PICKER_ACTIVE.store(false, Ordering::SeqCst);
    result
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

fn signed_xy(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam as u32 & 0xFFFF) as i16 as i32;
    let y = ((lparam as u32 >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

unsafe extern "system" fn picker_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => 1,
            WM_KEYDOWN => {
                if wparam as u16 == VK_ESCAPE {
                    DestroyWindow(hwnd);
                    PostQuitMessage(0);
                }
                0
            }
            WM_RBUTTONDOWN => {
                DestroyWindow(hwnd);
                PostQuitMessage(0);
                0
            }
            WM_LBUTTONDOWN => {
                let (x, y) = signed_xy(lparam);
                if let Ok(mut st) = PICKER_STATE.lock() {
                    st.dragging = true;
                    st.start = POINT { x, y };
                    st.current = POINT { x, y };
                }
                InvalidateRect(hwnd, std::ptr::null(), 0);
                0
            }
            WM_MOUSEMOVE => {
                let (x, y) = signed_xy(lparam);
                let mut need_redraw = false;
                if let Ok(mut st) = PICKER_STATE.lock()
                    && st.dragging
                {
                    st.current = POINT { x, y };
                    need_redraw = true;
                }
                if need_redraw {
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
                0
            }
            WM_LBUTTONUP => {
                let (x, y) = signed_xy(lparam);
                let mut finish = false;
                if let Ok(mut st) = PICKER_STATE.lock()
                    && st.dragging
                {
                    st.dragging = false;
                    st.current = POINT { x, y };
                    let left = st.start.x.min(st.current.x);
                    let top = st.start.y.min(st.current.y);
                    let w = (st.start.x - st.current.x).abs();
                    let h = (st.start.y - st.current.y).abs();
                    if w >= 32 && h >= 32 {
                        // Ensure even dimensions for H.264 compatibility
                        let w_even = (w as u32) & !1;
                        let h_even = (h as u32) & !1;
                        st.result = Some((
                            st.origin_x + left,
                            st.origin_y + top,
                            w_even.max(32),
                            h_even.max(32),
                        ));
                        finish = true;
                    }
                }
                let _ = ReleaseCapture();
                if finish {
                    DestroyWindow(hwnd);
                    PostQuitMessage(0);
                } else {
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
                0
            }
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                let w = ps.rcPaint.right - ps.rcPaint.left;
                let h = ps.rcPaint.bottom - ps.rcPaint.top;
                if w > 0 && h > 0 {
                    let mem_dc = CreateCompatibleDC(hdc);
                    let mem_bmp = CreateCompatibleBitmap(hdc, w, h);
                    let old_bmp = SelectObject(mem_dc, mem_bmp as _);

                    let full = RECT {
                        left: 0,
                        top: 0,
                        right: w,
                        bottom: h,
                    };
                    let bg_brush = CreateSolidBrush(rgb(15, 23, 42));
                    FillRect(mem_dc, &full, bg_brush);
                    DeleteObject(bg_brush as _);

                    let (dragging, start, cur, ox, oy) = PICKER_STATE
                        .lock()
                        .map(|s| (s.dragging, s.start, s.current, s.origin_x, s.origin_y))
                        .unwrap_or((false, POINT { x: 0, y: 0 }, POINT { x: 0, y: 0 }, 0, 0));

                    SetBkMode(mem_dc, TRANSPARENT as i32);
                    SetTextColor(mem_dc, rgb(248, 250, 252));

                    if dragging {
                        let left = start.x.min(cur.x);
                        let top = start.y.min(cur.y);
                        let right = start.x.max(cur.x);
                        let bottom = start.y.max(cur.y);
                        let sw = (right - left).max(1);
                        let sh = (bottom - top).max(1);

                        let sel_rect = RECT {
                            left,
                            top,
                            right,
                            bottom,
                        };
                        let fill_b = CreateSolidBrush(rgb(59, 130, 246));
                        let pen = CreatePen(PS_SOLID as i32, 3, rgb(96, 165, 250));
                        let old_pen = SelectObject(mem_dc, pen as _);
                        let inner_b = CreateSolidBrush(rgb(30, 58, 138));
                        let old_b = SelectObject(mem_dc, inner_b as _);
                        Rectangle(mem_dc, left, top, right, bottom);
                        SelectObject(mem_dc, old_b);
                        SelectObject(mem_dc, old_pen);
                        FrameRect(mem_dc, &sel_rect, fill_b);
                        DeleteObject(inner_b as _);
                        DeleteObject(fill_b as _);
                        DeleteObject(pen as _);

                        let label = format!(
                            " {} × {}  (X:{}, Y:{})  松开确认 · Esc取消 ",
                            sw,
                            sh,
                            ox + left,
                            oy + top
                        );
                        let wide: Vec<u16> = OsStr::new(&label).encode_wide().collect();
                        let mut text_rect = RECT {
                            left: left.max(8),
                            top: if top > 36 { top - 30 } else { bottom + 8 },
                            right: (left + 440).min(w - 8),
                            bottom: (if top > 36 { top - 4 } else { bottom + 34 }).min(h - 8),
                        };
                        DrawTextW(mem_dc, wide.as_ptr(), wide.len() as i32, &mut text_rect, 0);
                    } else {
                        let hint = "按住鼠标左键拖动框选录制区域  ·  右键或 Esc 取消";
                        let wide: Vec<u16> = OsStr::new(hint).encode_wide().collect();
                        let mut hint_rect = RECT {
                            left: 0,
                            top: 40,
                            right: w,
                            bottom: 90,
                        };
                        DrawTextW(mem_dc, wide.as_ptr(), wide.len() as i32, &mut hint_rect, 1);
                    }

                    BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
                    SelectObject(mem_dc, old_bmp);
                    DeleteObject(mem_bmp as _);
                    DeleteDC(mem_dc);
                }
                EndPaint(hwnd, &ps);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}
