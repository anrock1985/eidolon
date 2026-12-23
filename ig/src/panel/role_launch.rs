//! Подготовка входа по роли. Здесь нет запуска клиента или команд игровому миру.
use super::{Group, View};
use crate::profiles::{Profile, Store};
use crate::sessions::team::{profile_roles, ROLES};
use crate::sessions::Registry;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn toggle(
    store: &Store,
    profile: &Profile,
    role: &'static str,
) -> Result<BTreeSet<&'static str>, String> {
    if !ROLES.iter().any(|&(key, _)| key == role) {
        return Err("ERR-IG-024: неизвестная роль профиля.".into());
    }
    let mut roles = profile_roles(&store.roles(profile)?);
    if !roles.remove(role) {
        roles.insert(role);
    }
    store.save_roles(
        profile,
        &roles.iter().copied().collect::<Vec<_>>().join(" "),
    )?;
    Ok(roles)
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct Batch {
    pub ready: Vec<Profile>,
    pub skipped: Vec<String>,
}

impl Batch {
    pub fn offline(
        store: &Store,
        registry: &Registry,
        profiles: &[Profile],
        role: &str,
    ) -> Result<Self, String> {
        // Свёрнутость раздела и текущее выделение не определяют состав запуска.
        let mut view = View::default();
        view.refresh(profiles, registry, std::time::Instant::now());
        let ids = view
            .rows
            .iter()
            .filter(|row| row.group == Group::Off)
            .filter_map(|row| row.id)
            .collect::<BTreeSet<_>>();
        let candidates = profiles
            .iter()
            .filter(|p| ids.contains(&p.id))
            .collect::<Vec<_>>();
        Self::prepare(store, registry, &candidates, role)
    }

    fn prepare(
        store: &Store,
        registry: &Registry,
        candidates: &[&Profile],
        role: &str,
    ) -> Result<Self, String> {
        let mut accounts = BTreeMap::new();
        let mut members = Vec::new();
        for &profile in candidates {
            if profile_roles(&store.roles(profile)?).contains(role) {
                let key = (&profile.world, profile.account);
                *accounts.entry(key).or_insert(0usize) += 1;
                members.push(profile);
            }
        }

        let mut batch = Self::default();
        for profile in members {
            let name = &profile.character;
            if registry.busy(profile) {
                batch
                    .skipped
                    .push(format!("{name} — аккаунт занят или выход не подтверждён"));
            } else if accounts[&(&profile.world, profile.account)] > 1 {
                batch
                    .skipped
                    .push(format!("{name} — несколько персонажей одного аккаунта"));
            } else {
                batch.ready.push(profile.clone());
            }
        }
        Ok(batch)
    }

    pub fn prompt(&self, label: &str) -> String {
        let names = self
            .ready
            .iter()
            .map(|p| p.character.as_str())
            .collect::<Vec<_>>();
        let mut text = if names.is_empty() {
            format!("{label} · нет доступных персонажей")
        } else {
            format!(
                "{label} · войти в мир ({})?\n{}",
                names.len(),
                names.join(", ")
            )
        };
        if !self.skipped.is_empty() {
            text.push_str("\n\nПропущены\n");
            text.push_str(&self.skipped.join("\n"));
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::LEGACY;
    use std::path::Path;

    #[test]
    fn offline_roles_survive_password_change_but_not_account_change() {
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        let key = store.new_key().unwrap();
        store.save(None, &key, "First").unwrap();
        let original = store.list().unwrap().remove(0);
        toggle(&store, &original, "assist").unwrap();
        toggle(&store, &original, "heal").unwrap();
        assert!(toggle(&store, &original, "bad").is_err());
        let next = store.new_key().unwrap();
        store.replace_key(&key, &next).unwrap();
        assert!(toggle(&store, &original, "assist").is_err());
        let updated = store.list().unwrap().remove(0);
        assert_eq!(store.roles(&updated).unwrap(), "assist heal");
        toggle(&store, &updated, "assist").unwrap();
        assert_eq!(store.roles(&updated).unwrap(), "heal");
        store.save(Some(&updated), LEGACY, "First").unwrap();
        assert_eq!(store.roles(&store.list().unwrap()[0]).unwrap(), "");
    }

    #[test]
    fn offline_batch_excludes_started_profiles_and_does_not_restore_commands() {
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        let mut registry = Registry::default();
        store.save(None, LEGACY, "First").unwrap();
        let key = store.new_key().unwrap();
        store.save(None, &key, "Second").unwrap();
        let rows = store.list().unwrap();
        for profile in &rows {
            toggle(&store, profile, "tank").unwrap();
        }
        let before = Batch::offline(&store, &registry, &rows, "tank").unwrap();
        assert_eq!(before.ready, rows);
        registry.reserve(&rows[0], Default::default()).unwrap();
        let after = Batch::offline(&store, &registry, &rows, "tank").unwrap();
        assert_ne!(before, after);
        assert_eq!(after.ready, [rows[1].clone()]);
        assert!(store.pending().unwrap().is_empty());
        assert_eq!(registry.0.len(), 1);
    }

    #[test]
    fn batch_skips_conflicts_and_rechecks_reservations_before_login() {
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        let mut registry = Registry::default();
        store.save(None, LEGACY, "First").unwrap();
        store.save(None, LEGACY, "Second").unwrap();
        let key = store.new_key().unwrap();
        store.save(None, &key, "Third").unwrap();
        let rows = store.list().unwrap();
        let candidates = rows.iter().rev().collect::<Vec<_>>();
        let prepare =
            |registry: &Registry| Batch::prepare(&store, registry, &candidates, "heal").unwrap();
        assert!(prepare(&registry).ready.is_empty());
        for profile in &rows {
            toggle(&store, profile, "heal").unwrap();
        }
        let batch = prepare(&registry);
        assert_eq!(batch.ready, [rows[2].clone()]);
        assert_eq!(batch.skipped.len(), 2);
        let prompt = batch.prompt("Лечение");
        for profile in &rows {
            assert!(prompt.contains(&profile.character));
        }
        assert!(!prompt.contains(&key));

        toggle(&store, &rows[1], "heal").unwrap();
        assert_eq!(prepare(&registry).ready, [rows[2].clone(), rows[0].clone()]);
        registry.reserve(&rows[1], Default::default()).unwrap();
        assert_eq!(prepare(&registry).ready, [rows[2].clone()]);
        registry.reserve(&rows[2], Default::default()).unwrap();
        assert!(prepare(&registry).ready.is_empty());
    }
}
