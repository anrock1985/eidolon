use super::super::scenarios::{Action, ACTIONS};
use super::{dialog, enable, get, message, send, set, wide};
use crate::console::Control;
use crate::geodata::{self, Question};
use crate::release_login::{self, client_path, credential_store, Acceptance};
use crate::run_log::{self, RunLog};
use std::cell::RefCell;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED,
};
use windows_sys::Win32::UI::Controls::{EM_SCROLLCARET, EM_SETLIMITTEXT, EM_SETSEL};
use windows_sys::Win32::UI::Shell::{
    SHBrowseForFolderW, SHGetPathFromIDListEx, BFFM_INITIALIZED, BFFM_SETSELECTIONW,
    BIF_NEWDIALOGSTYLE, BIF_NONEWFOLDERBUTTON, BIF_RETURNONLYFSDIRS, BROWSEINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[path = "gallery.rs"]
mod gallery;

const LIST: i32 = 140;
const HINT: i32 = 141;
const LABEL: i32 = 142;
const NAME: i32 = 143;
const START: i32 = 144;
const STOP: i32 = 145;
const OUTPUT: i32 = 146;
const LOGS: i32 = 147;
const GAME: i32 = 171;
const BROWSE: i32 = 172;
const SAVE: i32 = 173;
const REBUILD: i32 = 174;
const IMPORT: i32 = 175;
const GALLERY: i32 = 176;

unsafe extern "system" fn select_initial(window: HWND, msg: u32, _: LPARAM, path: LPARAM) -> i32 {
    if msg == BFFM_INITIALIZED {
        SendMessageW(window, BFFM_SETSELECTIONW, 1, path);
    }
    0
}

fn browse(window: HWND) -> Result<(), String> {
    let title = wide("Выберите корневую папку игры Lineage II");
    let initial = wide(&get(window, GAME));
    let mut buffer = vec![0u16; 4096];
    let mut info = BROWSEINFOW {
        hwndOwner: window,
        lpszTitle: title.as_ptr(),
        ulFlags: BIF_NEWDIALOGSTYLE | BIF_NONEWFOLDERBUTTON | BIF_RETURNONLYFSDIRS,
        lpfn: Some(select_initial),
        lParam: initial.as_ptr() as LPARAM,
        ..Default::default()
    };
    // Выбор папки синхронный. Обе строки живут до возврата из Shell.
    unsafe {
        if CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) < 0 {
            return Err("ERR-IG-024: диалог выбора папки недоступен. Введите путь в поле.".into());
        }
        let item = SHBrowseForFolderW(&raw mut info);
        let selected = !item.is_null()
            && SHGetPathFromIDListEx(item, buffer.as_mut_ptr(), buffer.len() as u32, 0) != 0;
        CoTaskMemFree(item.cast());
        CoUninitialize();
        if selected {
            SetDlgItemTextW(window, GAME, buffer.as_ptr());
        } else if !item.is_null() {
            return Err("ERR-IG-001: укажите доступную папку на диске.".into());
        }
    }
    Ok(())
}

#[derive(Default)]
struct MapForm {
    folder: String,
    rebuild: bool,
    source: String,
    regions: String,
}

struct Job {
    assets: bool,
    handle: JoinHandle<Result<(), String>>,
    stop: Arc<AtomicBool>,
    lines: mpsc::Receiver<String>,
    confirm: mpsc::Receiver<(String, mpsc::Sender<bool>)>,
}

const HOTKEYS: i32 = 161;

struct Tools<'a> {
    hotkey: &'a mut usize,
    settings: bool,
    root: &'a Path,
    log: &'a RunLog,
    job: Option<Job>,
    closing: bool,
    text: String,
}

pub(super) fn open(
    parent: HWND,
    root: &Path,
    log: &RunLog,
    settings: bool,
    hotkey: &mut usize,
) -> Result<(), String> {
    let state = RefCell::new(Tools {
        hotkey,
        settings,
        root,
        log,
        job: None,
        closing: false,
        text: String::new(),
    });
    dialog(if settings { 106 } else { 103 }, parent, procedure, &state)?;
    Ok(())
}

