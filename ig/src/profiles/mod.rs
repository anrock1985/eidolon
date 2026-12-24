//! Реестр профилей LS. Реквизиты остаются у поставщика Windows.
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::path::Path;

pub(crate) mod party;
pub(crate) mod routes;

pub const LEGACY: &str = "Eidolon/L2CAT-LS";
pub const WORLD: &str = "l2cat-ls-x10";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub id: i64,
    pub version: i64,
    pub account: i64,
    pub character: String,
    pub world: String,
    pub key: String,
}

pub struct Store(Connection);

fn db(_: rusqlite::Error) -> String {
    "ERR-IG-024: проверьте доступность и целостность базы профилей.".into()
}

pub fn validate(character: &str) -> Result<(), String> {
    if !(1..=16).contains(&character.chars().count())
        || !character.chars().all(|c| c.is_alphanumeric() || c == '_')
    {
        return Err(
            "ERR-IG-001: имя персонажа должно содержать от 1 до 16 букв, цифр или знаков _.".into(),
        );
    }
    Ok(())
}

pub fn valid_key(key: &str) -> bool {
    key == LEGACY
        || key
            .strip_prefix("Eidolon/LS/")
            .is_some_and(|id| id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit()))
}

impl Store {
    pub fn open(path: &Path) -> Result<Self, String> {
        let mut connection = Connection::open(path).map_err(db)?;
        connection
            .execute_batch("PRAGMA foreign_keys=ON")
            .map_err(db)?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db)?;
        let version: u32 = tx
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(db)?;
        match version {
            0 => tx
                .execute_batch(
                    "CREATE TABLE accounts(
                    id INTEGER PRIMARY KEY AUTOINCREMENT, alias TEXT NOT NULL,
                    alias_key TEXT NOT NULL UNIQUE, credential TEXT NOT NULL UNIQUE
                );
                CREATE TABLE profiles(
                    id INTEGER PRIMARY KEY AUTOINCREMENT, version INTEGER NOT NULL,
                    account INTEGER NOT NULL REFERENCES accounts(id),
                    world TEXT NOT NULL, character TEXT NOT NULL, name_key TEXT NOT NULL,
                    UNIQUE(world,name_key)
                );
                PRAGMA user_version=1;",
                )
                .map_err(db)?,
            1 => (),
            _ => {
                return Err(format!(
                    "ERR-IG-024: неизвестная версия базы профилей {version}. Данные сохранены."
                ))
            }
        }
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS pending_attempts(
                 profile INTEGER PRIMARY KEY, attempt TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS profile_roles(
                 profile INTEGER PRIMARY KEY REFERENCES profiles(id) ON DELETE CASCADE,
                 roles TEXT NOT NULL
             );
             CREATE TRIGGER IF NOT EXISTS clear_roles_on_rebind
             AFTER UPDATE OF world,account,name_key ON profiles
             WHEN OLD.world <> NEW.world OR OLD.account <> NEW.account OR OLD.name_key <> NEW.name_key
             BEGIN DELETE FROM profile_roles WHERE profile=OLD.id; END;",
        )
        .map_err(db)?;
        routes::initialize(&tx)?;
        party::initialize(&tx)?;
        tx.commit().map_err(db)?;
        let store = Self(connection);
        store.list()?;
        store.accounts()?;
        Ok(store)
    }

    pub fn roles(&self, profile: &Profile) -> Result<String, String> {
        self.0.query_row(
            "SELECT COALESCE(r.roles,'') FROM profiles p LEFT JOIN profile_roles r ON r.profile=p.id
             WHERE p.id=?1 AND p.version=?2 AND p.world=?3",
            params![profile.id, profile.version, profile.world],
            |row| row.get(0),
        ).map_err(db)
    }

    pub fn save_roles(&self, profile: &Profile, roles: &str) -> Result<(), String> {
        let changed = self
            .0
            .execute(
                "INSERT INTO profile_roles(profile,roles)
             SELECT id,?4 FROM profiles WHERE id=?1 AND version=?2 AND world=?3
             ON CONFLICT(profile) DO UPDATE SET roles=excluded.roles",
                params![profile.id, profile.version, profile.world, roles],
            )
            .map_err(db)?;
        if changed != 1 {
            return Err("ERR-IG-024: профиль изменён. Роли не сохранены.".into());
        }
        Ok(())
    }

    pub fn pending(&self) -> Result<Vec<String>, String> {
        let mut stmt = self
            .0
            .prepare("SELECT attempt FROM pending_attempts ORDER BY profile")
            .map_err(db)?;
        let rows = stmt.query_map([], |r| r.get(0)).map_err(db)?;
        rows.collect::<Result<Vec<String>, _>>().map_err(db)
    }

    pub fn set_pending(&self, profile: i64, attempt: Option<&str>) -> Result<(), String> {
        if let Some(id) = attempt {
            self.0
                .execute(
                    "INSERT INTO pending_attempts(profile,attempt) VALUES(?1,?2)",
                    params![profile, id],
                )
                .map_err(db)?;
        } else {
            self.0
                .execute("DELETE FROM pending_attempts WHERE profile=?1", [profile])
                .map_err(db)?;
        }
        Ok(())
    }

    pub fn acknowledge_pending(&self) -> Result<(), String> {
        self.0
            .execute("DELETE FROM pending_attempts", [])
            .map_err(db)?;
        Ok(())
    }

    pub fn accounts(&self) -> Result<Vec<String>, String> {
        let mut query = self
            .0
            .prepare("SELECT credential FROM accounts ORDER BY id")
            .map_err(db)?;
        let entries = query.query_map([], |r| r.get::<_, String>(0)).map_err(db)?;
        entries
            .map(|row| {
                let key = row.map_err(db)?;
                if !valid_key(&key) {
                    return Err("ERR-IG-024: повреждена привязка аккаунта.".into());
                }
                Ok(key)
            })
            .collect()
    }

    pub fn list(&self) -> Result<Vec<Profile>, String> {
        let mut query = self
            .0
            .prepare(
                "SELECT p.id,p.version,p.account,p.character,p.world,a.credential
             FROM profiles p LEFT JOIN accounts a ON p.account=a.id ORDER BY p.id",
            )
            .map_err(db)?;
        let rows = query
            .query_map([], |r| {
                Ok(Profile {
                    id: r.get(0)?,
                    version: r.get(1)?,
                    account: r.get(2)?,
                    character: r.get(3)?,
                    world: r.get(4)?,
                    key: r.get(5)?,
                })
            })
            .map_err(db)?;
        rows.map(|row| {
            let profile = row.map_err(db)?;
            if profile.version < 1
                || profile.world != WORLD
                || !valid_key(&profile.key)
                || validate(&profile.character).is_err()
            {
                return Err(
                    "ERR-IG-024: неверный профиль LS. Запись оставлена без изменений.".into(),
                );
            }
            Ok(profile)
        })
        .collect()
    }

    pub fn new_key(&self) -> Result<String, String> {
        self.0
            .query_row(
                "SELECT 'Eidolon/LS/' || lower(hex(randomblob(16)))",
                [],
                |r| r.get(0),
            )
            .map_err(db)
    }

    pub fn save(
        &mut self,
        previous: Option<&Profile>,
        key: &str,
        character: &str,
    ) -> Result<i64, String> {
        validate(character)?;
        if !valid_key(key) {
            return Err("ERR-IG-001: неверная привязка LS.".into());
        }
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db)?;
        let account: Option<i64> = tx
            .query_row("SELECT id FROM accounts WHERE credential=?1", [key], |r| {
                r.get(0)
            })
            .optional()
            .map_err(db)?;
        let account = if let Some(id) = account {
            id
        } else {
            // Схема 1 требует два поля для старых выпусков. Заполняем их
            // техническим значением без логина, имени персонажа или пароля.
            tx.execute(
                "INSERT INTO accounts(alias,alias_key,credential)
                 SELECT label,label,?1 FROM (SELECT lower(hex(randomblob(16))) AS label)",
                [key],
            )
            .map_err(db)?;
            tx.last_insert_rowid()
        };
        let duplicate =
            |_| "ERR-IG-024: профиль не сохранён. Проверьте, не занято ли имя в этом мире.";
        let id = if let Some(old) = previous {
            let count = tx.execute(
                "UPDATE profiles SET account=?1,character=?2,name_key=?3,version=version+1 WHERE id=?4 AND version=?5",
                params![account,character,character.to_lowercase(),old.id,old.version]).map_err(duplicate)?;
            if count != 1 {
                return Err("ERR-IG-024: профиль изменён. Откройте список заново.".into());
            }
            old.id
        } else {
            tx.execute("INSERT INTO profiles(version,account,world,character,name_key) VALUES(1,?1,?2,?3,?4)",
                params![account,WORLD,character,character.to_lowercase()]).map_err(duplicate)?;
            tx.last_insert_rowid()
        };
        tx.commit().map_err(db)?;
        Ok(id)
    }

    pub fn replace_key(&mut self, old: &str, new: &str) -> Result<(), String> {
        if !valid_key(old) || old == LEGACY || !valid_key(new) || new == LEGACY || old == new {
            return Err("ERR-IG-001: неверная новая привязка.".into());
        }
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db)?;
        let changed = tx
            .execute(
                "UPDATE accounts SET credential=?1 WHERE credential=?2",
                params![new, old],
            )
            .map_err(db)?;
        if changed != 1 {
            return Err("ERR-IG-024: учётная запись изменилась.".into());
        }
        tx.execute(
            "UPDATE profiles SET version=version+1
             WHERE account=(SELECT id FROM accounts WHERE credential=?1)",
            [new],
        )
        .map_err(db)?;
        tx.commit().map_err(db)
    }

    pub fn forget_unused(
        &mut self,
        key: &str,
        remove: impl FnOnce(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        if !valid_key(key) {
            return Err("ERR-IG-001: неверная привязка LS.".into());
        }
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db)?;
        let referenced: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM profiles p JOIN accounts a ON p.account=a.id
                           WHERE a.credential=?1)",
                [key],
                |row| row.get(0),
            )
            .map_err(db)?;
        if referenced {
            return Err("ERR-IG-024: сначала отвяжите все профили аккаунта.".into());
        }
        let removed = tx
            .execute("DELETE FROM accounts WHERE credential=?1", [key])
            .map_err(db)?;
        // Сценарий 4 может сохранить запись Windows до создания первого профиля.
        if removed == 0 && key != LEGACY {
            return Err("ERR-IG-024: учётная запись изменилась.".into());
        }
        remove(key)?;
        tx.commit().map_err(db)
    }

    pub fn remove(&self, profile: &Profile) -> Result<(), String> {
        match self
            .0
            .execute(
                "DELETE FROM profiles WHERE id=? AND version=?",
                params![profile.id, profile.version],
            )
            .map_err(db)?
        {
            1 => Ok(()),
            _ => Err("ERR-IG-024: запись изменилась. Откройте список заново.".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn credential_change_updates_all_profiles_and_delete_requires_zero_references() {
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        let k = store.new_key().unwrap();
        for name in ["First", "Second"] {
            store.save(None, &k, name).unwrap();
        }
        let next = store.new_key().unwrap();
        store.replace_key(&k, &next).unwrap();
        assert!(store.forget_unused(&next, |_| panic!()).is_err());
        for p in store.list().unwrap() {
            assert_eq!(p.version, 2);
            assert_eq!(p.key, next);
            store.remove(&p).unwrap();
        }
        assert!(store
            .forget_unused(&next, |_| Err("Windows".into()))
            .is_err());
        assert_eq!(store.accounts().unwrap().len(), 1);
        store.forget_unused(&next, |_| Ok(())).unwrap();
        assert!(store.accounts().unwrap().is_empty());
    }

    #[test]
    fn one_reference_survives_reopen_edit_and_removal() {
        let path = std::env::temp_dir().join(format!(
            "eidolon-profiles-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut store = Store::open(&path).unwrap();
        store.save(None, LEGACY, "First").unwrap();
        let other = store.save(None, LEGACY, "Second").unwrap();
        store.set_pending(other, Some("attempt")).unwrap();
        let second = store.list().unwrap().remove(1);
        store.save_roles(&second, "assist heal").unwrap();
        assert!(store.set_pending(other, Some("duplicate")).is_err());
        drop(store);
        let mut store = Store::open(&path).unwrap();
        assert_eq!(store.accounts().unwrap().len(), 1);
        assert_eq!(store.pending().unwrap(), ["attempt"]);
        store.acknowledge_pending().unwrap();
        assert!(store.pending().unwrap().is_empty());
        let rows = store.list().unwrap();
        assert_eq!(rows[0].account, rows[1].account);
        assert_eq!(store.roles(&rows[0]).unwrap(), "");
        assert_eq!(store.roles(&rows[1]).unwrap(), "assist heal");
        store.save_roles(&rows[1], "assist").unwrap();
        assert_eq!(store.roles(&rows[1]).unwrap(), "assist");
        store.remove(&rows[0]).unwrap();
        assert_eq!(store.save(Some(&rows[1]), LEGACY, "Third").unwrap(), other);
        assert!(store.remove(&rows[1]).is_err());
        assert!(store.save_roles(&second, "tank").is_err());
        assert_eq!(store.roles(&store.list().unwrap()[0]).unwrap(), "");
        assert_eq!(store.list().unwrap()[0].version, 2);
        store.0.execute_batch("PRAGMA user_version=7").unwrap();
        drop(store);
        assert!(Store::open(&path).is_err());
        let check = Connection::open(&path).unwrap();
        assert_eq!(
            check
                .query_row("SELECT character FROM profiles", [], |r| r
                    .get::<_, String>(0))
                .unwrap(),
            "Third"
        );
        drop(check);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn scenario_credentials_are_removable_only_without_profiles() {
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        let mut removed = Vec::new();
        store
            .forget_unused(LEGACY, |key| {
                removed.push(key.to_owned());
                Ok(())
            })
            .unwrap();
        assert_eq!(removed, [LEGACY]);
        store.save(None, LEGACY, "First").unwrap();
        store.save(None, LEGACY, "Second").unwrap();
        for profile in store.list().unwrap() {
            assert!(store.forget_unused(LEGACY, |_| panic!()).is_err());
            store.remove(&profile).unwrap();
        }
        assert!(store
            .forget_unused(LEGACY, |_| Err("Windows".into()))
            .is_err());
        assert_eq!(store.accounts().unwrap(), [LEGACY]);
        store.forget_unused(LEGACY, |_| Ok(())).unwrap();
        assert!(store.accounts().unwrap().is_empty());
    }

    #[test]
    fn duplicate_rolls_back_binding_and_invalid_inputs_are_rejected() {
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        store.save(None, LEGACY, "Alpha").unwrap();
        let key = store.new_key().unwrap();
        assert!(store.save(None, &key, "ALPHA").is_err());
        assert_eq!(store.accounts().unwrap().len(), 1);
        assert!(store.save(None, "Other/Target", "Test").is_err());
        assert!(validate("").is_err());
        assert!(validate("Test\n").is_err());
        assert!(validate("А".repeat(17).as_str()).is_err());
    }

    #[test]
    fn changing_one_binding_keeps_the_scenario_and_other_profiles_separate() {
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        let other = store.new_key().unwrap();
        let replacement = store.new_key().unwrap();
        store.save(None, LEGACY, "First").unwrap();
        store.save(None, &other, "Second").unwrap();
        store
            .0
            .execute(
                "UPDATE accounts SET alias='Прежнее имя' WHERE credential=?1",
                [LEGACY],
            )
            .unwrap();
        let scenario = store.list().unwrap().remove(0);
        assert_eq!(scenario.character, "First");
        assert!(store.replace_key(LEGACY, &replacement).is_err());
        assert!(store.replace_key(&other, LEGACY).is_err());
        store.replace_key(&other, &replacement).unwrap();
        let profiles = store.list().unwrap();
        assert_eq!(profiles[0], scenario);
        assert_eq!(profiles[1].key, replacement);
        assert_eq!(profiles[1].version, 2);
    }
}
