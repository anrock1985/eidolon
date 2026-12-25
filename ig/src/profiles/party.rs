//! Профиль участника. План приглашений хранится отдельно от фактического состава в мире.
use super::routes::Route;
use super::{db, Profile, Store};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub roles: String,
    pub leader: bool,
    pub distribution: u32,
    pub invitees: Vec<i64>,
    pub allowed: Vec<String>,
    pub route: Option<Route>,
}

pub fn allowed_names(input: &str) -> Result<Vec<String>, String> {
    let mut names = Vec::<String>::new();
    for name in input
        .split([' ', ',', ';', '\r', '\n', '\t'])
        .filter(|s| !s.is_empty())
    {
        super::validate(name)?;
        if name.encode_utf16().count() > 16 {
            return Err("ERR-IG-001: слишком длинное имя в белом списке.".into());
        }
        if !names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            names.push(name.to_owned());
        }
    }
    if names.join(", ").encode_utf16().count() > 2048 {
        return Err("ERR-IG-001: сократите белый список до 2048 символов.".into());
    }
    Ok(names)
}

impl Settings {
    pub fn permits(&self, sender: &str) -> bool {
        self.allowed
            .iter()
            .any(|name| name.eq_ignore_ascii_case(sender))
    }
}

pub(super) fn initialize(connection: &Connection) -> Result<(), String> {
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS party_plan(
            member INTEGER PRIMARY KEY REFERENCES profiles(id) ON DELETE CASCADE,
            organizer INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS party_organizer ON party_plan(organizer);
        CREATE TABLE IF NOT EXISTS party_invites(
            member INTEGER PRIMARY KEY REFERENCES party_plan(member) ON DELETE CASCADE
        );
        CREATE TABLE IF NOT EXISTS party_distribution(
            profile INTEGER PRIMARY KEY REFERENCES profiles(id) ON DELETE CASCADE,
            mode INTEGER NOT NULL CHECK(mode BETWEEN 0 AND 4)
        );
        CREATE TRIGGER IF NOT EXISTS clear_party_distribution_on_rebind
        AFTER UPDATE OF world,account,name_key ON profiles
        WHEN OLD.world <> NEW.world OR OLD.account <> NEW.account OR OLD.name_key <> NEW.name_key
        BEGIN DELETE FROM party_distribution WHERE profile=OLD.id; END;
        CREATE TABLE IF NOT EXISTS party_permissions(
            profile INTEGER PRIMARY KEY REFERENCES profiles(id) ON DELETE CASCADE,
            names TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS party_exclusions(
            profile INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
            name_key TEXT NOT NULL, PRIMARY KEY(profile,name_key)
        );
        CREATE TRIGGER IF NOT EXISTS clear_party_exclusions_on_rebind
        AFTER UPDATE OF world,account,name_key ON profiles
        WHEN OLD.world <> NEW.world OR OLD.account <> NEW.account OR OLD.name_key <> NEW.name_key
        BEGIN DELETE FROM party_exclusions WHERE profile=OLD.id; END;
        CREATE TRIGGER IF NOT EXISTS clear_party_permissions_on_rebind
        AFTER UPDATE OF world,account,name_key ON profiles
        WHEN OLD.world <> NEW.world OR OLD.account <> NEW.account OR OLD.name_key <> NEW.name_key
        BEGIN DELETE FROM party_permissions WHERE profile=OLD.id; END;
        CREATE TRIGGER IF NOT EXISTS clear_party_on_rebind
        AFTER UPDATE OF world,account,name_key ON profiles
        WHEN OLD.world <> NEW.world OR OLD.account <> NEW.account OR OLD.name_key <> NEW.name_key
        BEGIN DELETE FROM party_plan WHERE member=OLD.id OR organizer=OLD.id; END;",
        )
        .map_err(db)
}

impl Store {
    pub fn auto_invites(&self) -> Result<Vec<(i64, i64)>, String> {
        let mut query = self.0.prepare(
            "SELECT p.organizer, p.member FROM party_plan p JOIN party_invites i ON i.member=p.member
             WHERE p.member<>p.organizer ORDER BY p.organizer, p.member"
        ).map_err(db)?;
        let rows = query
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(db)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(db)
    }

    // Автоматические имена не копируем в ручные разрешения. Удалённый профиль
    // перестаёт быть доверенным, а исключение переживает повторную регистрацию имени.
    pub fn allowed_senders(&self, profile: &Profile) -> Result<Vec<String>, String> {
        let names: String = self
            .0
            .query_row(
                "SELECT names FROM party_permissions WHERE profile=?1",
                [profile.id],
                |r| r.get(0),
            )
            .optional()
            .map_err(db)?
            .unwrap_or_default();
        let mut allowed = allowed_names(&names)?;
        let mut query = self.0.prepare(
            "SELECT p.character FROM profiles p WHERE p.world=?1 AND p.id<>?2
             AND NOT EXISTS (SELECT 1 FROM party_exclusions x WHERE x.profile=?2 AND x.name_key=p.name_key)
             ORDER BY p.name_key"
        ).map_err(db)?;
        let rows = query
            .query_map(params![profile.world, profile.id], |r| {
                r.get::<_, String>(0)
            })
            .map_err(db)?;
        for row in rows {
            let name = row.map_err(db)?;
            if !allowed.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
                allowed.push(name);
            }
        }
        Ok(allowed)
    }

    pub fn party_settings(&self, profile: &Profile) -> Result<Settings, String> {
        let leader = self
            .0
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM party_plan WHERE member=?1 AND organizer=?1)",
                [profile.id],
                |r| r.get(0),
            )
            .map_err(db)?;
        let mut query = self
            .0
            .prepare(
                "SELECT member FROM party_plan JOIN party_invites USING(member)
             WHERE organizer=?1 AND member<>?1 ORDER BY member",
            )
            .map_err(db)?;
        let invitees = query
            .query_map([profile.id], |r| r.get(0))
            .map_err(db)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db)?;
        let distribution = self
            .0
            .query_row(
                "SELECT mode FROM party_distribution WHERE profile=?1",
                [profile.id],
                |r| r.get(0),
            )
            .optional()
            .map_err(db)?
            .unwrap_or_default();
        Ok(Settings {
            leader,
            distribution,
            invitees,
            allowed: self.allowed_senders(profile)?,
            roles: self.roles(profile)?,
            route: self.route(profile)?,
        })
    }

    fn write_allowed(&self, profile: &Profile, names: &[String]) -> Result<(), String> {
        let mut guests = allowed_names(&names.join(", "))?;
        // Пока бот отсутствует в справочнике, правка других полей не снимает исключение.
        let mut restore = self
            .0
            .prepare("DELETE FROM party_exclusions WHERE profile=?1 AND name_key=?2")
            .map_err(db)?;
        for name in &guests {
            restore
                .execute(params![profile.id, name.to_lowercase()])
                .map_err(db)?;
        }
        for other in self.list()?.iter().filter(|p| p.world == profile.world) {
            if let Some(i) = guests
                .iter()
                .position(|n| n.eq_ignore_ascii_case(&other.character))
            {
                guests.remove(i);
            } else if other.id != profile.id {
                self.0
                    .execute(
                        "INSERT INTO party_exclusions(profile,name_key) VALUES(?1,?2)
                         ON CONFLICT(profile,name_key) DO NOTHING",
                        params![profile.id, other.character.to_lowercase()],
                    )
                    .map_err(db)?;
            }
        }
        self.0
            .execute(
                "INSERT INTO party_permissions(profile,names) VALUES(?1,?2)
             ON CONFLICT(profile) DO UPDATE SET names=excluded.names",
                params![profile.id, guests.join(" ")],
            )
            .map_err(db)?;
        Ok(())
    }

    fn write_invitees(&self, profile: &Profile, settings: &Settings) -> Result<(), String> {
        let id = profile.id;
        if !settings.leader && !settings.invitees.is_empty() {
            return Err("ERR-IG-022: приглашать может только пати лидер.".into());
        }
        if settings.invitees.len() > 8 {
            return Err(
                "ERR-IG-022: вместе с лидером в группе может быть до девяти персонажей.".into(),
            );
        }
        // Участник редактирует свои настройки без изменения назначений чужого лидера.
        self.0
            .execute("DELETE FROM party_plan WHERE organizer=?1", [id])
            .map_err(db)?;
        if !settings.leader {
            return Ok(());
        }
        let profiles = self.list()?;
        let mut accounts = BTreeSet::new();
        for &member in std::iter::once(&id).chain(&settings.invitees) {
            let person = profiles
                .iter()
                .find(|p| p.id == member && p.world == profile.world)
                .ok_or("ERR-IG-022: профиль недоступен в этом мире.")?;
            if !accounts.insert(person.account) {
                return Err("ERR-IG-022: повтор персонажа или аккаунта в группе.".into());
            }
            // Старое пассивное назначение не должно стать автоматическим приглашением.
            self.0
                .execute(
                    "DELETE FROM party_plan WHERE member=?1 AND organizer<>member
                AND NOT EXISTS(SELECT 1 FROM party_invites WHERE member=?1)",
                    [member],
                )
                .map_err(db)?;
            let owner: Option<String> = self
                .0
                .query_row(
                    "SELECT p.character FROM party_plan g JOIN profiles p ON p.id=g.organizer
                     WHERE g.member=?1",
                    [member],
                    |row| row.get(0),
                )
                .optional()
                .map_err(db)?;
            if let Some(owner) = owner {
                return Err(format!(
                    "ERR-IG-022: {} уже в списке лидера {owner}. Сначала освободите персонажа.",
                    person.character
                ));
            }
            self.0
                .execute(
                    "INSERT INTO party_plan(member,organizer) VALUES(?1,?2)",
                    [member, id],
                )
                .map_err(db)?;
            if member != id {
                self.0
                    .execute("INSERT INTO party_invites(member) VALUES(?1)", [member])
                    .map_err(db)?;
            }
        }
        Ok(())
    }

    pub fn save_party(&self, profile: &Profile, settings: &Settings) -> Result<(), String> {
        let tx = self.0.unchecked_transaction().map_err(db)?;
        if settings.distribution > 4 {
            return Err("ERR-IG-024: неизвестный режим добычи.".into());
        }
        tx.execute(
            "INSERT INTO party_distribution(profile,mode) VALUES(?1,?2)
             ON CONFLICT(profile) DO UPDATE SET mode=excluded.mode",
            params![profile.id, settings.distribution],
        )
        .map_err(db)?;
        self.save_roles(profile, &settings.roles)?;
        Self::write_route(&tx, profile, settings.route.as_ref())?;
        self.write_invitees(profile, settings)?;
        self.write_allowed(profile, &settings.allowed)?;
        tx.commit().map_err(db)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::routes::{Link, Route};
    use std::path::Path;

    fn profiles(count: usize) -> (Store, Vec<Profile>) {
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        for n in 0..count {
            let key = store.new_key().unwrap();
            store.save(None, &key, &format!("P{n}")).unwrap();
        }
        let profiles = store.list().unwrap();
        (store, profiles)
    }

    fn lead(store: &Store, leader: &Profile, members: &[Profile]) -> Settings {
        Settings {
            leader: true,
            invitees: members.iter().map(|p| p.id).collect(),
            ..store.party_settings(leader).unwrap()
        }
    }

    #[test]
    fn loot_is_scoped_to_creator_and_rejects_unknown_modes() {
        let (store, profiles) = profiles(2);
        let mut settings = store.party_settings(&profiles[0]).unwrap();
        assert_eq!(settings.distribution, 0);
        for mode in 1..=4 {
            settings.distribution = mode;
            store.save_party(&profiles[0], &settings).unwrap();
            assert_eq!(
                store.party_settings(&profiles[0]).unwrap().distribution,
                mode
            );
        }
        settings.distribution = 5;
        assert!(store.save_party(&profiles[0], &settings).is_err());
        assert_eq!(store.party_settings(&profiles[0]).unwrap().distribution, 4);
        assert_eq!(store.party_settings(&profiles[1]).unwrap().distribution, 0);
    }

    #[test]
    fn own_names_are_dynamic_and_exceptions_survive_edits() {
        let (mut store, p) = profiles(3);
        let mut settings = store.party_settings(&p[0]).unwrap();
        assert_eq!(settings.allowed, ["P1", "P2"]);
        settings.allowed = allowed_names("p2,Guest; guest").unwrap();
        store.save_party(&p[0], &settings).unwrap();
        let key = store.new_key().unwrap();
        store.save(None, &key, "New").unwrap();
        let saved = store.party_settings(&p[0]).unwrap();
        assert!(saved.permits("GUEST") && saved.permits("new") && saved.permits("p2"));
        assert!(!saved.permits("P1") && !saved.permits("Guest2"));
        assert!(allowed_names("*").is_err());
        store.remove(&p[2]).unwrap();
        assert!(!store.party_settings(&p[0]).unwrap().permits("P2"));
        store.save(Some(&p[0]), &p[0].key, "Changed").unwrap();
        let renamed = store
            .list()
            .unwrap()
            .into_iter()
            .find(|r| r.id == p[0].id)
            .unwrap();
        let rebound = store.party_settings(&renamed).unwrap();
        assert!(rebound.permits("P1") && !rebound.permits("Guest"));
    }

    #[test]
    fn exclusion_survives_reopen_and_absent_profile_until_explicitly_restored() {
        let path = std::env::temp_dir().join(format!(
            "eidolon-party-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut store = Store::open(&path).unwrap();
        for name in ["Alice", "Bob"] {
            let key = store.new_key().unwrap();
            store.save(None, &key, name).unwrap();
        }
        let profiles = store.list().unwrap();
        let (receiver, sender) = (&profiles[0], &profiles[1]);
        assert!(store.party_settings(receiver).unwrap().permits("Bob"));
        store.save_party(receiver, &Settings::default()).unwrap();
        drop(store);

        let mut store = Store::open(&path).unwrap();
        assert!(!store.party_settings(receiver).unwrap().permits("Bob"));
        store.remove(sender).unwrap();
        let mut settings = store.party_settings(receiver).unwrap();
        settings.roles = "heal".into();
        store.save_party(receiver, &settings).unwrap();
        store.save(None, &sender.key, "Bob").unwrap();
        assert!(!store.party_settings(receiver).unwrap().permits("Bob"));
        settings.allowed.push("Bob".into());
        store.save_party(receiver, &settings).unwrap();
        assert!(store.party_settings(receiver).unwrap().permits("Bob"));
        drop(store);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn overlapping_leaders_cannot_steal_members_or_overwrite_saved_roles() {
        let (store, p) = profiles(5);
        let a = lead(&store, &p[0], &p[2..3]);
        let b = lead(&store, &p[1], &p[3..4]);
        store.save_party(&p[0], &a).unwrap();
        store.save_party(&p[1], &b).unwrap();
        let old = store.auto_invites().unwrap();
        assert_eq!(old.len(), 2);
        for id in [p[0].id, p[2].id] {
            let mut conflict = b.clone();
            conflict.invitees.push(id);
            conflict.roles = "heal".into();
            assert!(store
                .save_party(&p[1], &conflict)
                .unwrap_err()
                .contains("P0"));
            assert_eq!(store.party_settings(&p[1]).unwrap(), b);
            assert_eq!(store.auto_invites().unwrap(), old);
        }
        assert!(store.save_party(&p[2], &lead(&store, &p[2], &[])).is_err());
        let mut member = store.party_settings(&p[2]).unwrap();
        member.allowed.clear();
        store.save_party(&p[2], &member).unwrap();
        assert!(store.allowed_senders(&p[2]).unwrap().is_empty());
        assert_eq!(store.auto_invites().unwrap(), old);
        store.save_party(&p[0], &Settings::default()).unwrap();
        store
            .save_party(&p[1], &lead(&store, &p[1], &p[2..4]))
            .unwrap();
        assert!(store
            .auto_invites()
            .unwrap()
            .iter()
            .all(|(id, _)| *id == p[1].id));
    }

    #[test]
    fn leader_counts_toward_capacity_and_cannot_share_an_account() {
        let (mut store, p) = profiles(10);
        let ok = lead(&store, &p[0], &p[1..9]);
        store.save_party(&p[0], &ok).unwrap();
        assert!(store
            .save_party(&p[0], &lead(&store, &p[0], &p[1..]))
            .is_err());
        store.save(None, &p[0].key, "Other").unwrap();
        let other = store
            .list()
            .unwrap()
            .into_iter()
            .find(|p| p.character == "Other")
            .unwrap();
        assert!(store
            .save_party(&p[0], &lead(&store, &p[0], &[other]))
            .unwrap_err()
            .contains("аккаунт"));
        let restored = store.party_settings(&p[0]).unwrap();
        assert_eq!(restored.invitees, ok.invitees);
        assert!(restored.permits("Other"));
        store.remove(&p[0]).unwrap();
        assert!(store.auto_invites().unwrap().is_empty());
    }

    #[test]
    fn old_active_invites_survive_but_passive_entries_do_not_start() {
        let (store, p) = profiles(3);
        store
            .0
            .execute_batch(
                "INSERT INTO party_plan VALUES(1,1),(2,1),(3,1);
                 INSERT INTO party_invites VALUES(2);",
            )
            .unwrap();
        let saved = store.party_settings(&p[0]).unwrap();
        assert!(saved.leader);
        assert_eq!(saved.invitees, [p[1].id]);
        store.save_party(&p[0], &saved).unwrap();
        assert_eq!(store.auto_invites().unwrap(), [(p[0].id, p[1].id)]);
    }

    #[test]
    fn separate_movement_and_party_with_atomic_rollback_and_rebind() {
        let (mut store, p) = profiles(3);
        let route = |leader| Route {
            radius: 180,
            offset: None,
            reserve: true,
            loss_seconds: 1,
            recovery_seconds: Some(2),
            links: vec![Link {
                leader,
                range: None,
            }],
        };
        let mut plan = lead(&store, &p[0], &p[2..]);
        plan.route = Some(route(p[1].id));
        store.save_party(&p[0], &plan).unwrap();
        let mut reverse = lead(&store, &p[1], &[]);
        reverse.route = Some(route(p[0].id));
        assert!(store
            .save_party(&p[1], &reverse)
            .unwrap_err()
            .contains("цикл"));
        assert!(!store.party_settings(&p[1]).unwrap().leader);
        let key = store.new_key().unwrap();
        store.save(Some(&p[2]), &key, "Rebound").unwrap();
        let saved = store.party_settings(&p[0]).unwrap();
        assert!(saved.invitees.is_empty());
        assert_eq!(saved.route, plan.route);
    }
}
