use super::{dialog, enable, get, message, send, set, wide, Profile, Store};
use crate::profiles::{validate, LEGACY};
use crate::release_login::credential_store;
use std::cell::RefCell;
use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::UI::Controls::EM_SETLIMITTEXT;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const REPLACE: i32 = 135;
const FORGET: i32 = 136;
const ACCOUNT: i32 = 130;
const PASSWORD: i32 = 133;
const CHARACTER: i32 = 134;
const HELP: i32 = 137;

struct Login {
    key: String,
    user: Option<String>,
}

pub(super) enum Change {
    Profile(i64),
    Password,
    Forgotten,
}

struct Editor<'a> {
    store: &'a mut Store,
    registry: &'a crate::sessions::Registry,
    previous: Option<&'a Profile>,
    accounts: Vec<Login>,
    selected: Option<usize>,
    saved: Option<Change>,
}

pub(super) fn edit(
    parent: HWND,
    store: &mut Store,
    previous: Option<&Profile>,
    registry: &crate::sessions::Registry,
) -> Result<Option<Change>, String> {
    let mut accounts = store.accounts()?;
    if !accounts.iter().any(|key| key == LEGACY) && credential_store::load_from(LEGACY).is_ok() {
        accounts.push(LEGACY.into());
    }
    let accounts = accounts
        .into_iter()
        .map(|key| Login {
            user: credential_store::load_from(&key)
                .ok()
                .map(|account| account.user),
            key,
        })
        .collect();
    let editor = RefCell::new(Editor {
        store,
        registry,
        previous,
        accounts,
        selected: None,
        saved: None,
    });
    dialog(102, parent, procedure, &editor)?;
    Ok(editor.into_inner().saved)
}

unsafe extern "system" fn procedure(window: HWND, msg: u32, w: WPARAM, l: LPARAM) -> isize {
    if let Some(brush) = super::palette(msg, w, l) {
        return brush;
    }
    if msg == WM_INITDIALOG {
        SetWindowLongPtrW(window, GWLP_USERDATA, l);
    }
    let ptr = GetWindowLongPtrW(window, GWLP_USERDATA) as *const RefCell<Editor<'_>>;
    if ptr.is_null() {
        return 0;
    }
    let Ok(mut editor) = (*ptr).try_borrow_mut() else {
        return 0;
    };
    match (msg, (w & 0xffff) as i32, (w >> 16) as u32) {
        (WM_INITDIALOG, _, _) => {
            send(window, ACCOUNT, CB_LIMITTEXT, 256, 0);
            for (id, limit) in [(PASSWORD, 1024), (CHARACTER, 16)] {
                send(window, id, EM_SETLIMITTEXT, limit, 0);
            }
            for (index, account) in editor.accounts.iter().enumerate() {
                let name = account
                    .user
                    .clone()
                    .unwrap_or_else(|| format!("Нет доступа · запись №{}", index + 1));
                let row = send(
                    window,
                    ACCOUNT,
                    CB_ADDSTRING,
                    0,
                    wide(&name).as_ptr() as isize,
                );
                if row != index as isize {
                    message(
                        window,
                        "ERR-IG-024: список логинов недоступен.",
                        MB_ICONERROR,
                    );
                    EndDialog(window, 0);
                    return 1;
                }
            }
            let mut index = None;
            if let Some(p) = editor.previous {
                index = editor.accounts.iter().position(|a| a.key == p.key);
                set(window, CHARACTER, &p.character);
            }
            send(
                window,
                ACCOUNT,
                CB_SETCURSEL,
                index.unwrap_or(usize::MAX),
                0,
            );
            editor.select(window, index);
        }
        (WM_COMMAND, ACCOUNT, CBN_SELCHANGE) => {
            let index = usize::try_from(send(window, ACCOUNT, CB_GETCURSEL, 0, 0)).ok();
            if index != editor.selected {
                editor.select(window, index);
            }
        }
        (WM_COMMAND, ACCOUNT, CBN_EDITCHANGE | CBN_CLOSEUP) => {
            if send(window, REPLACE, BM_GETCHECK, 0, 0) != 1 {
                let user = get(window, ACCOUNT);
                let selected = usize::try_from(send(window, ACCOUNT, CB_GETCURSEL, 0, 0)).ok();
                let index = selected
                    .filter(|&i| {
                        editor.accounts.get(i).is_some_and(|entry| {
                            entry.user.as_deref().is_none_or(|name| name == user)
                        })
                    })
                    .or_else(|| editor.find(user.trim()));
                if index != editor.selected {
                    editor.select(window, index);
                }
            }
        }
        (WM_COMMAND, REPLACE, 0) => {
            let replacing = send(window, REPLACE, BM_GETCHECK, 0, 0) == 1;
            if let Some((index, account)) = editor.selected.zip(editor.current()) {
                enable(window, ACCOUNT, !replacing || account.user.is_none());
                if account.user.is_none() {
                    if replacing {
                        set(window, ACCOUNT, "");
                    } else {
                        send(window, ACCOUNT, CB_SETCURSEL, index, 0);
                    }
                }
            }
            enable(window, PASSWORD, replacing);
            set(window, PASSWORD, "");
            enable(window, FORGET, !replacing);
            enable(window, CHARACTER, !replacing);
        }
        (WM_COMMAND, FORGET, 0) => {
            if let Some(account) = editor.current() {
                let key = account.key.clone();
                if editor.busy(&key) {
                    message(
                        window,
                        "ERR-IG-024: остановите сессию этой записи.",
                        MB_ICONERROR,
                    );
                    return 1;
                }
                let prompt = if key == LEGACY {
                    "Удалить из Windows логин и пароль сценария 4? Для входа из сценариев потребуется сохранить их заново."
                } else {
                    "Удалить выбранный логин и пароль из Windows? Игровой аккаунт сохранится."
                };
                if message(window, prompt, MB_YESNO | MB_DEFBUTTON2) == IDYES {
                    match editor.store.forget_unused(&key, credential_store::forget) {
                        Ok(()) => {
                            editor.saved = Some(Change::Forgotten);
                            EndDialog(window, 0);
                        }
                        Err(error) => {
                            message(window, &error, MB_ICONERROR);
                        }
                    }
                }
            }
        }
        (WM_CLOSE, _, _) | (WM_COMMAND, IDCANCEL, _) => {
            EndDialog(window, 0);
        }
        (WM_COMMAND, IDOK, _) => match editor.save(window) {
            Ok(change) => {
                editor.saved = Some(change);
                EndDialog(window, 1);
            }
            Err(error) => {
                message(window, &error, MB_ICONERROR);
            }
        },
        _ => return 0,
    }
    1
}