unsafe extern "system" fn procedure(window: HWND, msg: u32, w: WPARAM, l: LPARAM) -> isize {
    if let Some(brush) = super::palette(msg, w, l) {
        return brush;
    }
    if msg == WM_INITDIALOG {
        SetWindowLongPtrW(window, GWLP_USERDATA, l);
    }
    let ptr = GetWindowLongPtrW(window, GWLP_USERDATA) as *const RefCell<Tools<'_>>;
    if ptr.is_null() {
        return 0;
    }
    let Ok(mut tools) = (*ptr).try_borrow_mut() else {
        return 0;
    };
    match tools.handle(window, msg, w) {
        Ok(done) => done as isize,
        Err(error) => {
            let _ = tools
                .log
                .record(format_args!("event=scenario_ui_error error={error:?}"));
            message(window, &error, MB_ICONERROR);
            if msg == WM_INITDIALOG {
                EndDialog(window, 0);
            }
            1
        }
    }
}

impl Tools<'_> {
    fn action(&self, window: HWND) -> Result<(&'static str, Action), String> {
        if self.settings {
            return Ok(("Подготовка геодаты клиента", Action::Map));
        }
        ACTIONS
            .get(send(window, LIST, LB_GETCURSEL, 0, 0) as usize)
            .copied()
            .ok_or_else(|| "ERR-IG-001: выберите сценарий.".into())
    }

    fn buttons(&self, window: HWND) -> Result<(), String> {
        let (_, action) = self.action(window)?;
        let idle = self.job.is_none();
        if self.settings {
            let importing = self.job.as_ref().is_some_and(|job| job.assets);
            for id in [GAME, BROWSE, SAVE, START, REBUILD, GALLERY] {
                enable(window, id, idle);
            }
            enable(
                window,
                IMPORT,
                idle || importing
                    && self
                        .job
                        .as_ref()
                        .is_some_and(|j| !j.stop.load(Ordering::Acquire)),
            );
            set(
                window,
                IMPORT,
                if importing {
                    "Отмена"
                } else {
                    "Импорт"
                },
            );
            return Ok(());
        }
        set(window, HINT, action.hint());
        for id in [NAME, LABEL] {
            unsafe {
                ShowWindow(
                    GetDlgItem(window, id),
                    if action.creates() { SW_SHOW } else { SW_HIDE },
                );
            }
            enable(window, id, idle);
        }
        for id in [LIST, START] {
            enable(window, id, idle);
        }
        enable(
            window,
            STOP,
            self.job.as_ref().is_some_and(|job| {
                matches!(action, Action::Game(_)) && !job.stop.load(Ordering::Acquire)
            }),
        );
        Ok(())
    }

    fn refresh_text(&mut self, window: HWND) {
        if self.text.len() > 32000 {
            let mut start = self.text.len() - 24000;
            while !self.text.is_char_boundary(start) {
                start += 1;
            }
            self.text.drain(..start);
        }
        let visible = self.text.replace("\r\n", "\n").replace('\n', "\r\n");
        set(window, OUTPUT, &visible);
        send(
            window,
            OUTPUT,
            EM_SETSEL,
            visible.encode_utf16().count(),
            -1,
        );
        send(window, OUTPUT, EM_SCROLLCARET, 0, 0);
    }

    fn handle(&mut self, window: HWND, msg: u32, w: usize) -> Result<bool, String> {
        let command = (w & 0xffff) as i32;
        match (msg, command, (w >> 16) as u32) {
            (WM_COMMAND, HOTKEYS, CBN_SELCHANGE) if self.settings => {
                let index = send(window, HOTKEYS, CB_GETCURSEL, 0, 0) as usize;
                if let Err(error) = unsafe { super::shortcuts(GetParent(window), index) } {
                    *self.hotkey = 0;
                    send(window, HOTKEYS, CB_SETCURSEL, 0, 0);
                    return Err(error);
                }
                *self.hotkey = index;
            }
            (WM_INITDIALOG, _, _) => {
                if self.settings {
                    for name in [
                        "Без сочетаний",
                        "Ctrl + Alt + F6 / F7",
                        "Ctrl + Alt + F8 / F9",
                        "Ctrl + Alt + F10 / F11",
                    ] {
                        send(
                            window,
                            HOTKEYS,
                            CB_ADDSTRING,
                            0,
                            wide(name).as_ptr() as isize,
                        );
                    }
                    send(window, HOTKEYS, CB_SETCURSEL, *self.hotkey, 0);
                    send(window, GAME, EM_SETLIMITTEXT, 4095, 0);
                    match client_path::game() {
                        Ok(game) => set(window, GAME, &game.to_string_lossy()),
                        Err(error) => self.text = error,
                    }
                    match geodata::directory(self.root) {
                        Ok(folder) => {
                            let file = folder.join("interlude.geodata.db");
                            if file.is_file() {
                                self.text
                                    .push_str(&format!("\nОбщая база: {}", file.display()));
                            } else {
                                self.text
                                    .push_str("\nОбщая база не найдена. Нажмите «Геодата».");
                            }
                        }
                        Err(error) => self.text.push_str(&format!("\n{error}")),
                    }
                    self.refresh_text(window);
                } else {
                    for (index, (title, _)) in ACTIONS.iter().enumerate() {
                        let row =
                            send(window, LIST, LB_ADDSTRING, 0, wide(title).as_ptr() as isize);
                        if row != index as isize {
                            return Err("ERR-IG-024: список сценариев недоступен.".into());
                        }
                    }
                    send(window, LIST, LB_SETCURSEL, 0, 0);
                    send(window, NAME, EM_SETLIMITTEXT, 64, 0);
                }
                if unsafe { SetTimer(window, 1, 150, None) } == 0 {
                    return Err("ERR-IG-024: таймер окна сценариев недоступен.".into());
                }
                self.buttons(window)?;
            }
            (WM_COMMAND, BROWSE, 0) if self.settings && self.job.is_none() => browse(window)?,
            (WM_COMMAND, SAVE, 0) if self.settings && self.job.is_none() => {
                let game = client_path::save(&get(window, GAME))?;
                set(window, GAME, &game.to_string_lossy());
                self.log.record("event=game_directory_saved")?;
                self.text = "Путь сохранён для всех профилей и сценариев. Для сверки карты нажмите «Геодата».".into();
                self.refresh_text(window);
            }
            (WM_COMMAND, LIST, LBN_SELCHANGE) => self.buttons(window)?,
            (WM_COMMAND, GALLERY, 0) if self.settings && self.job.is_none() => {
                gallery::open(window, Path::new(&get(window, GAME)), self.log)?;
            }
            (WM_COMMAND, IMPORT, 0) if self.settings => {
                if let Some(job) = &self.job {
                    if job.assets {
                        job.stop.store(true, Ordering::Release);
                        self.buttons(window)?;
                    }
                } else {
                    self.start(window, true)?;
                }
            }
            (WM_COMMAND, START, 0) if self.job.is_none() => self.start(window, false)?,
            (WM_COMMAND, LOGS, 0) => crate::release_menu::open_logs(self.root)?,
            (WM_COMMAND, STOP, 0) => {
                if let Some(job) = &self.job {
                    job.stop.store(true, Ordering::Release);
                }
                self.buttons(window)?;
            }
            (WM_TIMER, _, _) => self.tick(window)?,
            (WM_CLOSE, _, _) | (WM_COMMAND, IDCANCEL, _) => {
                if let Some(job) = &self.job {
                    if !job.assets && matches!(self.action(window)?.1, Action::Map) {
                        message(
                            window,
                            "Дождитесь окончания подготовки карты.",
                            MB_ICONINFORMATION,
                        );
                    } else if message(
                        window,
                        "Остановить сценарий и закрыть окно?",
                        MB_YESNO | MB_DEFBUTTON2,
                    ) == IDYES
                    {
                        job.stop.store(true, Ordering::Release);
                        self.closing = true;
                        self.buttons(window)?;
                    }
                } else {
                    self.closing = true;
                }
            }
            _ => return Ok(false),
        }
        if self.closing && self.job.is_none() {
            unsafe {
                KillTimer(window, 1);
                EndDialog(window, 1);
            }
        }
        Ok(true)
    }

    fn tick(&mut self, window: HWND) -> Result<(), String> {
        let Some(job) = self.job.as_ref() else {
            return Ok(());
        };
        if let Ok((prompt, reply)) = job.confirm.try_recv() {
            let confirmed =
                message(window, &prompt, MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING) == IDYES;
            let _ = reply.send(confirmed);
        }
        let old = self.text.len();
        let finished = job.handle.is_finished();
        for line in job.lines.try_iter() {
            self.text.push_str(&line);
        }
        if finished {
            let job = self.job.take().unwrap();
            let result = job
                .handle
                .join()
                .unwrap_or_else(|_| Err("ERR-IG-023: сценарий прерван.".into()));
            match result {
                Ok(()) => self.text.push_str("\nСценарий завершён."),
                Err(error) if error == crate::console::REPORTED_FAILURE => {
                    self.text
                        .push_str("\nСценарий завершился с ошибкой. Подробности в журнале.");
                }
                Err(error) => self.text.push_str(&format!("\nОшибка. {error}")),
            }
            self.buttons(window)?;
        }
        if self.text.len() != old {
            self.refresh_text(window);
        }
        Ok(())
    }

    fn start(&mut self, window: HWND, assets: bool) -> Result<(), String> {
        let (title, action) = self.action(window)?;
        let title = if assets {
            "Импорт текстур Interlude"
        } else {
            title
        };
        self.log
            .record(format_args!("event=scenario_selected title={title:?}"))?;
        let mut map = MapForm::default();
        let mut character = None;
        match action {
            Action::Account => {
                if dialog(104, window, account_form, &RefCell::new(()))? {
                    self.log.record("event=account_updated")?;
                    self.text = "Общая учётная запись LS сохранена в Windows.".into();
                    self.refresh_text(window);
                }
                return Ok(());
            }
            Action::Logs => return crate::release_menu::show_log_directories(self.root, self.log),
            Action::Map if self.settings => {
                let game = client_path::save(&get(window, GAME))?;
                map.source = game.to_string_lossy().into_owned();
                map.rebuild = send(window, REBUILD, BM_GETCHECK, 0, 0) == 1;
                set(window, GAME, &map.source);
                send(window, REBUILD, BM_SETCHECK, 0, 0);
                self.log.record("event=game_directory_saved")?;
            }
            Action::Map => {
                map.folder = geodata::directory(self.root)
                    .unwrap_or_else(|_| self.root.parent().unwrap_or(self.root).join("data"))
                    .to_string_lossy()
                    .into_owned();
                let form = RefCell::new(map);
                if !dialog(105, window, map_form, &form)? {
                    return Ok(());
                }
                map = form.into_inner();
            }
            Action::Game(_) if action.creates() => {
                let name = get(window, NAME).trim().to_owned();
                if !Acceptance::Create.accepts(&name) {
                    return Err("ERR-IG-001: введите допустимое имя до 16 символов. Имя основного персонажа зарезервировано.".into());
                }
                if message(
                    window,
                    &format!("Создать персонажа {name} на общей записи LS?"),
                    MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
                ) != IDYES
                {
                    return Ok(());
                }
                character = Some(name);
            }
            Action::Game(_) => (),
        }
        let settings = self.settings;
        let root = self.root.to_owned();
        let directory = run_log::create_run_directory(&root.join("logs"), "scenario")
            .map_err(|e| format!("ERR-IG-024: каталог сценария: {e}"))?;
        let log = RunLog::create(&directory.join("debug.log"))
            .map_err(|e| format!("ERR-IG-024: журнал сценария: {e}"))?;
        log.record(format_args!("event=scenario_started title={title:?}"))?;
        let (output, lines) = mpsc::sync_channel(256);
        let (questions, confirm) = mpsc::channel::<(String, mpsc::Sender<bool>)>();
        let stop = Arc::new(AtomicBool::new(false));
        let control = Control {
            stop: stop.clone(),
            output,
            character,
        };
        let handle = std::thread::Builder::new()
            .name("scenario".into())
            .spawn(move || {
                let confirm_map = |prompt: &str| -> Result<bool, String> {
                    let (tx, rx) = mpsc::channel();
                    questions
                        .send((format!("{prompt}\n«Нет» сохранит только черновик."), tx))
                        .map_err(|_| "ERR-IG-024: окно подтверждения закрыто.")?;
                    Ok(rx.recv().unwrap_or(false))
                };
                let result = match action {
                    Action::Game(mode) => release_login::start(&root, &log, mode, &control),
                    Action::Map if assets => gallery::import(&map.source,map.rebuild,&control,&log),
                    Action::Map if settings => geodata::prepare_client(
                        &root,
                        Path::new(&map.source),
                        map.rebuild,
                        |count, missing| {
                            confirm_map(&format!(
                                "Нет ресурсов для регионов {missing}. Подключить {count} готовых регионов вместо полной карты?"
                            ))
                        },
                        |line| {
                            log.record(format_args!("event=geodata_progress text={line:?}"))?;
                            control
                                .output
                                .send(format!("{line}\n"))
                                .map_err(|_| "ERR-IG-024: окно настроек закрыто.".to_owned())
                        },
                    )
                    .map_err(|e| format!("ERR-IG-034: {e}")),
                    Action::Map => geodata::prepare(
                        &root,
                        &log,
                        |field, prompt| match field {
                            Question::Destination => Ok(map.folder.clone()),
                            Question::Rebuild => Ok(if map.rebuild { "1" } else { "" }.into()),
                            Question::Source => Ok(map.source.clone()),
                            Question::Regions => Ok(map.regions.clone()),
                            Question::Publish => Ok(if confirm_map(prompt)? { "1" } else { "" }.into()),
                        },
                        |line| {
                            log.record(format_args!("event=geodata_progress text={line:?}"))?;
                            let _ = control.output.try_send(line.to_owned());
                            Ok(())
                        },
                    ),
                    _ => unreachable!(),
                };
                log.finish(format_args!("event=scenario_finished result={result:?}"))?;
                result
            })
            .map_err(|e| format!("ERR-IG-023: запуск сценария: {e}"))?;
        self.job = Some(Job {
            assets,
            handle,
            lines,
            stop,
            confirm,
        });
        self.text = format!("{title}\nЖурнал: {}\n", directory.display());
        self.refresh_text(window);
        self.buttons(window)
    }
}

