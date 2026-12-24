//! Профиль участника. План приглашений хранится отдельно от фактического состава в мире.
use super::routes::Route;
use super::{db, Profile, Store};
use rusqlite::{params, Connection};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub roles: String,
    pub organizer: Option<i64>,
    pub auto_invite: bool,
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
        CREATE TABLE IF NOT EXISTS party_permissions(
            profile INTEGER PRIMARY KEY REFERENCES profiles(id) ON DELETE CASCADE,
            names TEXT NOT NULL
        );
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

    pub fn party_settings(&self, profile: &Profile) -> Result<Settings, String> {
        let (organizer, auto_invite, names) = self
            .0
            .query_row(
                "SELECT (SELECT organizer FROM party_plan WHERE member=?1),
                    EXISTS(SELECT 1 FROM party_invites WHERE member=?1),
                    COALESCE((SELECT names FROM party_permissions WHERE profile=?1),'')",
                [profile.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?)),
            )
            .map_err(db)?;
        Ok(Settings {
            auto_invite,
            allowed: allowed_names(&names)?,
            roles: self.roles(profile)?,
            route: self.route(profile)?,
            organizer,
        })
    }

    pub fn save_party(&self, profile: &Profile, settings: &Settings) -> Result<(), String> {
        let tx = self.0.unchecked_transaction().map_err(db)?;
        self.save_roles(profile, &settings.roles)?;
        Self::write_route(&tx, profile, settings.route.as_ref())?;

        let id = profile.id;
        if settings.auto_invite && settings.organizer.is_none_or(|leader| leader == id) {
            return Err("ERR-IG-022: выберите другого организатора для автоприглашения.".into());
        }
        if settings.organizer != Some(id) {
            let has_party: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM party_plan WHERE organizer=?1 AND member<>?1)",
                    [id],
                    |r| r.get(0),
                )
                .map_err(db)?;
            if has_party {
                return Err(
                    "ERR-IG-022: сначала переназначьте участников этого организатора.".into(),
                );
            }
        }
        tx.execute("DELETE FROM party_plan WHERE member=?1", [id])
            .map_err(db)?;
        if let Some(organizer) = settings.organizer {
            let valid: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM profiles p LEFT JOIN party_plan g ON g.member=p.id
                    WHERE p.id=?1 AND p.world=?2 AND (g.organizer IS NULL OR g.organizer=p.id))",
                    params![organizer, profile.world],
                    |r| r.get(0),
                )
                .map_err(db)?;
            if !valid {
                return Err(
                    "ERR-IG-022: организатор недоступен или уже назначен в другую группу.".into(),
                );
            }
            tx.execute(
                "INSERT INTO party_plan(member,organizer) VALUES(?1,?1)
                 ON CONFLICT(member) DO NOTHING",
                [organizer],
            )
            .map_err(db)?;
            if id != organizer {
                let (count, conflict): (usize, bool) = tx
                    .query_row(
                        "SELECT COUNT(*),COUNT(CASE WHEN p.account=?2 THEN 1 END)>0
                     FROM party_plan g JOIN profiles p ON p.id=g.member WHERE g.organizer=?1",
                        params![organizer, profile.account],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .map_err(db)?;
                if count >= 9 || conflict {
                    return Err(
                        "ERR-IG-022: в группе уже девять участников или занят этот аккаунт.".into(),
                    );
                }
                tx.execute(
                    "INSERT INTO party_plan(member,organizer) VALUES(?1,?2)",
                    [id, organizer],
                )
                .map_err(db)?;
            }
        }
        if settings.auto_invite {
            tx.execute("INSERT INTO party_invites(member) VALUES(?1)", [id])
                .map_err(db)?;
        }
        let names = allowed_names(&settings.allowed.join(" "))?;
        tx.execute(
            "INSERT INTO party_permissions(profile,names) VALUES(?1,?2)
             ON CONFLICT(profile) DO UPDATE SET names=excluded.names",
            params![id, names.join(" ")],
        )
        .map_err(db)?;
        tx.commit().map_err(db)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::routes::Link;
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

    fn settings(leader: i64) -> Settings {
        Settings {
            organizer: Some(leader),
            roles: "assist heal".into(),
            auto_invite: false,
            allowed: Vec::new(),
            route: Some(Route {
                radius: 180,
                offset: None,
                reserve: true,
                loss_seconds: 1,
                recovery_seconds: Some(2),
                links: vec![Link {
                    leader,
                    range: None,
                }],
            }),
        }
    }

    #[test]
    fn separate_movement_and_party_with_atomic_rollback_and_rebind() {
        let (mut store, p) = profiles(3);
        let mut plan = settings(p[1].id);
        plan.organizer = Some(p[2].id);
        store.save_party(&p[0], &plan).unwrap();
        assert_eq!(store.party_settings(&p[0]).unwrap(), plan);
        assert_eq!(
            store.party_settings(&p[2]).unwrap().organizer,
            Some(p[2].id)
        );
        assert!(store.save_party(&p[2], &Settings::default()).is_err());
        assert!(store
            .save_party(&p[1], &settings(p[0].id))
            .unwrap_err()
            .contains("цикл"));
        assert_eq!(store.party_settings(&p[1]).unwrap(), Settings::default());
        let key = store.new_key().unwrap();
        store.save(Some(&p[2]), &key, "Rebound").unwrap();
        plan.organizer = None;
        assert_eq!(store.party_settings(&p[0]).unwrap(), plan);
    }

    #[test]
    fn duplicate_account_does_not_replace_a_saved_group_or_roles() {
        let (mut store, p) = profiles(3);
        store.save(None, &p[0].key, "Other").unwrap();
        let all = store.list().unwrap();
        let other = all.iter().find(|p| p.character == "Other").unwrap();
        let old = settings(p[2].id);
        store.save_party(other, &old).unwrap();
        let conflict = Settings {
            organizer: Some(p[0].id),
            ..Settings::default()
        };
        assert!(store
            .save_party(other, &conflict)
            .unwrap_err()
            .contains("аккаунт"));
        assert_eq!(store.party_settings(other).unwrap(), old);
        assert_eq!(store.party_settings(&p[0]).unwrap(), Settings::default());
    }

    #[test]
    fn invitations_require_separate_permissions_and_do_not_survive_rebinding() {
        let (mut store, p) = profiles(2);
        let mut plan = settings(p[0].id);
        assert!(!plan.permits(&p[0].character));
        plan.auto_invite = true;
        plan.allowed = allowed_names("Guest; guest, Second").unwrap();
        store.save_party(&p[1], &plan).unwrap();
        let loaded = store.party_settings(&p[1]).unwrap();
        assert_eq!(loaded.allowed, ["Guest", "Second"]);
        assert!(loaded.permits("GUEST"));
        assert!(!loaded.permits("Guest2"));
        assert!(!loaded.permits(&p[0].character));
        assert_eq!(store.auto_invites().unwrap(), [(p[0].id, p[1].id)]);
        assert!(allowed_names("*").is_err());
        plan.auto_invite = false;
        store.save_party(&p[1], &plan).unwrap();
        assert!(store.auto_invites().unwrap().is_empty());
        plan.auto_invite = true;
        store.save_party(&p[1], &plan).unwrap();
        let id = store.save(Some(&p[1]), &p[1].key, "Changed").unwrap();
        let profile = store
            .list()
            .unwrap()
            .into_iter()
            .find(|p| p.id == id)
            .unwrap();
        assert_eq!(store.party_settings(&profile).unwrap(), Settings::default());
        assert!(store.auto_invites().unwrap().is_empty());
    }

    #[test]
    fn organizer_is_included_in_capacity_and_must_be_free() {
        let (store, p) = profiles(10);
        let plan = settings(p[0].id);
        for member in &p[1..9] {
            store.save_party(member, &plan).unwrap();
        }
        assert!(store.save_party(&p[9], &plan).is_err());
        assert!(store.save_party(&p[9], &settings(p[1].id)).is_err());
        assert_eq!(store.party_settings(&p[9]).unwrap(), Settings::default());
        store.remove(&p[0]).unwrap();
        assert_eq!(store.party_settings(&p[1]).unwrap().organizer, None);
    }
}
