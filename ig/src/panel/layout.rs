//! Главная панель. Список и рабочую область разделяет одна видимая линия в трёх единицах зазора.
use super::super::splitter::Splitter;
use super::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, ReleaseCapture, SetCapture, SetFocus, VK_HOME, VK_LEFT, VK_RIGHT,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};

pub(super) const CHANGE: u32 = WM_APP + 2;
const WIDTH: i32 = 330;
const HEIGHT: i32 = 182;
// Справа от «Группа…» (x=273) до кнопки журналов (x=307) оставляем ещё 4 единицы.
const MIN_RIGHT_EDGE: i32 = WIDTH - (307 - 273 - 4);

pub(super) unsafe fn install(window: HWND) -> bool {
    SetWindowSubclass(
        GetDlgItem(window, DIVIDER),
        Some(divider),
        DIVIDER as usize,
        0,
    ) != 0
}

unsafe extern "system" fn divider(
    handle: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    _: usize,
) -> isize {
    let parent = GetParent(handle);
    match msg {
        WM_SETCURSOR => {
            SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_SIZEWE));
            return 1;
        }
        WM_LBUTTONDOWN => {
            SetFocus(handle);
            SetCapture(handle);
            if GetCapture() == handle {
                SendMessageW(parent, CHANGE, msg as usize, l);
            }
            return 0;
        }
        WM_MOUSEMOVE | WM_LBUTTONUP if GetCapture() == handle => {
            SendMessageW(parent, CHANGE, msg as usize, l);
            if msg == WM_LBUTTONUP {
                ReleaseCapture();
            }
            return 0;
        }
        WM_CAPTURECHANGED | WM_LBUTTONDBLCLK => {
            SendMessageW(parent, CHANGE, msg as usize, 0);
            return 0;
        }
        WM_GETDLGCODE => return DLGC_WANTARROWS as isize,
        WM_KEYDOWN if matches!(w as u16, VK_LEFT | VK_RIGHT | VK_HOME) => {
            SendMessageW(parent, CHANGE, msg as usize, w as isize);
            return 0;
        }
        WM_SETFOCUS | WM_KILLFOCUS => {
            InvalidateRect(handle, std::ptr::null(), 0);
        }
        WM_NCDESTROY => {
            RemoveWindowSubclass(handle, Some(divider), id);
        }
        _ => {}
    }
    DefSubclassProc(handle, msg, w, l)
}

pub(super) unsafe fn draw_divider(item: &DRAWITEMSTRUCT) {
    let dc = item.hDC;
    let brush = GetStockObject(DC_BRUSH);
    let old = SetDCBrushColor(dc, PAPER);
    FillRect(dc, &item.rcItem, brush);
    let mut line = item.rcItem;
    let thickness = units(GetParent(item.hwndItem), 1, 0).right.max(1);
    line.left += (line.right - line.left - thickness) / 2;
    line.right = line.left + thickness;
    SetDCBrushColor(
        dc,
        if GetFocus() == item.hwndItem {
            INK
        } else {
            0xb5c0c8
        },
    );
    FillRect(dc, &line, brush);
    SetDCBrushColor(dc, old);
}

unsafe fn units(window: HWND, width: i32, height: i32) -> RECT {
    let mut values = RECT {
        right: width,
        bottom: height,
        ..Default::default()
    };
    MapDialogRect(window, &mut values);
    values
}

pub(super) unsafe fn minimum(window: HWND, l: LPARAM) {
    let size = units(window, WIDTH, HEIGHT);
    let mut outer = RECT::default();
    let mut client = RECT::default();
    GetWindowRect(window, &mut outer);
    GetClientRect(window, &mut client);
    let min = &mut (*(l as *mut MINMAXINFO)).ptMinTrackSize;
    min.x = size.right + outer.right - outer.left - client.right;
    min.y = size.bottom + outer.bottom - outer.top - client.bottom;
}

// Ширина четырёх горизонтальных диалоговых единиц равна базовой ширине шрифта в пикселях.
unsafe fn to_units(window: HWND, pixels: i32) -> i32 {
    pixels * 4 / units(window, 4, 0).right.max(1)
}