impl Editor<'_> {
    fn current(&self) -> Option<&Login> {
        self.selected.and_then(|i| self.accounts.get(i))
    }

    fn find(&self, user: &str) -> Option<usize> {
        self.accounts.iter().position(|account| {
            account
                .user
                .as_ref()
                .is_some_and(|login| login.eq_ignore_ascii_case(user))
        })
    }

    fn busy(&self, key: &str) -> bool {
        self.registry
            .0
            .values()
            .any(|a| a.busy() && a.profile.key == key)
    }

    fn select(&mut self, window: HWND, index: Option<usize>) {
        self.selected = index;
        let account = self.current();
        send(window, REPLACE, BM_SETCHECK, 0, 0);
        enable(window, CHARACTER, true);
        let available = account.is_some_and(|a| !self.busy(&a.key));
        enable(window, REPLACE, available);
        enable(window, FORGET, available);
        set(window, PASSWORD, "");
        enable(window, PASSWORD, account.is_none());
        let hint = match account {
            None => "Введите логин и пароль или выберите сохранённый логин.",
            Some(_) if !available => "Сначала остановите сессию этого аккаунта, чтобы изменить сохранённый пароль.",
            Some(a) if a.user.is_none() => "Запись недоступна. Для восстановления включите смену пароля и укажите логин.",
            Some(a) if a.key == LEGACY => "Общая запись сценария 4. Пароль меняется только в Windows для всех связанных профилей.",
            Some(_) => "Пароль сохранён в Windows. Его замена действует для всех профилей этой записи.",
        };
        set(window, HELP, hint);
    }

    fn save(&mut self, window: HWND) -> Result<Change, String> {
        let character = get(window, CHARACTER);
        let name = character.trim();
        let replacing = send(window, REPLACE, BM_GETCHECK, 0, 0) == 1;
        if !replacing {
            validate(name)?;
        }
        let username = get(window, ACCOUNT);
        let user = username.trim();
        if user.is_empty() {
            return Err("ERR-IG-001: введите или выберите логин.".into());
        }
        let old = self.current().map(|account| account.key.clone());
        if let Some(key) = old.as_deref() {
            if replacing && self.busy(key) {
                return Err("ERR-IG-024: запись используется.".into());
            }
            if let Ok(saved) = credential_store::load_from(key) {
                if !saved.user.eq_ignore_ascii_case(user) {
                    return Err("ERR-IG-001: логин изменился. Выберите запись заново.".into());
                }
            } else if !replacing {
                return Err("ERR-IG-024: запись недоступна. Проверьте пароль.".into());
            }
            if !replacing {
                return self
                    .store
                    .save(self.previous, key, name)
                    .map(Change::Profile);
            }
        }
        let password = get(window, PASSWORD);
        if password.is_empty() {
            return Err("ERR-IG-001: введите пароль.".into());
        }
        // Сценарий 4 и обычный профиль могут уже хранить одинаковый логин.
        // Смена пароля по выбранному ключу не создаёт новую привязку.
        if self.current().is_none_or(|account| account.user.is_none()) {
            for account in &self.accounts {
                if old.as_ref() == Some(&account.key) {
                    continue;
                }
                let Ok(existing) = credential_store::load_from(&account.key) else {
                    continue;
                };
                if existing.user.eq_ignore_ascii_case(user) {
                    return Err("ERR-IG-001: аккаунт уже сохранён. Выберите его из списка.".into());
                }
            }
        }
        if replacing
            && message(
                window,
                "Заменить сохранённый в Windows пароль для всех профилей выбранной записи? Пароль на сервере останется прежним.",
                MB_YESNO | MB_DEFBUTTON2,
            ) != IDYES
        {
            return Err("Обновление отменено.".into());
        }
        if old.as_deref() == Some(LEGACY) {
            // Сценарий 4 всегда использует один и тот же адрес в хранилище Windows.
            credential_store::save(user, &password)?;
            let check = credential_store::load_from(LEGACY)?;
            if check.user != user || check.password != password {
                return Err("ERR-IG-024: Windows не подтвердила замену пароля.".into());
            }
            return Ok(Change::Password);
        }
        let key = self.store.new_key()?;
        credential_store::save_to(&key, user, &password)?;
        let result = credential_store::load_from(&key).and_then(|check| {
            if check.user != user || check.password != password {
                return Err("ERR-IG-024: Windows не подтвердила запись аккаунта.".into());
            }
            if let Some(previous) = &old {
                self.store.replace_key(previous, &key)?;
                if let Err(error) = credential_store::discard_new(previous) {
                    message(window, &error, MB_ICONWARNING);
                }
                return Ok(Change::Password);
            }
            self.store
                .save(self.previous, &key, name)
                .map(Change::Profile)
        });
        if result.is_err() {
            credential_store::discard_new(&key)?;
        }
        result
    }
}
