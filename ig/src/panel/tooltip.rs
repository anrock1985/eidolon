//! Подсказка следует за мышью без задержки и не меняет выбор в списке.
use super::super::{Hint, Row};
use super::{wide, LIST};
use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::UI::Controls::{
    TOOLTIPS_CLASSW, TTF_IDISHWND, TTF_TRACK, TTM_ADDTOOLW, TTM_SETMAXTIPWIDTH, TTM_TRACKACTIVATE,
    TTM_TRACKPOSITION, TTM_UPDATETIPTEXTW, TTS_ALWAYSTIP, TTTOOLINFOW, WM_MOUSELEAVE,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, IsWindowEnabled, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub(super) const HOVER: u32 = WM_APP + 1;

unsafe extern "system" fn list_proc(
    list: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    _: usize,
) -> isize {
    match msg {
        WM_MOUSEMOVE => {
            let mut tracking = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: list,
                ..Default::default()
            };
            TrackMouseEvent(&mut tracking);
            SendMessageW(GetParent(list), HOVER, 1, 0);
        }
        WM_MOUSELEAVE | WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
            SendMessageW(GetParent(list), HOVER, 0, 0);
        }
        WM_NCDESTROY => {
            RemoveWindowSubclass(list, Some(list_proc), id);
        }
        _ => {}
    }
    let result = DefSubclassProc(list, msg, w, l);
    if matches!(msg, WM_VSCROLL | WM_MOUSEWHEEL | WM_KEYDOWN) {
        SendMessageW(GetParent(list), HOVER, 1, 0);
    }
    result
}

fn packed(point: POINT) -> LPARAM {
    (point.x as u16 as isize) | ((point.y as u16 as isize) << 16)
}

#[derive(Default)]
pub(super) struct ListTooltip {
    window: HWND,
    list: HWND,
    visible: Option<Hint>,
    text: Vec<u16>,
}

impl ListTooltip {
    pub(super) unsafe fn create(parent: HWND) -> Result<Self, String> {
        let list = GetDlgItem(parent, LIST);
        let window = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            TOOLTIPS_CLASSW,
            std::ptr::null(),
            WS_POPUP | TTS_ALWAYSTIP,
            0,
            0,
            0,
            0,
            parent,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        );
        let mut tip = Self {
            window,
            list,
            text: vec![0],
            visible: None,
        };
        if window.is_null()
            || tip.notify(TTM_ADDTOOLW, 0) == 0
            || SetWindowSubclass(list, Some(list_proc), 1, 0) == 0
        {
            return Err("ERR-IG-024: не удалось включить подсказки списка.".into());
        }
        // Включаем многострочный режим. Ширину определяет самая длинная строка ресурса.
        SendMessageW(window, TTM_SETMAXTIPWIDTH, 0, i16::MAX as isize);
        Ok(tip)
    }

    fn notify(&mut self, message: u32, active: usize) -> isize {
        let tool = TTTOOLINFOW {
            cbSize: size_of::<TTTOOLINFOW>() as u32,
            uFlags: TTF_IDISHWND | TTF_TRACK,
            hwnd: unsafe { GetParent(self.list) },
            uId: self.list as usize,
            lpszText: self.text.as_mut_ptr(),
            ..Default::default()
        };
        unsafe {
            SendMessageW(
                self.window,
                message,
                active,
                std::ptr::from_ref(&tool) as isize,
            )
        }
    }

    pub(super) fn hide(&mut self) {
        if self.visible.take().is_some() {
            self.notify(TTM_TRACKACTIVATE, 0);
        }
    }

    unsafe fn hovered(&self, rows: &[Row]) -> Option<(POINT, Hint)> {
        let mut screen = POINT::default();
        if GetCursorPos(&mut screen) == 0
            || WindowFromPoint(screen) != self.list
            || !GetCapture().is_null()
            || IsWindowEnabled(GetParent(self.list)) == 0
        {
            return None;
        }
        let mut point = screen;
        if ScreenToClient(self.list, &mut point) == 0 {
            return None;
        }
        let hit = SendMessageW(self.list, LB_ITEMFROMPOINT, 0, packed(point));
        if hit >> 16 != 0 {
            return None;
        }
        let index = hit as usize;
        let row = rows.get(index)?;
        let mut rect = RECT::default();
        if SendMessageW(
            self.list,
            LB_GETITEMRECT,
            index,
            std::ptr::from_mut(&mut rect) as isize,
        ) < 0
        {
            return None;
        }
        let hint = row.hint(
            rect.right - rect.left,
            rect.bottom - rect.top,
            point.x - rect.left,
            point.y - rect.top,
        )?;
        Some((screen, hint))
    }

    pub(super) fn refresh(&mut self, rows: &[Row]) {
        let Some((mut position, hint)) = (unsafe { self.hovered(rows) }) else {
            self.hide();
            return;
        };
        if self.visible != Some(hint) {
            self.text = wide(&hint.text());
            self.notify(TTM_UPDATETIPTEXTW, 0);
        }
        position.x += 12;
        position.y += 18;
        unsafe { SendMessageW(self.window, TTM_TRACKPOSITION, 0, packed(position)) };
        if self.visible.is_none() {
            self.notify(TTM_TRACKACTIVATE, 1);
        }
        self.visible = Some(hint);
    }
}
