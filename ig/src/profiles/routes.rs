//! Шаблон следования ссылается только на профили. Игровые идентификаторы не сохраняются.
use super::{db, Profile, Store};
use rusqlite::{params, Connection, OptionalExtension};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub offset: Option<[i32; 2]>,
    pub loss_seconds: u8,
    pub recovery_seconds: Option<u8>,
    pub radius: u32,
    pub reserve: bool,
    pub links: Vec<Link>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub leader: i64,
    pub range: Option<(u32, u32)>,
}

pub(super) fn initialize(connection: &Connection) -> Result<(), String> {
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS follow_settings(
            profile INTEGER PRIMARY KEY REFERENCES profiles(id) ON DELETE CASCADE,
            radius INTEGER NOT NULL CHECK(radius BETWEEN 1 AND 600),
            reserve INTEGER NOT NULL CHECK(reserve IN (0,1))
        );
        CREATE TABLE IF NOT EXISTS follow_options(
            profile INTEGER PRIMARY KEY REFERENCES follow_settings(profile) ON DELETE CASCADE,
            dx INTEGER, dy INTEGER,
            loss INTEGER NOT NULL CHECK(loss BETWEEN 0 AND 10),
            recovery INTEGER CHECK(recovery BETWEEN 0 AND 10),
            CHECK((dx IS NULL AND dy IS NULL) OR
                (dx IS NOT NULL AND dy IS NOT NULL AND dx*dx + dy*dy BETWEEN 1 AND 480*480))
        );
        CREATE TABLE IF NOT EXISTS follow_links(
            follower INTEGER NOT NULL REFERENCES follow_settings(profile) ON DELETE CASCADE,
            leader INTEGER NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
            ordinal INTEGER NOT NULL,
            near INTEGER, far INTEGER,
            PRIMARY KEY(follower, leader),
            UNIQUE(follower, ordinal),
            CHECK(follower <> leader),
            CHECK((near IS NULL AND far IS NULL) OR
                (near IS NOT NULL AND far IS NOT NULL AND near >= 0 AND far > near AND far <= 600))
        );
        CREATE INDEX IF NOT EXISTS follow_leader ON follow_links(leader);
        CREATE TRIGGER IF NOT EXISTS clear_follow_on_rebind
        BEFORE UPDATE OF world,account,name_key ON profiles
        WHEN OLD.world <> NEW.world OR OLD.account <> NEW.account OR OLD.name_key <> NEW.name_key
        BEGIN
            DELETE FROM follow_settings WHERE profile = OLD.id OR profile IN
                (SELECT follower FROM follow_links WHERE leader = OLD.id);
        END;
        CREATE TRIGGER IF NOT EXISTS clear_follow_on_delete
        BEFORE DELETE ON profiles
        BEGIN
            DELETE FROM follow_settings WHERE profile IN
                (SELECT follower FROM follow_links WHERE leader = OLD.id);
        END;",
        )
        .map_err(db)
}

impl Store {
    pub fn route(&self, profile: &Profile) -> Result<Option<Route>, String> {
        let settings = self
            .0
            .query_row(
                "SELECT radius,reserve FROM follow_settings s JOIN profiles p ON p.id=s.profile
             WHERE p.id=?1 AND p.version=?2 AND p.world=?3",
                params![profile.id, profile.version, profile.world],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(db)?;
        let Some((radius, reserve)) = settings else {
            return Ok(None);
        };
        let mut query = self
            .0
            .prepare("SELECT leader,near,far FROM follow_links WHERE follower=?1 ORDER BY ordinal")
            .map_err(db)?;
        let links = query
            .query_map([profile.id], |r| {
                let near: Option<u32> = r.get(1)?;
                let far: Option<u32> = r.get(2)?;
                Ok(Link {
                    leader: r.get(0)?,
                    range: near.zip(far),
                })
            })
            .map_err(db)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db)?;
        let (offset, loss_seconds, recovery_seconds) = self
            .0
            .query_row(
                "SELECT dx,dy,loss,recovery FROM follow_options WHERE profile=?1",
                [profile.id],
                |row| {
                    let x: Option<i32> = row.get(0)?;
                    let y: Option<i32> = row.get(1)?;
                    Ok((x.zip(y).map(|(x, y)| [x, y]), row.get(2)?, row.get(3)?))
                },
            )
            .optional()
            .map_err(db)?
            .unwrap_or_default();
        Ok(Some(Route {
            offset,
            loss_seconds,
            recovery_seconds,
            radius,
            reserve,
            links,
        }))
    }

    pub fn save_route(&self, profile: &Profile, route: Option<&Route>) -> Result<(), String> {
        let tx = self.0.unchecked_transaction().map_err(db)?;
        Self::write_route(&tx, profile, route)?;
        tx.commit().map_err(db)
    }

