//! Поток окна — единственный владелец реестра. Долгие операции IG выполняются вне WM_COMMAND.
use super::{role_launch, Group, Registry, State, View};
use crate::profiles::{Profile, Store};
use crate::release_login;
use crate::run_log::{self, RunLog};
use crate::sessions::team::{profile_roles, ROLES};
use crate::sessions::GameAction;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::Instant;
use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_SELECTED};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetCapture, IsWindowEnabled, RegisterHotKey, UnregisterHotKey, MOD_ALT,
    MOD_CONTROL, MOD_NOREPEAT, VK_F10, VK_F6, VK_F8,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[path = "editor.rs"]
mod editor;
#[path = "icons.rs"]
mod icons;
#[path = "layout.rs"]
mod layout;
#[path = "orders.rs"]
mod orders;
#[path = "party_window.rs"]
mod party_window;
#[path = "tools.rs"]
mod tools;
#[path = "tooltip.rs"]
mod tooltip;

const DIVIDER: i32 = 194;
const SORT: i32 = 111;
const LIST: i32 = 113;
const DETAILS: i32 = 114;
const ADD: i32 = 120;
const EDIT: i32 = 121;
const REMOVE: i32 = 122;
const START: i32 = 123;
const STOP: i32 = 124;
const LOGS: i32 = 125;
const TOOLS: i32 = 126;
const CREATE: i32 = 127;
const STEP: i32 = 128;
const PAUSE: i32 = 129;
const SETTINGS: i32 = 170;
const OVERVIEW: i32 = 190;
const PARTY_SETTINGS: i32 = 191;
const DIAGNOSTICS: i32 = 192;
const GAME_FIRST: i32 = 1000;
const ROLE_FIRST: i32 = 1;
const _: () = assert!(ROLE_FIRST + ROLES.len() as i32 <= SORT);

unsafe fn shortcuts(window: HWND, index: usize) -> Result<(), String> {
    UnregisterHotKey(window, PAUSE);
    UnregisterHotKey(window, STOP);
    let Some(key) = [VK_F6, VK_F8, VK_F10].get(index.wrapping_sub(1)) else {
        return Ok(());
    };
    let flags = MOD_CONTROL | MOD_ALT | MOD_NOREPEAT;
    if RegisterHotKey(window, PAUSE, flags, u32::from(*key)) == 0
        || RegisterHotKey(window, STOP, flags, u32::from(*key) + 1) == 0
    {
        UnregisterHotKey(window, PAUSE);
        UnregisterHotKey(window, STOP);
        return Err("ERR-IG-024: сочетание занято. Выберите другую пару клавиш.".into());
    }
    Ok(())
}

pub fn startup_error(error: &str) {
    message(std::ptr::null_mut(), error, MB_ICONERROR);
}

struct Panel<'a> {
    root: &'a Path,
    app: std::path::PathBuf,
    active_classes: u128,
    log: &'a RunLog,
    store: Store,
    profiles: Vec<Profile>,
    view: View,
    registry: Registry,
    jobs: HashMap<i64, JoinHandle<Result<(), String>>>,
    closing: bool,
    rendered: Vec<(String, u64)>,
    tooltip: Option<tooltip::ListTooltip>,
    init_error: Option<String>,
    pause_shown: bool,
    seen: HashMap<i64, (u64, State)>,
    page: i32,
    detail: String,
    hotkey: usize,
    splitter: super::splitter::Splitter,
    assembly: crate::sessions::assembly::Assembly,
}

pub fn open(root: &Path, log: &RunLog) -> Result<(), String> {
    let app = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or("ERR-IG-024: нет каталога пользователя Windows.")?
        .join("Eidolon");
    std::fs::create_dir_all(&app).map_err(|e| format!("ERR-IG-024: каталог профилей: {e}"))?;
    let _exclusive = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .share_mode(0)
        .open(app.join("panel.lock"))
        .map_err(|_| "ERR-IG-024: панель уже открыта или каталог профилей недоступен.")?;
    let store = Store::open(&app.join("profiles.sqlite3"))?;
    let pending = store.pending()?;
    if !pending.is_empty() {
        log.record(format_args!(
            "event=panel_unclean_start count={}",
            pending.len()
        ))?;
        let prompt = format!(
            "Не подтверждено завершение попыток:\n{}\n\nПроверьте, что прежние окна игры закрыты. \
             Подтвердить проверку и продолжить без автоматического запуска?",
            pending.join("\n")
        );
        if message(
            std::ptr::null_mut(),
            &prompt,
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        ) != IDYES
        {
            return log.record("event=panel_recovery_cancelled");
        }
        store.acknowledge_pending()?;
    }
    let profiles = store.list()?;
    let mut assembly = crate::sessions::assembly::Assembly::default();
    assembly.configure(store.auto_invites()?);
    log.record(format_args!("event=panel_open profiles={}", profiles.len()))?;
    let state = RefCell::new(Panel {
        root,
        splitter: super::splitter::Splitter::load(&app),
        assembly,
        app,
        active_classes: 0,
        log,
        store,
        profiles,
        view: View::default(),
        registry: Registry::default(),
        jobs: HashMap::new(),
        closing: false,
        rendered: Vec::new(),
        tooltip: None,
        init_error: None,
        pause_shown: false,
        seen: HashMap::new(),
        page: OVERVIEW,
        detail: String::new(),
        hotkey: 0,
    });
    let closed = dialog(101, std::ptr::null_mut(), procedure, &state);
    let panel = state.into_inner();
    super::artwork::load(&panel.app, 0);
    super::startup::dialog_result(closed?, panel.init_error)?;
    if let Err(error) = panel.splitter.save(&panel.app) {
        log.record(format_args!(
            "event=panel_width_save_failed code=ERR-IG-024 error={error:?}"
        ))?;
    }
    log.record("event=panel_closed")
}

