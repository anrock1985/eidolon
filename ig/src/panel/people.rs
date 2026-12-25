//! Одинаковый порядок выбора имён для белого списка, приглашений и следования.
use crate::profiles::party::Settings;
use crate::profiles::Profile;
use crate::sessions::team::Nearby;
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Purpose {
    Trust,
    Invite,
    Follow,
}

pub(super) struct Choice {
    pub name: String,
    pub profile: Option<i64>,
    pub distance: Option<u64>,
    pub selected: bool,
    pub blocked: Option<String>,
}

impl Choice {
    pub fn label(&self) -> String {
        let mut label = self.name.clone();
        if let Some(distance) = self.distance {
            label.push_str(&format!("  ·  {distance}"));
        }
        if let Some(reason) = &self.blocked {
            label.push_str(&format!("  ·  {reason}"));
        }
        label
    }
}

pub(super) fn owner<'a>(
    profiles: &'a [Profile],
    settings: &[Settings],
    id: i64,
) -> Option<&'a Profile> {
    profiles
        .iter()
        .zip(settings)
        .find(|(p, s)| s.leader && (p.id == id || s.invitees.contains(&id)))
        .map(|(p, _)| p)
}

pub(super) struct Picker<'a> {
    pub profiles: &'a [Profile],
    pub saved: &'a [Settings],
    pub actor: &'a Profile,
    pub chosen: &'a [i64],
    pub allowed: &'a [String],
}

impl Picker<'_> {
    // Смена игрового лидера не отменяет сохранённые связи следования.
    fn follows_actor(&self, candidate: i64) -> bool {
        let mut pending = vec![candidate];
        let mut seen = std::collections::BTreeSet::new();
        while let Some(id) = pending.pop() {
            if id == self.actor.id {
                return true;
            }
            if !seen.insert(id) {
                continue;
            }
            if let Some(route) = self
                .profiles
                .iter()
                .zip(self.saved)
                .find(|(profile, _)| profile.id == id)
                .and_then(|(_, settings)| settings.route.as_ref())
            {
                pending.extend(route.links.iter().map(|link| link.leader));
            }
        }
        false
    }

    pub fn choices(&self, purpose: Purpose, visible: &[Nearby]) -> Vec<Choice> {
        let mut rows = BTreeMap::new();
        for p in self
            .profiles
            .iter()
            .filter(|p| p.world == self.actor.world && p.id != self.actor.id)
        {
            let mut blocked = None;
            let selected = if purpose == Purpose::Trust {
                self.allowed
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&p.character))
            } else {
                self.chosen.contains(&p.id)
            };
            if purpose != Purpose::Trust && !selected {
                if p.account == self.actor.account {
                    blocked = Some("тот же аккаунт".into());
                } else if purpose == Purpose::Follow && self.follows_actor(p.id) {
                    blocked = Some(format!("цикл · уже следует за {}", self.actor.character));
                } else if purpose == Purpose::Invite {
                    if let Some(leader) =
                        owner(self.profiles, self.saved, p.id).filter(|o| o.id != self.actor.id)
                    {
                        blocked = Some(format!("лидер {}", leader.character));
                    } else if self.chosen.len() >= 8 {
                        blocked = Some("группа заполнена".into());
                    } else if self
                        .profiles
                        .iter()
                        .any(|other| self.chosen.contains(&other.id) && other.account == p.account)
                    {
                        blocked = Some("аккаунт уже выбран".into());
                    }
                }
            }
            rows.insert(
                p.character.to_lowercase(),
                Choice {
                    name: p.character.clone(),
                    profile: Some(p.id),
                    distance: None,
                    selected,
                    blocked,
                },
            );
        }
        if purpose == Purpose::Trust {
            for name in self.allowed {
                rows.entry(name.to_lowercase()).or_insert_with(|| Choice {
                    name: name.clone(),
                    profile: None,
                    distance: None,
                    selected: true,
                    blocked: None,
                });
            }
        }
        for player in visible {
            if player.name.eq_ignore_ascii_case(&self.actor.character) {
                continue;
            }
            let key = player.name.to_lowercase();
            if let Some(row) = rows.get_mut(&key) {
                row.distance = Some(
                    row.distance
                        .map_or(player.distance, |old| old.min(player.distance)),
                );
            } else if purpose == Purpose::Trust {
                rows.insert(
                    key,
                    Choice {
                        name: player.name.clone(),
                        profile: None,
                        distance: Some(player.distance),
                        selected: false,
                        blocked: None,
                    },
                );
            }
        }
        let mut result: Vec<_> = rows.into_values().collect();
        result.sort_by_key(|r| r.distance.unwrap_or(u64::MAX));
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn closest_first_with_stable_names_and_no_cross_party_assignments() {
        let profiles: Vec<_> = (1..=5)
            .map(|id| Profile {
                id,
                version: 1,
                account: id,
                world: "a".into(),
                character: format!("P{id}"),
                key: String::new(),
            })
            .collect();
        let mut saved = vec![Settings::default(); 5];
        saved[1].leader = true;
        saved[1].invitees = vec![3];
        for (index, leader) in [(1, 1), (4, 2)] {
            let mut route = crate::panel::party_setup::blank_route();
            route.links.push(crate::profiles::routes::Link {
                leader,
                range: None,
            });
            saved[index].route = Some(route);
        }
        let visible = [
            ("Guest", 10),
            ("P4", 30),
            ("p3", 20),
            ("P1", 1),
            ("guest", 55),
        ]
        .map(|(name, distance)| Nearby {
            id: 2,
            name: name.into(),
            distance,
        });
        let picker = Picker {
            profiles: &profiles,
            saved: &saved,
            actor: &profiles[0],
            chosen: &[4],
            allowed: &["P3".into(), "Old".into()],
        };
        let trust = picker.choices(Purpose::Trust, &visible);
        assert_eq!(
            trust.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            ["Guest", "P3", "P4", "Old", "P2", "P5"]
        );
        assert!(trust[1].selected && trust[3].selected);
        assert!(trust[0].profile.is_none());
        let invites = picker.choices(Purpose::Invite, &visible);
        assert!(invites[0].label().contains("лидер P2"));
        assert!(invites[1].selected && invites[1].blocked.is_none());
        assert_eq!(invites[1].profile, Some(4));
        assert!(invites[2].blocked.is_some());
        assert!(invites[3].distance.is_none());
        let leaders = picker.choices(Purpose::Follow, &visible);
        assert_eq!(leaders.len(), 4);
        assert!(leaders[0].blocked.is_none());
        for row in &leaders[2..] {
            assert!(row.label().contains("цикл"));
        }
    }
}