    pub(super) fn write_route(
        tx: &rusqlite::Transaction<'_>,
        profile: &Profile,
        route: Option<&Route>,
    ) -> Result<(), String> {
        let valid: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM profiles WHERE id=?1 AND version=?2 AND world=?3)",
                params![profile.id, profile.version, profile.world],
                |r| r.get(0),
            )
            .map_err(db)?;
        if !valid {
            return Err("ERR-IG-024: профиль изменён. Откройте меню заново.".into());
        }
        tx.execute("DELETE FROM follow_settings WHERE profile=?1", [profile.id])
            .map_err(db)?;
        if let Some(route) = route {
            if route.links.is_empty() || (route.offset.is_some() && route.links.len() != 1) {
                return Err("ERR-IG-024: проверьте число ведущих в шаблоне.".into());
            }
            tx.execute(
                "INSERT INTO follow_settings(profile,radius,reserve) VALUES(?1,?2,?3)",
                params![profile.id, route.radius, route.reserve],
            )
            .map_err(db)?;
            tx.execute(
                "INSERT INTO follow_options(profile,dx,dy,loss,recovery) VALUES(?1,?2,?3,?4,?5)",
                params![
                    profile.id,
                    route.offset.map(|p| p[0]),
                    route.offset.map(|p| p[1]),
                    route.loss_seconds,
                    route.recovery_seconds
                ],
            )
            .map_err(db)?;
            for (index, link) in route.links.iter().enumerate() {
                let inserted = tx
                    .execute(
                        "INSERT INTO follow_links(follower,leader,ordinal,near,far)
                     SELECT ?1,id,?2,?3,?4 FROM profiles WHERE id=?5 AND world=?6",
                        params![
                            profile.id,
                            index,
                            link.range.map(|r| r.0),
                            link.range.map(|r| r.1),
                            link.leader,
                            profile.world
                        ],
                    )
                    .map_err(db)?;
                if inserted != 1 {
                    return Err("ERR-IG-024: профиль ведущего недоступен.".into());
                }
            }
            // Проверяем итоговый граф в той же транзакции для обоих редакторов шаблона.
            let cycle: bool = tx
                .query_row(
                    "WITH RECURSIVE leaders(id) AS (
                    SELECT leader FROM follow_links WHERE follower=?1
                    UNION SELECT f.leader FROM follow_links f JOIN leaders l ON f.follower=l.id
                ) SELECT EXISTS(SELECT 1 FROM leaders WHERE id=?1)",
                    [profile.id],
                    |r| r.get(0),
                )
                .map_err(db)?;
            if cycle {
                return Err(
                    "ERR-IG-022: ведущие образуют цикл. Измените список следования.".into(),
                );
            }
        }
        Ok(())
    }
}

#[test]
fn route_is_atomic_ordered_and_invalidated_by_a_leader_rebind() {
    let path = std::env::temp_dir().join(format!(
        "eidolon-follow-{}-{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut store = Store::open(&path).unwrap();
    for name in ["Follower", "Lead", "Reserve"] {
        let key = store.new_key().unwrap();
        store.save(None, &key, name).unwrap();
    }
    let profiles = store.list().unwrap();
    let owner = &profiles[0];
    let route = Route {
        offset: None,
        loss_seconds: 1,
        recovery_seconds: Some(5),
        radius: 400,
        reserve: true,
        links: vec![
            Link {
                leader: profiles[2].id,
                range: Some((60, 180)),
            },
            Link {
                leader: profiles[1].id,
                range: None,
            },
        ],
    };
    store.save_route(owner, Some(&route)).unwrap();
    let mut reversed = route.clone();
    reversed.links.truncate(1);
    reversed.links[0].leader = owner.id;
    assert!(store
        .save_route(&profiles[2], Some(&reversed))
        .unwrap_err()
        .contains("цикл"));
    assert_eq!(store.route(&profiles[2]).unwrap(), None);
    drop(store);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.route(owner).unwrap().as_ref(), Some(&route));
    for invalid in [owner.id, profiles[2].id, 999] {
        let mut broken = route.clone();
        broken.links[1].leader = invalid;
        assert!(store.save_route(owner, Some(&broken)).is_err());
        assert_eq!(store.route(owner).unwrap().as_ref(), Some(&route));
    }
    let mut slot = route.clone();
    slot.offset = Some([-180, 0]);
    assert!(store.save_route(owner, Some(&slot)).is_err());
    slot.links.truncate(1);
    store.save_route(owner, Some(&slot)).unwrap();
    assert_eq!(store.route(owner).unwrap(), Some(slot));
    store.save_route(owner, None).unwrap();
    assert!(store.route(owner).unwrap().is_none());
    store.save_route(owner, Some(&route)).unwrap();
    let other = store.new_key().unwrap();
    store.save(Some(&profiles[2]), &other, "Reserve").unwrap();
    assert!(store.route(owner).unwrap().is_none());
    store.save_route(owner, Some(&route)).unwrap();
    store.remove(&profiles[1]).unwrap();
    assert!(store.route(owner).unwrap().is_none());
    drop(store);
    std::fs::remove_file(path).unwrap();
}