unsafe extern "system" fn account_form(window: HWND, msg: u32, w: WPARAM, l: LPARAM) -> isize {
    if let Some(brush) = super::palette(msg, w, l) {
        return brush;
    }
    match (msg, (w & 0xffff) as i32) {
        (WM_INITDIALOG, _) => {
            send(window, 150, EM_SETLIMITTEXT, 256, 0);
            send(window, 151, EM_SETLIMITTEXT, 1024, 0);
        }
        (WM_COMMAND, IDOK) => {
            let user = get(window, 150);
            let password = get(window, 151);
            if let Err(error) = credential_store::save(user.trim(), &password) {
                message(window, &error, MB_ICONERROR);
            } else {
                EndDialog(window, 1);
            }
        }
        (WM_CLOSE, _) | (WM_COMMAND, IDCANCEL) => {
            EndDialog(window, 0);
        }
        _ => return 0,
    }
    1
}

unsafe extern "system" fn map_form(window: HWND, msg: u32, w: WPARAM, l: LPARAM) -> isize {
    if let Some(brush) = super::palette(msg, w, l) {
        return brush;
    }
    if msg == WM_INITDIALOG {
        SetWindowLongPtrW(window, GWLP_USERDATA, l);
    }
    let ptr = GetWindowLongPtrW(window, GWLP_USERDATA) as *const RefCell<MapForm>;
    if ptr.is_null() {
        return 0;
    }
    let Ok(mut form) = (*ptr).try_borrow_mut() else {
        return 0;
    };
    match (msg, (w & 0xffff) as i32) {
        (WM_INITDIALOG, _) => set(window, 160, &form.folder),
        (WM_COMMAND, IDOK) => {
            form.folder = get(window, 160).trim().trim_matches('"').to_owned();
            form.rebuild = send(window, 161, BM_GETCHECK, 0, 0) == 1;
            form.source = get(window, 162).trim().trim_matches('"').to_owned();
            form.regions = get(window, 163).trim().to_owned();
            if form.rebuild
                && message(
                    window,
                    "Заменить существующий набор регионов после подготовки?",
                    MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
                ) != IDYES
            {
                return 1;
            }
            EndDialog(window, 1);
        }
        (WM_CLOSE, _) | (WM_COMMAND, IDCANCEL) => {
            EndDialog(window, 0);
        }
        _ => return 0,
    }
    1
}
