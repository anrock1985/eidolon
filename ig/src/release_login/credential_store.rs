use std::io;
use std::ptr;
use std::sync::{Arc, Mutex, Weak};
use windows_sys::Win32::Foundation::ERROR_NOT_FOUND;
use windows_sys::Win32::Security::Credentials::{
    CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_MAX_CREDENTIAL_BLOB_SIZE,
    CRED_MAX_USERNAME_LENGTH, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
};

use crate::profiles::LEGACY as TARGET;

pub(crate) struct Account {
    pub user: String,
    pub password: String,
}

// После изменения старой записи через пункт 4 разные ключи могут указывать
// на один логин. Сверяем фактически прочитанные записи до запуска сервиса.
pub(super) fn reserve_ls(key: &str) -> Result<Arc<Account>, String> {
    static ACTIVE: Mutex<Vec<Weak<Account>>> = Mutex::new(Vec::new());
    let account = Arc::new(load_from(key)?);
    let mut active = ACTIVE
        .lock()
        .map_err(|_| "ERR-IG-023: реестр аккаунтов недоступен.")?;
    active.retain(|entry| entry.strong_count() > 0);
    if active
        .iter()
        .filter_map(Weak::upgrade)
        .any(|other| other.user.eq_ignore_ascii_case(&account.user))
    {
        return Err("ERR-IG-022: этот аккаунт LS уже используется в панели.".into());
    }
    active.push(Arc::downgrade(&account));
    Ok(account)
}

pub(super) fn load() -> Result<Account, String> {
    load_from(TARGET)
}

pub(crate) fn load_from(key: &str) -> Result<Account, String> {
    let target = wide(key);
    let mut credential = ptr::null_mut();
    // CredReadW выделяет структуру и её поля одним блоком; ниже блок освобождает CredFree.
    if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) } == 0 {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(ERROR_NOT_FOUND as i32) {
            Err("Учётная запись LS [x10] не настроена для этого пользователя Windows. Откройте «Сценарии» → «4. Учётная запись LS».".into())
        } else {
            Err(format!(
                "Не удалось прочитать учётную запись из хранилища Windows: {error}"
            ))
        };
    }
    if credential.is_null() {
        return Err(invalid_account());
    }
    let entry = SavedCredential(credential);
    let credential = unsafe { &*entry.0 };
    if credential.UserName.is_null() || credential.CredentialBlob.is_null() {
        return Err(invalid_account());
    }
    let length = (0..=CRED_MAX_USERNAME_LENGTH as usize)
        .find(|&index| unsafe { *credential.UserName.add(index) == 0 })
        .filter(|&length| length != 0)
        .ok_or_else(invalid_account)?;
    let blob_size = credential.CredentialBlobSize;
    if blob_size == 0 || blob_size > CRED_MAX_CREDENTIAL_BLOB_SIZE {
        return Err(invalid_account());
    }
    let user = unsafe { std::slice::from_raw_parts(credential.UserName, length) };
    let blob = unsafe { std::slice::from_raw_parts(credential.CredentialBlob, blob_size as usize) };
    Ok(Account {
        user: String::from_utf16(user).map_err(|_| invalid_account())?,
        password: std::str::from_utf8(blob)
            .map_err(|_| invalid_account())?
            .to_owned(),
    })
}

pub(crate) fn save(user: &str, password: &str) -> Result<(), String> {
    save_to(TARGET, user, password)
}

pub(crate) fn save_to(key: &str, user: &str, password: &str) -> Result<(), String> {
    let mut username = wide(user);
    if user.is_empty()
        || user.contains('\0')
        || username.len() > CRED_MAX_USERNAME_LENGTH as usize
        || password.is_empty()
        || password.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize
    {
        return Err("Заполните логин и пароль допустимой длины.".into());
    }
    let mut target = wide(key);
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: target.as_mut_ptr(),
        UserName: username.as_mut_ptr(),
        CredentialBlobSize: password.len() as u32,
        CredentialBlob: password.as_ptr().cast_mut(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    // CredWriteW читает буферы на время синхронного вызова и сохраняет запись для текущего пользователя.
    if unsafe { CredWriteW(&credential, 0) } == 0 {
        return Err(format!(
            "Не удалось сохранить учётную запись в хранилище Windows: {}",
            io::Error::last_os_error()
        ));
    }
    Ok(())
}

pub(crate) fn discard_new(key: &str) -> Result<(), String> {
    if key == TARGET {
        return Err("ERR-IG-001: неверный адрес новой записи.".into());
    }
    forget(key)
}

pub(crate) fn forget(key: &str) -> Result<(), String> {
    if !crate::profiles::valid_key(key) {
        return Err("ERR-IG-001: неверная привязка LS.".into());
    }
    if unsafe {
        windows_sys::Win32::Security::Credentials::CredDeleteW(
            wide(key).as_ptr(),
            CRED_TYPE_GENERIC,
            0,
        )
    } == 0
        && io::Error::last_os_error().raw_os_error() != Some(ERROR_NOT_FOUND as i32)
    {
        return Err("ERR-IG-024: Windows не удалила неиспользуемую запись LS.".into());
    }
    Ok(())
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn invalid_account() -> String {
    "Сохранённая запись LS [x10] недействительна. Обновите её через «Сценарии» → «4. Учётная запись LS».".into()
}

struct SavedCredential(*mut CREDENTIALW);

impl Drop for SavedCredential {
    fn drop(&mut self) {
        unsafe { CredFree(self.0.cast()) };
    }
}