fn dialog<T>(
    resource: usize,
    parent: HWND,
    proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> isize,
    state: &RefCell<T>,
) -> Result<bool, String> {
    // DialogBoxParamW синхронный. Состояние живёт до возврата из последнего вызова процедуры.
    let result = unsafe {
        DialogBoxParamW(
            GetModuleHandleW(std::ptr::null()),
            resource as _,
            parent,
            Some(proc),
            std::ptr::from_ref(state) as isize,
        )
    };
    if result == -1 {
        return Err(format!(
            "ERR-IG-024: не удалось открыть окно: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(result == 1)
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
fn message(window: HWND, text: &str, flags: u32) -> i32 {
    unsafe { MessageBoxW(window, wide(text).as_ptr(), wide("Eidolon").as_ptr(), flags) }
}
fn send(window: HWND, id: i32, kind: u32, w: usize, l: isize) -> isize {
    unsafe { SendDlgItemMessageW(window, id, kind, w, l) }
}
fn set(window: HWND, id: i32, text: &str) {
    unsafe {
        SetDlgItemTextW(window, id, wide(text).as_ptr());
    }
}
fn get(window: HWND, id: i32) -> String {
    let mut buffer = vec![0; 4096];
    let len = unsafe { GetDlgItemTextW(window, id, buffer.as_mut_ptr(), buffer.len() as i32) };
    String::from_utf16_lossy(&buffer[..len as usize])
}
fn enable(window: HWND, id: i32, on: bool) {
    unsafe {
        let control = GetDlgItem(window, id);
        if (IsWindowEnabled(control) != 0) != on {
            EnableWindow(control, on.into());
        }
    }
}

// Цвета Win32 в порядке BGR. Системная кисть не требует выделения ресурсов на каждом кадре.
const PAPER: u32 = 0xe9f1f8;
const FIELD: u32 = 0xf6fcff;
const MINT: u32 = 0xd5ebcc;
const ROSE: u32 = 0xeceeff;
const ROSE_SELECTED: u32 = 0xd0d5f8;
const INK: u32 = 0x484031;
const MUTED_INK: u32 = 0xb6b2ae;

unsafe fn palette(msg: u32, w: WPARAM, l: LPARAM) -> Option<isize> {
    let background = match msg {
        WM_CTLCOLORDLG => PAPER,
        WM_CTLCOLORSTATIC if !matches!(GetDlgCtrlID(l as HWND), DETAILS | 146) => PAPER,
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX | WM_CTLCOLORSTATIC => FIELD,
        _ => return None,
    };
    let dc = w as HDC;
    SetBkColor(dc, background);
    SetTextColor(dc, INK);
    SetDCBrushColor(dc, background);
    Some(GetStockObject(DC_BRUSH) as isize)
}

unsafe extern "system" fn procedure(window: HWND, msg: u32, w: WPARAM, l: LPARAM) -> isize {
    if let Some(brush) = palette(msg, w, l) {
        return brush;
    }
    if msg == WM_GETMINMAXINFO && !GetDlgItem(window, LIST).is_null() {
        layout::minimum(window, l);
        return 1;
    }
    if msg == WM_DRAWITEM {
        let item = &*(l as *const DRAWITEMSTRUCT);
        if w == DIVIDER as usize {
            layout::draw_divider(item);
            return 1;
        }
        if w == LIST as usize {
            draw(item);
            return 1;
        }
        return icons::button(item) as isize;
    }
    if msg == WM_INITDIALOG {
        SetWindowLongPtrW(window, GWLP_USERDATA, l);
    }
    let ptr = GetWindowLongPtrW(window, GWLP_USERDATA) as *const RefCell<Panel<'_>>;
    if ptr.is_null() {
        return 0;
    }
    // У родителя остаются таймер сессий и горячие клавиши, пока открыт редактор.
    if msg == WM_COMMAND && w == PARTY_SETTINGS as usize {
        let panel = &*ptr;
        if panel.try_borrow().is_ok_and(|p| !p.closing) {
            if let Err(error) = party_window::open(window, panel) {
                if let Ok(p) = panel.try_borrow() {
                    let _ = p
                        .log
                        .record(format_args!("event=party_screen_error error={error:?}"));
                }
                message(window, &error, MB_ICONERROR);
            }
        }
        return 1;
    }
    // Системные уведомления и модальные окна могут повторно войти в процедуру.
    let Ok(mut panel) = (*ptr).try_borrow_mut() else {
        return 0;
    };
    match panel.handle(window, msg, w, l) {
        Ok(done) => done as isize,
        Err(error) => {
            let _ = panel
                .log
                .record(format_args!("event=panel_error error={error:?}"));
            if msg == WM_INITDIALOG {
                panel.init_error = Some(error);
                EndDialog(window, 0);
            } else {
                message(window, &error, MB_ICONERROR);
            }
            1
        }
    }
}

unsafe fn list_text(item: &DRAWITEMSTRUCT) -> Option<Vec<u16>> {
    if item.itemID == u32::MAX {
        return None;
    }
    let send_item = |kind, l| SendMessageW(item.hwndItem, kind, item.itemID as usize, l);
    let len = send_item(LB_GETTEXTLEN, 0);
    if !(0..=65536).contains(&len) {
        return None;
    }
    let mut text = vec![0u16; len as usize + 1];
    if send_item(LB_GETTEXT, text.as_mut_ptr() as isize) < 0 {
        return None;
    }
    text.truncate(len as usize);
    Some(text)
}

unsafe fn draw(item: &DRAWITEMSTRUCT) {
    let Some(text) = list_text(item) else {
        return;
    };
    let selected = item.itemState & ODS_SELECTED != 0;

    let dc = item.hDC;
    let saved = SaveDC(dc);
    let mut rect = item.rcItem;
    let data = SendMessageW(item.hwndItem, LB_GETITEMDATA, item.itemID as usize, 0);
    let dead = data >= 0 && data as u8 & super::Badge::Skull as u8 != 0;
    let background = match (dead, selected) {
        (true, true) => ROSE_SELECTED,
        (true, false) => ROSE,
        (false, true) => MINT,
        (false, false) => FIELD,
    };
    SetDCBrushColor(dc, background);
    FillRect(dc, &rect, GetStockObject(DC_BRUSH));
    SetBkMode(dc, TRANSPARENT as i32);
    if data >= 0 {
        icons::row(dc, &mut rect, data as u64, background);
    }
    let name_color = if dead {
        0x2417c2
    } else if data >= 0 && super::muted_name(data as u8) {
        MUTED_INK
    } else {
        INK
    };
    SetTextColor(dc, name_color);
    rect.right -= 4;
    DrawTextW(
        dc,
        text.as_ptr(),
        text.len() as i32,
        &mut rect,
        DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
    RestoreDC(dc, saved);
}

unsafe fn append_game_actions(menu: HMENU, offset: usize, choices: &[GameAction]) {
    let mut transfer: HMENU = std::ptr::null_mut();
    let mut expel: HMENU = std::ptr::null_mut();
    for (index, action) in choices.iter().enumerate() {
        let id = GAME_FIRST as usize + offset + index;
        let (submenu, title, name) = match action {
            GameAction::Transfer(_, name) => (&mut transfer, "Передать лидерство", name),
            GameAction::Expel(_, name) => (&mut expel, "Исключить из группы", name),
            _ => {
                AppendMenuW(menu, MF_STRING, id, wide(&action.label()).as_ptr());
                continue;
            }
        };
        if (*submenu).is_null() {
            let popup = CreatePopupMenu();
            if popup.is_null() {
                continue;
            }
            if AppendMenuW(menu, MF_POPUP, popup as usize, wide(title).as_ptr()) == 0 {
                DestroyMenu(popup);
                continue;
            }
            *submenu = popup;
        }
        AppendMenuW(
            *submenu,
            MF_STRING,
            id,
            wide(&name.replace('&', "&&")).as_ptr(),
        );
    }
}

impl Panel<'_> {
    fn handle(&mut self, window: HWND, msg: u32, w: usize, l: LPARAM) -> Result<bool, String> {
        match msg {
            WM_INITDIALOG => {
                unsafe {
                    if !layout::install(window) {
                        self.log
                            .record("event=panel_divider_unavailable code=ERR-IG-024")?;
                    }
                    layout::update(window, &mut self.splitter, WM_SIZE, 0);
                }
                self.tooltip = unsafe { tooltip::install(window, self.log)? };
                for name in ["По имени", "По статусу"] {
                    send(window, SORT, CB_ADDSTRING, 0, wide(name).as_ptr() as isize);
                }
                send(window, SORT, CB_SETCURSEL, 0, 0);
                let mut units = RECT {
                    bottom: 10,
                    ..Default::default()
                };
                unsafe {
                    MapDialogRect(window, &mut units);
                }
                send(window, LIST, LB_SETITEMHEIGHT, 0, units.bottom as isize);
                send(window, OVERVIEW, BM_SETCHECK, 1, 0);
                if unsafe { SetTimer(window, 1, 250, None) } == 0 {
                    return Err("ERR-IG-024: таймер панели недоступен.".into());
                }
            }
            WM_SIZE | layout::CHANGE => {
                let event = if msg == WM_SIZE { WM_SIZE } else { w as u32 };
                unsafe {
                    layout::update(window, &mut self.splitter, event, l);
                }
                return Ok(true);
            }
            tooltip::HOVER => {
                self.update_tooltip(w != 0);
                return Ok(true);
            }
            WM_CLOSE => self.close(window),
            WM_HOTKEY if !self.closing && matches!(w as i32, PAUSE | STOP) => {
                self.action(window, w as i32)?
            }
            WM_CONTEXTMENU if !self.closing && w as HWND == unsafe { GetDlgItem(window, LIST) } => {
                self.context_menu(window, l)?;
            }
            WM_TIMER => {
                // LISTBOX меняет выбор при нажатии, но уведомляет родителя при отпускании.
                // Между этими событиями нельзя переставлять строки и возвращать старый выбор.
                if unsafe { GetCapture() == GetDlgItem(window, LIST) } {
                    return Ok(true);
                }
                let finished = self
                    .jobs
                    .iter()
                    .filter(|(_, job)| job.is_finished())
                    .map(|(&id, _)| id)
                    .collect::<Vec<_>>();
                for id in finished {
                    let entry = self.registry.0.get_mut(&id).unwrap();
                    let result = self.jobs.remove(&id).unwrap().join().unwrap_or_else(|_| {
                        entry.watch.uncertain.store(true, Ordering::Release);
                        Err("ERR-IG-023: прерван поток сессии. Проверьте клиент.".into())
                    });
                    entry.result = Some(result);
                    if !entry.watch.uncertain.load(Ordering::Acquire) {
                        self.store.set_pending(id, None)?;
                    }
                    self.log.record(format_args!(
                        "event=panel_finished profile_id={id} success={}",
                        entry.result.as_ref().is_some_and(Result::is_ok)
                    ))?;
                }
                if !self.closing {
                    self.assembly.tick(&self.registry, Instant::now(), |leader, member| {
                        let _ = self.log.record(format_args!("event=party_invite_queued leader_profile={leader} member_profile={member}"));
                    });
                }
            }
            WM_COMMAND if !self.closing => {
                let id = (w & 0xffff) as i32;
                let event = (w >> 16) as u32;
                match (id, event) {
                    (IDCANCEL, _) => self.close(window),
                    (OVERVIEW | DIAGNOSTICS, 0) => self.page = id,
                    (SORT, CBN_SELCHANGE) => {
                        self.view.sort = send(window, SORT, CB_GETCURSEL, 0, 0) as usize
                    }
                    (LIST, LBN_SELCHANGE) => self
                        .view
                        .choose(send(window, LIST, LB_GETCURSEL, 0, 0) as usize),
                    (
                        ADD | EDIT | REMOVE | START | CREATE | STEP | PAUSE | STOP | LOGS | TOOLS
                        | SETTINGS,
                        0,
                    ) => self.action(window, id)?,
                    _ => return Ok(false),
                }
            }
            _ => return Ok(false),
        }
        if self.closing && self.jobs.is_empty() {
            unsafe {
                shortcuts(window, 0)?;
                KillTimer(window, 1);
                EndDialog(window, 1);
            }
        } else {
            self.render(window);
            self.update_tooltip(true);
            if msg == WM_INITDIALOG {
                self.log.record(format_args!(
                    "event=panel_ready list_tooltip={}",
                    self.tooltip.is_some()
                ))?;
            }
            let now = Instant::now();
            for (&profile, entry) in &self.registry.0 {
                let published = entry.watch.published.load(Ordering::Acquire);
                let state = entry.snapshot(now).0;
                let prior = self.seen.insert(profile, (published, state));
                if prior == Some((published, state)) {
                    continue;
                }
                let merged = published
                    .saturating_sub(prior.map_or(0, |p| p.0))
                    .saturating_sub(1);
                let age_ms = entry
                    .watch
                    .latest()
                    .map(|h| now.saturating_duration_since(h.at).as_millis());
                if let Err(error) = self.log.record(format_args!(
                    "event=panel_render profile_id={profile} state={state:?} sample={published} \
                     merged={merged} age_ms={age_ms:?}"
                )) {
                    for job in self.registry.0.values() {
                        job.watch.stop();
                    }
                    return Err(error);
                }
            }
        }
        Ok(true)
    }

    fn update_tooltip(&mut self, show: bool) {
        if let Some(tooltip) = &mut self.tooltip {
            if show && !self.closing {
                tooltip.refresh(&self.view.rows);
            } else {
                tooltip.hide();
            }
        }
    }

    fn launch_role(&mut self, window: HWND, role: &str, label: &str) -> Result<(), String> {
        let prepare =
            || role_launch::Batch::offline(&self.store, &self.registry, &self.profiles, role);
        let batch = prepare()?;
        let prompt = batch.prompt(label);
        if batch.ready.is_empty() {
            message(window, &prompt, MB_ICONINFORMATION);
            return Ok(());
        }
        if message(window, &prompt, MB_YESNO | MB_DEFBUTTON2) != IDYES {
            return Ok(());
        }
        if prepare()? != batch {
            return Err("ERR-IG-022: список изменился. Откройте меню заново.".into());
        }
        self.log.record(format_args!(
            "event=role_launch role={role} requested={} skipped={}",
            batch.ready.len(),
            batch.skipped.len()
        ))?;
        let mut errors = Vec::new();
        for profile in batch.ready {
            if let Err(error) = self.start_profile(&profile, false) {
                self.log.record(format_args!(
                    "event=role_start_failed profile_id={} error={error:?}",
                    profile.id
                ))?;
                errors.push(format!("{} — {error}", profile.character));
            }
        }
        if !errors.is_empty() {
            message(window, &errors.join("\n"), MB_ICONWARNING);
        }
        Ok(())
    }

    fn context_menu(&mut self, window: HWND, coords: LPARAM) -> Result<(), String> {
        let list = unsafe { GetDlgItem(window, LIST) };
        let mut point = POINT {
            x: coords as i16 as i32,
            y: (coords >> 16) as i16 as i32,
        };
        let keyboard = point.x == -1 && point.y == -1;
        let index = if keyboard {
            send(window, LIST, LB_GETCURSEL, 0, 0) as usize
        } else {
            if unsafe { ScreenToClient(list, &mut point) } == 0 {
                return Ok(());
            }
            let packed = (point.y as isize) << 16 | point.x as u16 as isize;
            let hit = send(window, LIST, LB_ITEMFROMPOINT, 0, packed);
            if hit >> 16 != 0 {
                return Ok(());
            }
            hit as usize
        };
        let Some(clicked) = self.view.rows.get(index).cloned() else {
            return Ok(());
        };
        let mut rect = RECT::default();
        if send(
            window,
            LIST,
            LB_GETITEMRECT,
            index,
            std::ptr::from_mut(&mut rect) as isize,
        ) < 0
        {
            return Ok(());
        }
        if keyboard {
            point = POINT {
                x: rect.left + 8,
                y: rect.bottom,
            };
        } else if point.y < rect.top || point.y >= rect.bottom {
            // LB_ITEMFROMPOINT на пустом участке возвращает ближайшую строку.
            return Ok(());
        }
        if unsafe { ClientToScreen(list, &mut point) } == 0 {
            return Ok(());
        }
        let guest = (clicked.marker == super::Marker::Guest).then_some(clicked.text.as_str());
        let group_menu = clicked.marker == super::Marker::Header || guest.is_some();
        let launch_menu = clicked.marker == super::Marker::Header && clicked.group == Group::Off;
        if let Some(id) = clicked.id {
            self.view.selected = Some(id);
            self.render(window);
        } else if !launch_menu && (!group_menu || !matches!(clicked.group, Group::Active(..))) {
            return Ok(());
        }
        // Временное представление включает участников даже свёрнутой группы.
        let mut current = View::default();
        let now = Instant::now();
        current.refresh(&self.profiles, &self.registry, now);
        let editable = self
            .profiles
            .iter()
            .any(|p| Some(p.id) == clicked.id && !self.registry.busy(p));
        let offline = self
            .profiles
            .iter()
            .find(|p| Some(p.id) == clicked.id && !self.jobs.contains_key(&p.id));
        let saved = offline.map(|p| self.store.roles(p)).transpose()?;
        let mut commands = Vec::new();
        let mut orders = orders::Orders::default();
        let command = unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return Err("ERR-IG-024: не удалось открыть меню.".into());
            }
            if launch_menu || saved.is_some() {
                let title = if launch_menu {
                    "Войти по роли"
                } else {
                    "Роли профиля"
                };
                let roles = profile_roles(saved.as_deref().unwrap_or_default());
                if let Some(sub) = orders::submenu(menu, title) {
                    for (index, &(key, label)) in ROLES.iter().enumerate() {
                        let flags = if roles.contains(key) {
                            MF_CHECKED
                        } else {
                            MF_STRING
                        };
                        AppendMenuW(
                            sub,
                            flags,
                            ROLE_FIRST as usize + index,
                            wide(label).as_ptr(),
                        );
                    }
                }
            }
            if group_menu && !launch_menu && guest.is_none() {
                orders.group(menu, &current, &self.registry, &clicked.group);
            }
            let mut others: HMENU = std::ptr::null_mut();
            for row in current.rows.iter().filter(|row| row.group == clicked.group) {
                let Some(id) = row.id else { continue };
                let on_member = !group_menu && row.id != clicked.id;
                if on_member && !matches!(clicked.group, Group::Active(..)) {
                    continue;
                }
                let Some(before) = self
                    .registry
                    .0
                    .get(&id)
                    .and_then(|entry| entry.snapshot(now).1)
                else {
                    continue;
                };
                if super::group(
                    &self.registry.0[&id].profile.world,
                    State::Online,
                    Some(&before),
                ) != clicked.group
                {
                    continue;
                }
                let watch = &self.registry.0[&id].watch;
                let subject = if on_member {
                    Some(clicked.text.as_str())
                } else {
                    guest
                };
                let mut choices = row.menu_actions(&before, group_menu || on_member);
                if let Some(name) = subject {
                    choices.retain(|a| matches!(a, GameAction::Transfer(_, n) | GameAction::Expel(_, n) if n.eq_ignore_ascii_case(name)));
                }
                if on_member && others.is_null() {
                    let Some(popup) = orders::submenu(menu, "Действия над персонажем")
                    else {
                        continue;
                    };
                    others = popup;
                }
                let target = if group_menu || on_member {
                    let sub = CreatePopupMenu();
                    if sub.is_null() {
                        continue;
                    }
                    if AppendMenuW(
                        if on_member { others } else { menu },
                        MF_POPUP,
                        sub as usize,
                        wide(&row.text.replace('&', "&&")).as_ptr(),
                    ) == 0
                    {
                        DestroyMenu(sub);
                        continue;
                    }
                    sub
                } else {
                    menu
                };
                orders.actor(target, &self.registry, id, &before, row.leader, subject);
                if !watch.can_act() || watch.context_busy() {
                    AppendMenuW(
                        target,
                        MF_GRAYED,
                        0,
                        wide("Пауза или выполняется команда").as_ptr(),
                    );
                    continue;
                }
                append_game_actions(target, commands.len(), &choices);
                commands.extend(
                    choices
                        .into_iter()
                        .map(|action| (id, &row.text, before.clone(), action)),
                );
            }
            if group_menu {
                if GetMenuItemCount(menu) == 0 {
                    AppendMenuW(menu, MF_GRAYED, 0, wide("Нет доступных действий").as_ptr());
                }
            } else {
                if !commands.is_empty() {
                    AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                }
                let flags = if editable { MF_STRING } else { MF_GRAYED };
                AppendMenuW(menu, flags, EDIT as usize, wide("✎  Изменить…").as_ptr());
                AppendMenuW(menu, flags, REMOVE as usize, wide("×  Удалить…").as_ptr());
            }
            let command = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                0,
                window,
                std::ptr::null(),
            );
            DestroyMenu(menu);
            command
        };
        if let Some(&(role, label)) = ROLES.get((command - ROLE_FIRST) as usize) {
            if launch_menu {
                return self.launch_role(window, role, label);
            }
            if let Some(profile) = offline {
                let roles = role_launch::toggle(&self.store, profile, role)?;
                self.log.record(format_args!(
                    "event=profile_role profile_id={} role={role} enabled={}",
                    profile.id,
                    roles.contains(role)
                ))?;
            }
            return Ok(());
        }
        if (200..GAME_FIRST).contains(&command) {
            return orders.execute(window, command, self);
        }
        if editable && self.view.selected == clicked.id && matches!(command, EDIT | REMOVE) {
            self.action(window, command)?;
        } else if let Some((id, name, before, action)) =
            commands.into_iter().nth((command - GAME_FIRST) as usize)
        {
            let prompt = format!("{name}\n{}?", action.label());
            if message(window, &prompt, MB_YESNO | MB_DEFBUTTON2) == IDYES {
                let kind = action.kind();
                let accepted = self.registry.0.get(&id).is_some_and(|entry| {
                    entry.result.is_none() && entry.watch.request_context(before, action)
                });
                self.log.record(format_args!(
                    "event=context_requested profile_id={id} action={kind} accepted={accepted}"
                ))?;
                if !accepted {
                    return Err("ERR-IG-022: состояние персонажа или группы изменилось. Откройте меню заново.".into());
                }
            }
        }
        Ok(())
    }

    fn close(&mut self, window: HWND) {
        if self.jobs.is_empty()
            || message(
                window,
                "Остановить активные сессии и выйти из Eidolon?",
                MB_YESNO | MB_DEFBUTTON2,
            ) == IDYES
        {
            self.closing = true;
            for a in self.registry.0.values() {
                a.watch.stop();
            }
        }
    }

    fn start_profile(&mut self, profile: &Profile, create: bool) -> Result<(), String> {
        if self.registry.busy(profile) {
            return Err("ERR-IG-022: аккаунт занят или выход не подтверждён.".into());
        }
        let id = profile.id;
        let root = self.root.to_owned();
        let directory = run_log::create_run_directory(&root.join("logs"), "panel")
            .map_err(|e| format!("ERR-IG-024: каталог попытки: {e}"))?;
        let attempt = directory
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("ERR-IG-024: нет ID попытки.")?;
        self.log.record(format_args!(
            "event=panel_start profile_id={id} attempt={attempt} create={}",
            create
        ))?;
        let settings = self.store.party_settings(profile)?;
        let roles = profile_roles(&settings.roles);
        self.store.set_pending(id, Some(attempt))?;
        let watch = self.registry.reserve(profile, directory.clone())?;
        watch.invite_policy.lock().unwrap().allowed = settings.allowed;
        watch.team.lock().unwrap().roles = roles;
        self.seen.remove(&id);
        watch.create.store(create, Ordering::Release);
        let profile = profile.clone();
        let job = std::thread::Builder::new()
            .name(format!("profile-{id}"))
            .spawn(move || release_login::run_profile(&root, &directory, &profile, watch));
        match job {
            Ok(handle) => {
                self.jobs.insert(id, handle);
            }
            Err(error) => {
                let message = format!("ERR-IG-023: поток запуска: {error}");
                self.registry.0.get_mut(&id).unwrap().result = Some(Err(message.clone()));
                self.store.set_pending(id, None)?;
                return Err(message);
            }
        }
        Ok(())
    }

    fn action(&mut self, window: HWND, action: i32) -> Result<(), String> {
        let selected = self
            .profiles
            .iter()
            .find(|p| Some(p.id) == self.view.selected);
        if matches!(action, TOOLS | SETTINGS) && self.jobs.is_empty() {
            if action == SETTINGS {
                self.active_classes = 0;
                super::artwork::load(&self.app, 0);
            }
            return tools::open(
                window,
                self.root,
                self.log,
                action == SETTINGS,
                &mut self.hotkey,
            );
        }
        if action == LOGS {
            let path = selected
                .and_then(|p| self.registry.0.get(&p.id))
                .map(|a| a.directory.clone())
                .unwrap_or_else(|| self.root.join("logs"));
            std::process::Command::new(
                std::path::PathBuf::from(
                    std::env::var_os("SystemRoot").ok_or("ERR-IG-024: нет каталога Windows.")?,
                )
                .join("explorer.exe"),
            )
            .arg(path)
            .spawn()
            .map_err(|e| format!("ERR-IG-024: открыть журнал: {e}"))?;
            return Ok(());
        }
        if action == ADD || action == EDIT {
            let previous = if action == EDIT {
                Some(selected.ok_or("Выберите профиль.")?)
            } else {
                None
            };
            if previous.is_some_and(|p| self.registry.busy(p)) {
                return Err("Профиль занят.".into());
            }
            match editor::edit(window, &mut self.store, previous, &self.registry)? {
                Some(editor::Change::Profile(id)) => {
                    self.profiles = self.store.list()?;
                    self.refresh_assembly()?;
                    self.registry.0.remove(&id);
                    self.view.selected = Some(id);
                    self.log
                        .record(format_args!("event=panel_profile_saved profile_id={id}"))?;
                }
                Some(editor::Change::Password) => {
                    self.profiles = self.store.list()?;
                    self.log
                        .record(format_args!("event=panel_password_updated"))?;
                }
                Some(editor::Change::Forgotten) => {
                    self.log
                        .record(format_args!("event=panel_login_forgotten"))?;
                }
                None => {}
            }
            return Ok(());
        }
        let Some(profile) = selected else {
            return Ok(());
        };
        let id = profile.id;
        match action {
            REMOVE if !self.registry.busy(profile) => {
                if message(
                    window,
                    "Удалить профиль? Учётная запись останется в Windows.",
                    MB_YESNO | MB_DEFBUTTON2,
                ) == IDYES
                {
                    self.store.remove(profile)?;
                    self.registry.0.remove(&id);
                    self.profiles = self.store.list()?;
                    self.refresh_assembly()?;
                    self.view.selected = None;
                    self.log
                        .record(format_args!("event=panel_profile_removed profile_id={id}"))?;
                }
            }
            START | CREATE if !self.registry.busy(profile) => {
                if action == CREATE {
                    let prompt = format!(
                        "Создать персонажа {} на LS [x10] для аккаунта №{} и войти в мир? \
                         Человек, воин, мужчина, стандартная внешность. Будет занят один слот.",
                        profile.character, profile.account
                    );
                    if message(window, &prompt, MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING) != IDYES
                    {
                        return Ok(());
                    }
                }
                self.start_profile(&profile.clone(), action == CREATE)?;
            }
            STEP | PAUSE => {
                if let Some(entry) = self.registry.0.get(&id) {
                    let watch = &entry.watch;
                    if entry.snapshot(Instant::now()).0 == State::Online {
                        if action == PAUSE {
                            let active = !watch.paused.fetch_xor(true, Ordering::AcqRel);
                            self.log.record(format_args!(
                                "event=panel_pause_requested profile_id={id} active={active}"
                            ))?;
                        } else if watch.request_step() {
                            self.log.record(format_args!(
                                "event=panel_step_requested profile_id={id}"
                            ))?;
                        }
                    }
                }
            }
            STOP => {
                if let Some(entry) = self.registry.0.get(&id) {
                    entry.watch.stop();
                    self.log
                        .record(format_args!("event=panel_stop profile_id={id}"))?;
                }
            }
            _ => (),
        }
        Ok(())
    }

    fn render(&mut self, window: HWND) {
        self.view
            .refresh(&self.profiles, &self.registry, Instant::now());
        let classes = self
            .view
            .rows
            .iter()
            .filter_map(|row| row.class_id)
            .filter(|&id| id <= 118)
            .fold(0u128, |set, id| set | (1u128 << id));
        if self.active_classes != classes {
            self.active_classes = classes;
            let (loaded, invalid) = super::artwork::load(&self.app, classes);
            let _ = self.log.record(format_args!(
                "event=class_icons loaded={loaded} invalid={invalid}"
            ));
        }
        let index = self
            .view
            .selected
            .and_then(|id| self.view.rows.iter().position(|row| row.id == Some(id)));
        let selected = self
            .profiles
            .iter()
            .find(|p| Some(p.id) == self.view.selected);
        let editable = selected.is_some_and(|p| !self.registry.busy(p));
        let live = selected
            .and_then(|p| self.registry.0.get(&p.id))
            .filter(|a| !self.closing && a.snapshot(Instant::now()).0 == State::Online);
        let paused = live.is_some_and(|a| a.watch.paused.load(Ordering::Acquire));
        enable(window, PAUSE, live.is_some());
        if paused != self.pause_shown {
            set(
                window,
                PAUSE,
                if paused {
                    "Продолжить"
                } else {
                    "Пауза"
                },
            );
            unsafe {
                let button = GetDlgItem(window, PAUSE);
                SetWindowLongPtrW(button, GWLP_USERDATA, paused as isize);
                InvalidateRect(button, std::ptr::null(), 0);
            }
            self.pause_shown = paused;
        }
        enable(window, START, editable && !self.closing);
        enable(window, TOOLS, self.jobs.is_empty() && !self.closing);
        enable(window, SETTINGS, self.jobs.is_empty() && !self.closing);
        let menu = unsafe { GetMenu(window) };
        let profile_menu = unsafe { GetSubMenu(menu, 0) };
        let step_allowed = live.is_some_and(|a| {
            a.watch.can_act() && !a.watch.context_busy() && !a.watch.team.lock().unwrap().active()
        });
        for (id, allowed) in [(CREATE, editable), (STEP, step_allowed)] {
            let enabled = allowed && !self.closing;
            let current = unsafe { GetMenuState(profile_menu, id as u32, MF_BYCOMMAND) };
            if (current & (MF_GRAYED | MF_DISABLED) == 0) != enabled {
                let flags = if enabled { MF_ENABLED } else { MF_GRAYED };
                unsafe { EnableMenuItem(profile_menu, id as u32, MF_BYCOMMAND | flags) };
            }
        }
        enable(
            window,
            STOP,
            !self.closing && selected.is_some_and(|p| self.jobs.contains_key(&p.id)),
        );
        enable(window, ADD, !self.closing);
        enable(
            window,
            PARTY_SETTINGS,
            !self.closing && !self.profiles.is_empty(),
        );
        let mut changed = false;
        for (i, row) in self.view.rows.iter().enumerate() {
            let data = row.drawing_data();
            let line = (row.text.clone(), data);
            if self.rendered.get(i) == Some(&line) {
                continue;
            }
            if self
                .rendered
                .get(i)
                .is_some_and(|(text, _)| text == &row.text)
            {
                self.rendered[i] = line;
                send(window, LIST, LB_SETITEMDATA, i, data as isize);
                let mut rect = RECT::default();
                if send(
                    window,
                    LIST,
                    LB_GETITEMRECT,
                    i,
                    std::ptr::from_mut(&mut rect) as isize,
                ) >= 0
                {
                    unsafe {
                        InvalidateRect(GetDlgItem(window, LIST), &rect, 0);
                    }
                }
                continue;
            }
            if i < self.rendered.len() {
                send(window, LIST, LB_DELETESTRING, i, 0);
                self.rendered[i] = line;
            } else {
                self.rendered.push(line);
            }
            send(
                window,
                LIST,
                LB_INSERTSTRING,
                i,
                wide(&row.text).as_ptr() as isize,
            );
            send(window, LIST, LB_SETITEMDATA, i, data as isize);
            changed = true;
        }
        while self.rendered.len() > self.view.rows.len() {
            self.rendered.pop();
            send(window, LIST, LB_DELETESTRING, self.rendered.len(), 0);
            changed = true;
        }
        if self.view.sync_selection(index, changed)
            && index.map_or(-1, |i| i as isize) != send(window, LIST, LB_GETCURSEL, 0, 0)
        {
            send(window, LIST, LB_SETCURSEL, index.unwrap_or(usize::MAX), 0);
        }
        let detail = index
            .map(|i| {
                let row = &self.view.rows[i];
                match self.page {
                    DIAGNOSTICS => row.diagnostics.as_str(),
                    _ => row.overview.as_str(),
                }
            })
            .unwrap_or(if self.profiles.is_empty() {
                "Нажмите +, чтобы добавить персонажа."
            } else {
                "Выберите персонажа. Заголовок группы сворачивает список."
            });
        if detail != self.detail {
            set(window, DETAILS, detail);
            self.detail = detail.into();
        }
    }
}
