//! Подсказка следует за мышью без задержки и не меняет выбор в списке.
use super::super::{startup, Hint, Row};
use super::{wide, ADD, LIST, LOGS, PAUSE, SETTINGS, START, STOP, TOOLS};
use crate::run_log::RunLog;
use windows_sys::core::w;
use windows_sys::Win32::Foundation::{
    GetLastError, SetLastError, HWND, LPARAM, POINT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::UI::Controls::{
    InitCommonControlsEx, ICC_BAR_CLASSES, INITCOMMONCONTROLSEX, TOOLTIPS_CLASSW, TTF_IDISHWND,
    TTF_SUBCLASS, TTF_TRACK, TTM_ADDTOOLW, TTM_SETMAXTIPWIDTH, TTM_TRACKACTIVATE,
    TTM_TRACKPOSITION, TTM_UPDATETIPTEXTW, TTS_ALWAYSTIP, TTTOOLINFOW, WM_MOUSELEAVE,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, IsWindowEnabled, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub(super) const HOVER: u32 = WM_APP + 1;

unsafe fn initialize() -> Result<(), String> {
    let classes = INITCOMMONCONTROLSEX {
        dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_BAR_CLASSES,
    };
    SetLastError(0);
    if InitCommonControlsEx(&classes) == 0 {
        return Err(format!(
            "operation=InitCommonControlsEx win32={}",
            GetLastError()
        ));
    }
    Ok(())
}

unsafe fn create_window(parent: HWND, extra_style: u32) -> Result<HWND, String> {
    SetLastError(0);
    let window = CreateWindowExW(
        WS_EX_TOPMOST | extra_style,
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
    if window.is_null() {
        return Err(format!(
            "operation=CreateWindowExW win32={}",
            GetLastError()
        ));
    }
    Ok(window)
}

unsafe fn register(
    window: HWND,
    parent: HWND,
    id: i32,
    flags: u32,
    text: *mut u16,
) -> Result<(HWND, u32), String> {
    SetLastError(0);
    let control = GetDlgItem(parent, id);
    if control.is_null() {
        return Err(format!(
            "operation=GetDlgItem control={id} win32={}",
            GetLastError()
        ));
    }
    let mut tool = TTTOOLINFOW {
        uFlags: TTF_IDISHWND | flags,
        hwnd: parent,
        uId: control as usize,
        lpszText: text,
        ..Default::default()
    };
    let size = startup::register_tool(
        size_of::<TTTOOLINFOW>() as u32,
        std::mem::offset_of!(TTTOOLINFOW, lpReserved) as u32,
        |size| {
            tool.cbSize = size;
            SetLastError(0);
            if SendMessageW(window, TTM_ADDTOOLW, 0, std::ptr::from_ref(&tool) as isize) == 0 {
                Err(GetLastError())
            } else {
                Ok(())
            }
        },
    )
    .map_err(|detail| format!("control={id} {detail}"))?;
    Ok((control, size))
}

pub(super) unsafe fn install(parent: HWND, log: &RunLog) -> Result<Option<ListTooltip>, String> {
    if startup::optional(log, "common", initialize())?.is_none() {
        return Ok(None);
    }
    let mut buttons = 0;
    if let Some(window) = startup::optional(log, "buttons", create_window(parent, 0))? {
        for (id, text) in [
            (ADD, w!("Добавить персонажа")),
            (START, w!("Войти в мир")),
            (PAUSE, w!("Пауза / продолжить")),
            (STOP, w!("Остановить бота")),
            (SETTINGS, w!("Настройки")),
            (TOOLS, w!("Сценарии")),
            (LOGS, w!("Открыть папку журналов")),
        ] {
            let result = register(window, parent, id, TTF_SUBCLASS, text.cast_mut());
            if startup::optional(log, "buttons", result)?.is_some() {
                buttons += 1;
            }
        }
        if buttons == 0 {
            DestroyWindow(window);
        }
    }
    let list = startup::optional(log, "list", ListTooltip::create(parent))?;
    log.record(format_args!(
        "event=tooltip_setup buttons={buttons} list={} list_size={}",
        list.is_some(),
        list.as_ref().map_or(0, |tip| tip.size)
    ))?;
    Ok(list)
}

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

pub(super) struct ListTooltip {
    window: HWND,
    size: u32,
    list: HWND,
    visible: Option<Hint>,
    text: Vec<u16>,
}

impl ListTooltip {
    unsafe fn create(parent: HWND) -> Result<Self, String> {
        let window = create_window(parent, WS_EX_NOACTIVATE | WS_EX_TRANSPARENT)?;
        let mut text = vec![0];
        let (list, size) = match register(window, parent, LIST, TTF_TRACK, text.as_mut_ptr()) {
            Ok(tool) => tool,
            Err(error) => {
                DestroyWindow(window);
                return Err(error);
            }
        };
        SetLastError(0);
        if SetWindowSubclass(list, Some(list_proc), 1, 0) == 0 {
            let code = GetLastError();
            DestroyWindow(window);
            return Err(format!(
                "operation=SetWindowSubclass control={LIST} win32={code}"
            ));
        }
        // Включаем многострочный режим. Ширину определяет самая длинная строка ресурса.
        SendMessageW(window, TTM_SETMAXTIPWIDTH, 0, i16::MAX as isize);
        Ok(Self {
            window,
            list,
            size,
            text,
            visible: None,
        })
    }

    fn notify(&mut self, message: u32, active: usize) -> isize {
        let tool = TTTOOLINFOW {
            cbSize: self.size,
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

#[test]
fn hidden_panel_registers_buttons_even_when_the_list_is_missing() {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

    unsafe extern "system" fn procedure(_: HWND, _: u32, _: WPARAM, _: LPARAM) -> isize {
        0
    }

    for with_list in [true, false] {
        let path = std::env::temp_dir().join(format!(
            "eidolon-panel-{}-{with_list}.log",
            std::process::id()
        ));
        let log = RunLog::create(&path).unwrap();
        let result = unsafe {
            let panel = CreateDialogParamW(
                GetModuleHandleW(std::ptr::null()),
                101 as *const u16,
                std::ptr::null_mut(),
                Some(procedure),
                0,
            );
            assert!(!panel.is_null());
            if !with_list {
                assert_ne!(DestroyWindow(GetDlgItem(panel, LIST)), 0);
            }
            let result = install(panel, &log);
            assert_ne!(DestroyWindow(panel), 0);
            result
        };
        log.finish("event=test_finished").unwrap();
        let contents = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(result.unwrap().is_some(), with_list, "{contents}");
        assert!(
            contents.contains("event=tooltip_setup buttons=7"),
            "{contents}"
        );
        assert_eq!(contents.contains("event=tooltip_warning"), !with_list);
        if !with_list {
            assert!(contents.contains("area=list operation=GetDlgItem"));
        }
    }
}