pub(super) unsafe fn update(window: HWND, width: &mut Splitter, event: u32, l: LPARAM) {
    if event == WM_CAPTURECHANGED {
        width.end();
        return;
    }
    let size = units(window, WIDTH, HEIGHT);
    let mut client = RECT::default();
    GetClientRect(window, &mut client);
    if client.right < size.right || client.bottom < size.bottom {
        return;
    }
    let limit = to_units(window, client.right) - MIN_RIGHT_EDGE;
    let old = width.visible(limit);
    match event {
        WM_KEYDOWN => match l as u16 {
            VK_LEFT => width.step(-4, limit),
            VK_RIGHT => width.step(4, limit),
            VK_HOME => width.reset(),
            _ => return,
        },
        WM_LBUTTONDBLCLK => width.reset(),
        WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_LBUTTONUP => {
            let mut cursor = POINT {
                x: l as i16 as i32,
                y: 0,
            };
            MapWindowPoints(GetDlgItem(window, DIVIDER), window, &mut cursor, 1);
            let x = to_units(window, cursor.x);
            if event == WM_LBUTTONDOWN {
                width.begin(x, limit);
            } else {
                width.drag_to(x, limit);
            }
        }
        _ => {}
    }
    let extra = width.visible(limit);
    if event != WM_SIZE && extra == old {
        return;
    }
    let shift = units(window, extra, 0).right;
    let right = client.right - size.right;
    let down = client.bottom - size.bottom;
    for (id, x, y, w, h) in [
        (SORT, 25, 4, 79, 65),
        (LIST, 4, 23, 100, 155),
        (DIVIDER, 104, 3, 3, 175),
        (START, 107, 3, 18, 17),
        (PAUSE, 127, 3, 18, 17),
        (STOP, 147, 3, 18, 17),
        (OVERVIEW, 107, 23, 45, 14),
        (DIAGNOSTICS, 152, 23, 65, 14),
        (PARTY_SETTINGS, 220, 23, 53, 14),
        (TOOLS, 286, 3, 18, 17),
        (SETTINGS, 307, 3, 18, 17),
        (LOGS, 307, 21, 18, 17),
        (DETAILS, 107, 40, 218, 138),
    ] {
        let mut r = RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        MapDialogRect(window, &mut r);
        match id {
            SORT | LIST => r.right += shift,
            TOOLS | SETTINGS | LOGS => {
                if event != WM_SIZE {
                    continue;
                }
                OffsetRect(&mut r, right, 0);
            }
            DETAILS => {
                r.left += shift;
                r.right += right;
            }
            _ => {
                OffsetRect(&mut r, shift, 0);
            }
        }
        if matches!(id, LIST | DIVIDER | DETAILS) {
            r.bottom += down;
        }
        MoveWindow(
            GetDlgItem(window, id),
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            1,
        );
    }
    // Полосы привязаны к правому краю, даже если Windows сохранила старую часть строки.
    InvalidateRect(GetDlgItem(window, LIST), std::ptr::null(), 0);
}

#[cfg(all(test, not(feature = "standalone")))]
#[test]
fn expanded_list_keeps_all_main_controls_apart() {
    unsafe extern "system" fn procedure(_: HWND, _: u32, _: WPARAM, _: LPARAM) -> isize {
        0
    }

    unsafe {
        let window = CreateDialogParamW(
            GetModuleHandleW(std::ptr::null()),
            101 as *const u16,
            std::ptr::null_mut(),
            Some(procedure),
            0,
        );
        assert!(!window.is_null());
        assert!(install(window));
        let rect = |id| {
            let mut r = RECT::default();
            assert_ne!(GetWindowRect(GetDlgItem(window, id), &mut r), 0);
            r
        };
        let mut width = Splitter::default();
        update(window, &mut width, WM_SIZE, 0);
        let original = rect(LIST);
        width.step(100, 100);
        update(window, &mut width, WM_SIZE, 0);
        assert!(rect(LIST).right > original.right);
        for (left, right) in [
            (LIST, DIVIDER),
            (SORT, DIVIDER),
            (DIVIDER, DETAILS),
            (DIVIDER, START),
            (STOP, TOOLS),
            (PARTY_SETTINGS, LOGS),
        ] {
            assert!(rect(left).right <= rect(right).left, "{left} / {right}");
        }
        update(window, &mut width, WM_LBUTTONDBLCLK, 0);
        assert_eq!(rect(LIST).right, original.right);
        assert_ne!(DestroyWindow(window), 0);
    }
}
