//! Представление не владеет сессиями. Адрес команд — ID профиля, а не позиция строки.
use crate::profiles::Profile;
use crate::sessions::{Heartbeat, Party, Registry, State, Vitals};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

#[cfg(any(test, windows))]
mod artwork;
#[cfg(windows)]
mod desktop;
#[cfg(any(test, windows))]
mod desktop_party;
mod following;
#[cfg(windows)]
mod party_controls;
mod party_setup;
mod people;
mod profession;
mod role_launch;
mod scenarios;
mod splitter;
mod startup;
#[cfg(windows)]
mod windows;
#[cfg(any(test, windows))]
mod workers;
#[cfg(windows)]
pub use windows::{open, startup_error};

#[derive(Clone, Debug, Ord, PartialOrd, PartialEq, Eq)]
enum Group {
    Active(String, Vec<u32>),
    Solo,
    Unknown,
    Off,
}

#[derive(Clone, Copy, Debug, Ord, PartialOrd, PartialEq, Eq)]
#[repr(u8)]
enum Marker {
    Header,
    Guest,
    Connected,
    Paused,
    Failed,
    Offline,
    Pending,
}

const LEADER: u8 = 0x80;
const UNKNOWN: u8 = 101;

fn muted_name(flags: u8) -> bool {
    let marker = flags & !(LEADER | Badge::Skull as u8 | Badge::BrokenLink as u8);
    marker == Marker::Offline as u8 || marker == Marker::Failed as u8
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Badge {
    None = 0,
    Skull = 0x40,
    BrokenLink = 0x20,
}

impl Badge {
    fn for_bot(state: State, live: Option<&Heartbeat>) -> Self {
        match state {
            State::Online if live.is_some_and(|h| h.dead) => Self::Skull,
            State::Online | State::Stale | State::Stopping => Self::None,
            _ => Self::BrokenLink,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bars([[u32; 2]; 3]);

impl Bars {
    const EMPTY: Self = Self([[0, 0]; 3]);

    fn update(&mut self, vitals: Vitals) {
        for (bar, pair) in self.0.iter_mut().zip([vitals.cp, vitals.hp, vitals.mp]) {
            if pair[1] != 0 {
                *bar = pair;
            }
        }
    }

    fn percentages(self) -> [u8; 3] {
        self.0.map(|[current, maximum]| match (current, maximum) {
            (_, 0) => UNKNOWN,
            (0, _) => 0,
            (n, max) if n >= max => 100,
            _ => {
                let rounded =
                    (u64::from(current) * 100 + u64::from(maximum / 2)) / u64::from(maximum);
                rounded.clamp(1, 99) as u8
            }
        })
    }
}

// Все строки резервируют четыре места независимо от числа видимых значков.
struct IconColumn {
    size: i32,
    top: i32,
}

impl IconColumn {
    const CLASS_SLOT: i32 = 3;

    fn new(height: i32) -> Self {
        let size = (height * 4 / 5).max(1);
        Self {
            size,
            top: (height - size) / 2,
        }
    }

    fn left(&self, slot: i32) -> i32 {
        2 + slot * self.size
    }

    fn name_left(&self) -> i32 {
        self.left(Self::CLASS_SLOT) + self.size + 2
    }
}

// Координаты относительно строки. Одни и те же границы используются при отрисовке и наведении.
struct BarLayout {
    left: i32,
    right: i32,
    top: i32,
    stripe: i32,
}

impl BarLayout {
    fn new(width: i32, height: i32) -> Self {
        let stripe = ((height - 4) / 3).max(1);
        let right = width - 4;
        Self {
            left: right - (height * 2).min(width / 3),
            right,
            top: (height - 3 * stripe - 2) / 2,
            stripe,
        }
    }

    fn contains(&self, x: i32, y: i32) -> bool {
        (self.left..self.right).contains(&x)
            && (self.top..self.top + 3 * self.stripe + 2).contains(&y)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hint {
    Vitals(Bars),
    Class(&'static str),
}

impl Hint {
    fn text(self) -> String {
        match self {
            Self::Vitals(bars) => ["CP", "HP", "MP"]
                .into_iter()
                .zip(bars.0)
                .filter(|(_, [_, maximum])| *maximum != 0)
                .map(|(label, [value, maximum])| format!("{label} {value}/{maximum}"))
                .collect::<Vec<_>>()
                .join("\r\n"),
            Self::Class(name) => name.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    id: Option<i64>,
    text: String,
    group: Group,
    state: State,
    marker: Marker,
    badge: Badge,
    class_id: Option<u8>,
    leader: bool,
    bars: Bars,
    overview: String,
    diagnostics: String,
}

fn indicator(state: State, paused: bool) -> Marker {
    match state {
        State::Online if paused => Marker::Paused,
        State::Login | State::Selecting | State::Entering | State::Online => Marker::Connected,
        State::Failed => Marker::Failed,
        State::Idle | State::Stopped => Marker::Offline,
        State::Starting | State::Stale | State::Stopping => Marker::Pending,
    }
}

#[derive(Default)]
struct View {
    selected: Option<i64>,
    rendered_selection: Option<usize>,
    sort: usize,
    collapsed: BTreeSet<Group>,
    rows: Vec<Row>,
}

fn group(world: &str, state: State, live: Option<&Heartbeat>) -> Group {
    match live.map(|h| &h.party) {
        Some(Party::Active { members, .. }) => {
            Group::Active(world.into(), members.iter().map(|m| m.id).collect())
        }
        Some(Party::Solo) => Group::Solo,
        None if matches!(state, State::Idle | State::Stopped | State::Failed) => Group::Off,
        _ => Group::Unknown,
    }
}

// Один и тот же состав виден из нескольких окон. Ноль означает, что
// участник не знает лидера. Он не отменяет подтверждение другого участника.
#[derive(Default)]
struct Roster {
    bots: BTreeSet<u32>,
    bars: BTreeMap<u32, Bars>,
    dead: BTreeMap<u32, bool>,
    classes: BTreeMap<u32, u8>,
    leader: Option<u32>,
    conflict: bool,
}

impl Roster {
    fn observe(&mut self, own: u32, leader: u32) {
        self.bots.insert(own);
        if leader != 0 {
            self.conflict |= self.leader.is_some_and(|known| known != leader);
            self.leader = Some(leader);
        }
    }
}

impl Row {
    fn menu_actions(
        &self,
        before: &Heartbeat,
        group_menu: bool,
    ) -> Vec<crate::sessions::GameAction> {
        use crate::sessions::GameAction;

        if self.id.is_none() {
            return Vec::new();
        }
        // Между построением списка и чтением почтового ящика состав мог смениться.
        let same_party = match &self.group {
            Group::Active(world, _) => group(world, State::Online, Some(before)) == self.group,
            _ => false,
        };
        before
            .choices()
            .into_iter()
            .filter(|action| match action {
                GameAction::Town => !group_menu,
                GameAction::Leave => same_party,
                GameAction::Invite(..) => false,
                GameAction::Transfer(..) | GameAction::Expel(..) => same_party && self.leader,
            })
            .collect()
    }

    fn hint(&self, width: i32, height: i32, x: i32, y: i32) -> Option<Hint> {
        if self.marker == Marker::Header || !(0..width).contains(&x) || !(0..height).contains(&y) {
            return None;
        }
        if BarLayout::new(width, height).contains(x, y)
            && self.bars.0.iter().any(|pair| pair[1] != 0)
        {
            return Some(Hint::Vitals(self.bars));
        }
        let column = IconColumn::new(height);
        let class_left = column.left(IconColumn::CLASS_SLOT);
        if (class_left..class_left + column.size).contains(&x)
            && (column.top..column.top + column.size).contains(&y)
        {
            return profession::find(self.class_id?.into()).map(|class| Hint::Class(class.name));
        }
        None
    }

    // В Windows x64 данные строки помещаются в LPARAM. Нулевой код зарезервирован
    // для отсутствующей иконки, class_id 0 у Human Fighter имеет код 1.
    fn drawing_data(&self) -> u64 {
        let flags = self.marker as u8 | self.badge as u8 | if self.leader { LEADER } else { 0 };
        let [cp, hp, mp] = self.bars.percentages();
        let class_code = self.class_id.map_or(0, |id| id + 1);
        u64::from_le_bytes([flags, cp, hp, mp, class_code, 0, 0, 0])
    }

    fn informational(
        group: &Group,
        text: String,
        marker: Marker,
        badge: Badge,
        class_id: Option<u8>,
        leader: bool,
        bars: Bars,
    ) -> Self {
        Self {
            id: None,
            group: group.clone(),
            text,
            marker,
            badge,
            class_id,
            leader,
            bars,
            overview: String::new(),
            diagnostics: String::new(),
            state: State::Idle,
        }
    }
}

impl View {
    // Пока модель не сменила адресата и строки на месте, выделением владеет LISTBOX.
    // Он уже мог принять нажатие мыши, ещё не отправив LBN_SELCHANGE.
    fn sync_selection(&mut self, index: Option<usize>, rows_rebuilt: bool) -> bool {
        let previous = self.rendered_selection;
        self.rendered_selection = index;
        rows_rebuilt || previous != index
    }

    fn choose(&mut self, index: usize) {
        if let Some(row) = self.rows.get(index) {
            self.selected = row.id;
            if row.marker == Marker::Header && !self.collapsed.remove(&row.group) {
                self.collapsed.insert(row.group.clone());
            }
        }
    }

    fn refresh(&mut self, profiles: &[Profile], registry: &Registry, now: Instant) {
        let mut entries = Vec::new();
        let mut owners = BTreeMap::new();
        let mut inactive_members = BTreeMap::new();
        let mut rosters = BTreeMap::<Group, Roster>::new();
        for p in profiles {
            let attempt = registry.0.get(&p.id);
            let (state, live) = attempt.map_or((State::Idle, None), |a| a.snapshot(now));
            let key = group(&p.world, state, live.as_ref());
            if let Some(h) = &live {
                owners.insert((p.world.as_str(), h.own), key.clone());
                if let Party::Active { leader, .. } = &h.party {
                    rosters
                        .entry(key.clone())
                        .or_default()
                        .observe(h.own, *leader);
                }
            } else if let Some(id) = attempt.and_then(|a| a.watch.last_character_id()) {
                inactive_members.insert((p.world.as_str(), id), p.id);
            }
            entries.push((p, state, live, key, attempt));
        }

        // Совмещаем данные окон одного состава от старых к новым по каждой шкале.
        // Запись самого себя в группе может не содержать CP.
        entries.sort_by_key(|(_, _, live, ..)| live.as_ref().map(|h| h.at));
        for (_, _, live, key, _) in &entries {
            if let (
                Some(roster),
                Some(Heartbeat {
                    party: Party::Active { members, .. },
                    ..
                }),
            ) = (rosters.get_mut(key), live.as_ref())
            {
                for member in members {
                    if let Some(class_id) = member.class_id {
                        if profession::find(class_id).is_some() {
                            roster.classes.insert(member.id, class_id as u8);
                        } else {
                            roster.classes.remove(&member.id);
                        }
                    }
                    if let Some(dead) = member.dead {
                        roster.dead.insert(member.id, dead);
                    }
                    roster
                        .bars
                        .entry(member.id)
                        .or_insert(Bars::EMPTY)
                        .update(member.vitals);
                }
            }
        }
        // Размещение отключённого бота подтверждает только актуальный состав другого окна.
        let mut reported_groups = BTreeMap::new();
        for (key, roster) in &mut rosters {
            if let Group::Active(world, ids) = key {
                roster.conflict |= ids.iter().any(|id| {
                    owners
                        .get(&(world.as_str(), *id))
                        .is_some_and(|other| other != key)
                });
                if !roster.conflict {
                    for id in ids {
                        if let Some(&profile_id) = inactive_members.get(&(world.as_str(), *id)) {
                            reported_groups
                                .entry(profile_id)
                                .and_modify(|group| *group = Group::Unknown)
                                .or_insert_with(|| key.clone());
                        }
                    }
                }
            }
        }
        let mut visible = BTreeMap::<Group, Vec<Row>>::new();
        entries.sort_by_key(|(p, state, ..)| {
            let status = (self.sort == 1).then(|| state.label());
            (status, p.character.to_lowercase(), p.id)
        });
        for (profile, state, live, mut key, attempt) in entries {
            let paused = attempt.is_some_and(|a| {
                a.result.is_none() && a.watch.paused.load(std::sync::atomic::Ordering::Acquire)
            });
            let creating = attempt.is_some_and(|a| {
                a.result.is_none()
                    && !a.watch.has_sample()
                    && a.watch.create.load(std::sync::atomic::Ordering::Acquire)
            });
            let text = profile.character.clone();
            let status = format!(
                "{}{}{}",
                state.label(),
                if creating { " · Создание" } else { "" },
                if paused { " · Пауза" } else { "" }
            );
            if let Some(reported) = reported_groups.remove(&profile.id) {
                key = reported;
            } else if rosters.get(&key).is_some_and(|roster| roster.conflict) {
                key = Group::Unknown;
            }
            let roster = rosters.get(&key);
            let mut bars = Bars::EMPTY;
            if let Some(h) = &live {
                if let Some(group_bars) = roster.and_then(|r| r.bars.get(&h.own)) {
                    bars = *group_bars;
                }
                bars.update(h.vitals);
            }
            let leader = roster.and_then(|r| r.leader);
            let class_id = live.as_ref().and_then(|h| match h.class_id {
                Some(id) => profession::find(id).map(|_| id as u8),
                None => roster?.classes.get(&h.own).copied(),
            });
            let is_leader = live.as_ref().is_some_and(|h| Some(h.own) == leader);
            let badge = Badge::for_bot(state, live.as_ref());
            let identity = if badge == Badge::Skull {
                format!("{text} · Мёртв · {status}")
            } else {
                format!("{text} · {status}")
            };
            let mut overview = Vec::new();
            let mut diagnostics = Vec::new();
            if let Some(h) = &live {
                diagnostics.push(format!(
                    "Сессия {} · PID {} · поколение {} · объект {}",
                    h.session, h.pid, h.generation, h.own
                ));
            }
            if let Some(attempt) = attempt {
                if let Some(Err(error)) = &attempt.result {
                    overview.push(error.clone());
                }
                if state == State::Stale {
                    if let Some(last) = attempt.watch.latest() {
                        overview.push(format!(
                            "Последний снимок {} с назад. Управление временно недоступно.",
                            now.saturating_duration_since(last.at).as_secs()
                        ));
                    }
                }
                for note in [&attempt.watch.action, &attempt.watch.scene] {
                    let note = note.lock().unwrap();
                    if !note.is_empty() {
                        overview.push(note.clone());
                    }
                }
                diagnostics.push(format!("Журнал: {}", attempt.directory.display()));
            } else {
                diagnostics.push("Данные сессии появятся после запуска бота.".into());
            }
            overview.push(identity);
            if self.selected == Some(profile.id) {
                self.collapsed.remove(&key);
            }
            let rows = visible.entry(key.clone()).or_default();
            // Первой по сортировке может быть строка без собственного снимка.
            if live
                .as_ref()
                .is_some_and(|h| roster.and_then(|r| r.bots.first()) == Some(&h.own))
            {
                if let (Some(roster), Some(Party::Active { members, .. })) =
                    (roster, live.as_ref().map(|h| &h.party))
                {
                    for member in members {
                        if !roster.bots.contains(&member.id)
                            && !inactive_members.contains_key(&(profile.world.as_str(), member.id))
                        {
                            rows.push(Row::informational(
                                &key,
                                member.name.clone(),
                                Marker::Guest,
                                if roster.dead.get(&member.id) == Some(&true) {
                                    Badge::Skull
                                } else {
                                    Badge::None
                                },
                                roster.classes.get(&member.id).copied(),
                                roster.leader == Some(member.id),
                                roster.bars[&member.id],
                            ));
                        }
                    }
                }
            }
            rows.push(Row {
                id: Some(profile.id),
                group: key,
                text,
                overview: overview.join("\r\n"),
                diagnostics: diagnostics.join("\r\n"),
                state,
                marker: indicator(state, paused),
                badge,
                class_id,
                leader: is_leader,
                bars,
            });
        }
        self.rows.clear();
        for (index, (key, mut rows)) in visible.into_iter().enumerate() {
            let collapsed = self.collapsed.contains(&key);
            let header = match &key {
                Group::Active(..) => format!("Группа {}", index + 1),
                Group::Solo => "Без группы".into(),
                Group::Off => "Не запущены".into(),
                Group::Unknown => "Состав неизвестен".into(),
            };
            let symbol = if collapsed { "+" } else { "−" };
            self.rows.push(Row::informational(
                &key,
                format!("{symbol}  {header}"),
                Marker::Header,
                Badge::None,
                None,
                false,
                Bars::EMPTY,
            ));
            if collapsed {
                continue;
            }
            // Профили сохраняют выбранную сортировку. Гости идут после них.
            rows.sort_by_key(|row| row.marker == Marker::Guest);
            self.rows.extend(rows);
        }
        if !self.rows.iter().any(|r| r.id == self.selected) {
            self.selected = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::Member;
    fn profiles() -> Vec<Profile> {
        ["Zed", "Alex", "Next"]
            .into_iter()
            .enumerate()
            .map(|(i, name)| Profile {
                id: i as i64 + 1,
                version: 1,
                account: i as i64,
                character: name.into(),
                world: "ls".into(),
                key: String::new(),
            })
            .collect()
    }
    fn heartbeat(own: u32) -> Heartbeat {
        party_heartbeat(own, 3)
    }

    fn party_heartbeat(own: u32, size: u32) -> Heartbeat {
        Heartbeat {
            at: Instant::now(),
            session: own,
            class_id: None,
            pid: own + 10,
            generation: 1,
            own,
            dead: false,
            vitals: Vitals::default(),
            party: Party::Active {
                leader: 3,
                distribution: 1,
                members: (1..=size)
                    .map(|id| Member {
                        id,
                        name: format!("Player{id}"),
                        dead: None,
                        vitals: Vitals {
                            hp: [1, 2],
                            cp: [0, 1],
                            mp: [0, 1],
                        },
                        level: 10,
                        class_id: Some(2),
                    })
                    .collect(),
            },
        }
    }

    #[test]
    fn nine_members_keep_selection_when_leader_disconnects() {
        let template = profiles().remove(0);
        let mut registry = Registry::default();
        let mut profiles = Vec::new();
        for own in 1..=9 {
            let profile = Profile {
                id: i64::from(own),
                account: i64::from(own),
                character: format!("Player{own}"),
                ..template.clone()
            };
            registry
                .reserve(&profile, Default::default())
                .unwrap()
                .report(party_heartbeat(own, 9));
            profiles.push(profile);
        }

        let mut view = View::default();
        view.refresh(&profiles, &registry, Instant::now());
        let leader = view.rows.iter().find(|row| row.leader).unwrap();
        assert_eq!(leader.id, Some(3));
        view.selected = leader.id;
        assert_eq!(
            view.rows
                .iter()
                .filter(|row| row.marker == Marker::Connected)
                .count(),
            9
        );

        registry.0[&3]
            .watch
            .disconnected
            .store(true, std::sync::atomic::Ordering::Release);
        view.refresh(&profiles, &registry, Instant::now());
        assert_eq!(view.selected, Some(3));
        let mut rows = view.rows.iter().filter(|row| row.text == "Player3");
        let selected = rows.next().unwrap();
        assert_eq!(selected.id, view.selected);
        assert_eq!(selected.badge, Badge::BrokenLink);
        assert_eq!(selected.marker, Marker::Failed);
        assert!(!selected.leader);
        assert!(rows.next().is_none());
    }

    #[test]
    fn stale_group_menu_and_unconfirmed_leave_cannot_send_again() {
        use crate::sessions::GameAction;
        use std::time::Duration;

        let profiles = profiles();
        let mut registry = Registry::default();
        let watch = registry.reserve(&profiles[0], Default::default()).unwrap();
        let mut member = heartbeat(1);
        watch.report(member.clone());
        let mut view = View::default();
        view.refresh(&profiles[..1], &registry, Instant::now());
        let actor = &view.rows[1];
        let mut changed = member.clone();
        if let Party::Active { members, .. } = &mut changed.party {
            members.remove(1);
        }
        assert!(actor.menu_actions(&changed, true).is_empty());
        assert_eq!(actor.menu_actions(&member, true), vec![GameAction::Leave]);
        assert!(watch.request_context(member.clone(), GameAction::Leave));
        member.at = Instant::now();
        assert_eq!(
            watch.context_tick(&member, member.at),
            Some(GameAction::Leave)
        );
        let deadline = member.at + Duration::from_secs(15);
        assert_eq!(watch.context_tick(&member, deadline), None);
        assert!(!watch.context_busy());
        assert!(watch.action.lock().unwrap().contains("ERR-IG-025"));
        assert_eq!(watch.context_tick(&member, deadline), None);
    }

    #[test]
    fn party_commands_are_bound_to_the_acting_member_and_confirmed_once() {
        use crate::sessions::GameAction;
        let profiles = profiles();
        let mut registry = Registry::default();
        let watch = registry.reserve(&profiles[0], Default::default()).unwrap();
        let mut leader = heartbeat(3);
        watch.report(leader.clone());
        let mut view = View::default();
        view.refresh(&profiles[..1], &registry, Instant::now());
        let actor = &view.rows[1];
        let column = IconColumn::new(20);
        assert_eq!(column.name_left(), 68);
        assert!(column.name_left() > column.left(3) + column.size);
        let transfer = GameAction::Transfer(1, "Player1".into());
        assert!(actor.menu_actions(&leader, true).contains(&transfer));
        assert!(view.rows[2].menu_actions(&leader, true).is_empty());
        assert!(watch.request_context(leader.clone(), transfer.clone()));
        assert!(!watch.request_context(leader.clone(), GameAction::Leave));
        leader.at = Instant::now();
        assert_eq!(
            watch.context_tick(&leader, leader.at),
            Some(transfer.clone())
        );
        assert_eq!(watch.context_tick(&leader, leader.at), None);
        assert!(watch.context_busy());
        let old = leader.clone();
        if let Party::Active { leader, .. } = &mut leader.party {
            *leader = 1;
        }
        leader.at = Instant::now();
        assert_eq!(watch.context_tick(&leader, leader.at), None);
        assert!(!watch.context_busy());
        watch.report(leader.clone());
        assert!(!watch.request_context(old, transfer));
        leader.dead = true;
        assert_eq!(actor.menu_actions(&leader, true), vec![GameAction::Leave]);
        assert!(actor
            .menu_actions(&leader, false)
            .contains(&GameAction::Town));
        watch.report(leader.clone());
        assert!(watch.request_context(leader.clone(), GameAction::Town));
        leader.generation += 1;
        leader.at = Instant::now();
        assert_eq!(watch.context_tick(&leader, leader.at), None);
        assert!(!watch.context_busy());
    }

    #[test]
    fn selection_follows_profile_between_groups_and_clears_on_removal() {
        let mut view = View::default();
        let mut registry = Registry::default();
        let p = profiles();
        view.refresh(&[], &registry, Instant::now());
        assert!(view.rows.is_empty());
        view.refresh(&p, &registry, Instant::now());
        assert_eq!(view.rows[0].text, "−  Не запущены");
        assert_eq!(view.rows[3].text, "Zed");
        view.choose(3);
        view.sort = 1;
        registry
            .reserve(&p[0], Default::default())
            .unwrap()
            .report(heartbeat(1));
        view.refresh(&p, &registry, Instant::now());
        assert_eq!(view.selected, Some(1));
        assert_eq!(view.rows[0].text, "−  Группа 1");
        assert_eq!(view.rows[1].id, view.selected);
        assert_eq!(view.rows[1].state, State::Online);
        let mut solo = heartbeat(1);
        solo.party = Party::Solo;
        registry.0[&1].watch.report(solo);
        view.refresh(&p, &registry, Instant::now());
        assert_eq!(view.rows[0].text, "−  Без группы");
        assert_eq!(view.selected, Some(1));
        assert_eq!(view.rows[1].id, view.selected);
        view.refresh(&p[1..], &registry, Instant::now());
        assert_eq!(view.selected, None);
        assert_eq!(view.rows.len(), 3);
        assert_eq!(view.rows[0].text, "−  Не запущены");
        assert_eq!(view.rows[1].state, State::Idle);
    }
    #[test]
    fn bars_scale_independently_and_keep_unknown_distinct_from_zero() {
        let mut bars = Bars::EMPTY;
        bars.update(Vitals {
            cp: [u32::MAX, u32::MAX],
            hp: [0, 7],
            mp: [5, 0],
        });
        assert_eq!(bars.percentages(), [100, 0, UNKNOWN]);
        bars.update(Vitals {
            cp: [1, 9999],
            hp: [u32::MAX, 1],
            mp: [2, 3],
        });
        assert_eq!(bars.percentages(), [1, 100, 67]);
    }

    #[test]
    fn bars_follow_character_and_expire_with_the_snapshot() {
        let mut view = View::default();
        let profiles = profiles();
        let mut registry = Registry::default();
        let watch = registry.reserve(&profiles[0], Default::default()).unwrap();
        let other = registry.reserve(&profiles[1], Default::default()).unwrap();
        let mut peer = heartbeat(2);
        if let Party::Active { members, .. } = &mut peer.party {
            members[0].vitals.cp = [20, 80];
        }
        other.report(peer);
        let mut own = heartbeat(1);
        let now = own.at;
        own.vitals.hp = [75, 100];
        own.vitals.mp = [4, 10];
        if let Party::Active { members, .. } = &mut own.party {
            members[0].vitals.cp = [0, 0];
            members[2].vitals.cp = [3, 5];
        }
        watch.report(own.clone());
        view.refresh(&profiles, &registry, now);
        let row = |view: &View| {
            view.rows
                .iter()
                .find(|r| r.id == Some(1))
                .unwrap()
                .drawing_data()
                .to_le_bytes()
        };
        assert_eq!(&row(&view)[..4], &[Marker::Connected as u8, 25, 75, 40]);
        let guest = view
            .rows
            .iter()
            .find(|r| r.marker == Marker::Guest)
            .unwrap();
        assert_eq!(
            &guest.drawing_data().to_le_bytes()[..4],
            &[Marker::Guest as u8 | LEADER, 60, 50, 0]
        );
        own.vitals.mp[0] = 2;
        watch.report(own.clone());
        view.refresh(&profiles, &registry, now);
        assert_eq!(&row(&view)[..4], &[Marker::Connected as u8, 25, 75, 20]);
        own.party = Party::Solo;
        watch.report(own);
        view.refresh(&profiles, &registry, now);
        assert_eq!(
            &row(&view)[..4],
            &[Marker::Connected as u8, UNKNOWN, 75, 20]
        );
        view.refresh(
            &profiles,
            &registry,
            now + std::time::Duration::from_secs(3),
        );
        assert!(view.rows.iter().all(|r| r.bars == Bars::EMPTY));
    }

    #[test]
    fn hover_targets_the_full_band_including_empty_space_and_guest_rows() {
        let profiles = profiles();
        let mut view = View::default();
        let mut registry = Registry::default();
        let mut sample = heartbeat(1);
        if let Party::Active { members, .. } = &mut sample.party {
            members[1].vitals = Vitals {
                cp: [0, 511],
                hp: [847, 1200],
                mp: [7, 0],
            };
        }
        registry
            .reserve(&profiles[0], Default::default())
            .unwrap()
            .report(sample);
        view.refresh(&profiles[..1], &registry, Instant::now());
        let guest = &view.rows[2];
        assert_eq!(guest.marker, Marker::Guest);
        assert!(view.rows[0].hint(176, 20, 140, 3).is_none());
        let hint = |x, y| guest.hint(176, 20, x, y).map(Hint::text);
        for y in 1..=17 {
            for x in 132..172 {
                assert_eq!(hint(x, y).as_deref(), Some("CP 0/511\r\nHP 847/1200"));
            }
        }
        for (x, y) in [(131, 2), (172, 2), (142, 0), (142, 18), (142, 21)] {
            assert_eq!(hint(x, y), None);
        }
        assert_eq!(view.selected, None);
    }

    #[test]
    fn hover_keeps_exact_values_when_rounded_width_does_not_change() {
        let mut view = View::default();
        let mut registry = Registry::default();
        let profiles = profiles();
        let watch = registry.reserve(&profiles[0], Default::default()).unwrap();
        let mut sample = heartbeat(1);
        let now = sample.at;
        sample.vitals.hp = [8000, 10000];
        watch.report(sample.clone());
        view.refresh(&profiles[..1], &registry, now);
        let before = view.rows[1].drawing_data();
        let hp = |view: &View| view.rows[1].hint(240, 30, 210, 14).unwrap().text();
        assert!(hp(&view).contains("HP 8000/10000"));
        sample.vitals.hp[0] += 1;
        watch.report(sample);
        view.refresh(&profiles[..1], &registry, now);
        assert_eq!(view.rows[1].drawing_data(), before);
        assert!(hp(&view).contains("HP 8001/10000"));
        view.refresh(
            &profiles[..1],
            &registry,
            now + std::time::Duration::from_secs(3),
        );
        assert_eq!(view.rows[1].hint(240, 30, 210, 14), None);
    }

    #[test]
    fn missing_resources_keep_their_slots_but_do_not_create_tooltip_lines() {
        let mut row = Row::informational(
            &Group::Solo,
            "Guest".into(),
            Marker::Guest,
            Badge::None,
            None,
            false,
            Bars::EMPTY,
        );
        for mask in 0..8 {
            let mut lines = Vec::new();
            let mut expected = [UNKNOWN; 3];
            for (index, label) in ["CP", "HP", "MP"].into_iter().enumerate() {
                row.bars.0[index] = if mask & (1 << index) != 0 {
                    lines.push(format!("{label} 0/100"));
                    expected[index] = 0;
                    [0, 100]
                } else {
                    [7, 0]
                };
            }
            assert_eq!(row.bars.percentages(), expected);
            assert_eq!(
                row.hint(176, 20, 140, 8).map(Hint::text),
                (mask != 0).then(|| lines.join("\r\n"))
            );
        }
    }

    #[test]
    fn class_icon_uses_current_party_data_and_preserves_a_confirmed_zero_id() {
        let profiles = profiles();
        let mut registry = Registry::default();
        let mut view = View::default();
        let first = registry.reserve(&profiles[0], Default::default()).unwrap();
        let second = registry.reserve(&profiles[1], Default::default()).unwrap();
        let sample = |own, class_id| {
            let mut h = heartbeat(own);
            if let Party::Active { members, .. } = &mut h.party {
                members[0].class_id = (class_id != 0 || own != 1).then_some(class_id);
                members[2].class_id = Some(97);
            }
            h
        };
        let code = |view: &View| {
            let bot = view.rows.iter().find(|row| row.id == Some(1)).unwrap();
            bot.drawing_data().to_le_bytes()[4]
        };
        first.report(sample(1, 0));
        view.refresh(&profiles, &registry, Instant::now());
        assert_eq!(code(&view), 0);
        let leader = view.rows.iter().find(|row| row.leader).unwrap();
        assert_eq!(leader.marker, Marker::Guest);
        assert_eq!(leader.drawing_data().to_le_bytes()[4], 98);
        for height in [20, 30, 40] {
            let column = IconColumn::new(height);
            let end = column.name_left() - 2;
            let start = end - column.size;
            for x in [start, end - 1] {
                assert_eq!(
                    leader.hint(360, height, x, height / 2),
                    Some(Hint::Class("Cardinal"))
                );
            }
            for x in [column.left(1), start - 1, end, column.name_left()] {
                assert_eq!(leader.hint(360, height, x, height / 2), None);
            }
        }
        second.report(sample(2, 0));
        first.report(sample(1, 0));
        view.refresh(&profiles, &registry, Instant::now());
        assert_eq!(code(&view), 1);
        for (id, expected) in [(9, 10), (92, 93), (u32::MAX, 0)] {
            second.report(sample(2, id));
            view.refresh(&profiles, &registry, Instant::now());
            assert_eq!(code(&view), expected);
        }
        let mut solo = sample(1, 9);
        solo.party = Party::Solo;
        solo.class_id = Some(0);
        first.report(solo.clone());
        view.refresh(&profiles, &registry, Instant::now());
        assert_eq!(code(&view), 1);
        solo.class_id = None;
        first.report(solo);
        view.refresh(&profiles, &registry, Instant::now());
        assert_eq!(code(&view), 0);
    }

    #[test]
    fn death_revive_and_disconnect_replace_the_badge_without_changing_selection() {
        let mut view = View::default();
        let profiles = profiles();
        let mut registry = Registry::default();
        let now = Instant::now();
        view.refresh(&profiles[..1], &registry, now);
        assert_eq!(view.rows[1].badge, Badge::BrokenLink);
        view.choose(1);
        let watch = registry.reserve(&profiles[0], Default::default()).unwrap();
        let mut sample = heartbeat(3);
        sample.at = now;
        sample.dead = true;
        watch.report(sample.clone());
        view.refresh(&profiles[..1], &registry, now);
        let row = &view.rows[1];
        assert_eq!(
            row.drawing_data().to_le_bytes()[0],
            Marker::Connected as u8 | LEADER | Badge::Skull as u8
        );
        assert!(row.overview.contains("Мёртв"));
        assert!(view
            .rows
            .iter()
            .filter(|row| row.marker == Marker::Guest)
            .all(|row| row.badge == Badge::None));
        sample.dead = false;
        sample.vitals.hp = [0, 100];
        watch.report(sample);
        view.refresh(&profiles[..1], &registry, now);
        assert_eq!(view.rows[1].badge, Badge::None);
        view.refresh(
            &profiles[..1],
            &registry,
            now + std::time::Duration::from_secs(3),
        );
        assert_eq!(view.rows[1].badge, Badge::None);
        watch
            .disconnected
            .store(true, std::sync::atomic::Ordering::Release);
        view.refresh(&profiles[..1], &registry, now);
        assert_eq!(view.rows[1].badge, Badge::BrokenLink);
        assert_eq!(view.selected, Some(1));
    }

    #[test]
    fn guest_skull_needs_a_current_observation_and_never_implies_logout() {
        let mut view = View::default();
        let profiles = profiles();
        let mut registry = Registry::default();
        let watch = registry.reserve(&profiles[0], Default::default()).unwrap();
        for (dead, expected) in [
            (Some(true), Badge::Skull),
            (None, Badge::None),
            (Some(false), Badge::None),
        ] {
            let mut sample = heartbeat(1);
            if let Party::Active { members, .. } = &mut sample.party {
                members[2].dead = dead;
            }
            watch.report(sample);
            view.refresh(&profiles[..1], &registry, Instant::now());
            let guest = view.rows.iter().find(|row| row.leader).unwrap();
            assert_eq!(guest.marker, Marker::Guest);
            assert_eq!(guest.badge, expected);
        }
    }

    #[test]
    fn timer_ticks_do_not_overwrite_pending_native_selection() {
        let mut view = View::default();
        assert!(view.sync_selection(Some(1), true));
        assert!(!view.sync_selection(Some(1), false));
        assert!(view.sync_selection(Some(2), false));
        assert!(!view.sync_selection(Some(2), false));
        assert!(view.sync_selection(Some(2), true));
        assert!(view.sync_selection(None, false));
    }

    #[test]
    fn compact_rows_keep_status_visible_and_separate_details() {
        let mut view = View::default();
        let mut registry = Registry::default();
        let profiles = profiles();
        let watch = registry.reserve(&profiles[0], "logs/test".into()).unwrap();
        watch.report(heartbeat(1));
        *watch.action.lock().unwrap() = "ERR-IG-025: результат не подтверждён".into();
        *watch.scene.lock().unwrap() = "Игроки 2".into();
        view.refresh(&profiles, &registry, Instant::now());
        let row = view.rows.iter().find(|row| row.id == Some(1)).unwrap();
        assert_eq!(row.text, "Zed");
        assert!(!row.overview.contains("LS [x10]"));
        assert!(!row.text.contains(State::Online.label()));
        assert!(row.overview.contains(State::Online.label()));
        assert!(row.overview.starts_with("ERR-IG-025"));
        assert!(row.overview.contains("Игроки 2"));
        assert!(!row.overview.contains("Журнал:"));
        assert!(row.diagnostics.contains("PID 11"));
        assert!(row.diagnostics.contains("logs/test"));
        assert!(!row.diagnostics.contains(State::Online.label()));
        assert!(!row.diagnostics.contains("ERR-IG-025"));
        assert!(!row.diagnostics.contains("Игроки 2"));
        let before = row.text.clone();
        watch
            .paused
            .store(true, std::sync::atomic::Ordering::Release);
        view.refresh(&profiles, &registry, Instant::now());
        let paused = view.rows.iter().find(|row| row.id == Some(1)).unwrap();
        assert_eq!(paused.text, before);
        assert!(paused.overview.contains("Пауза"));
        assert_eq!(paused.marker, indicator(State::Online, true));
    }

    #[test]
    fn only_names_in_the_inactive_section_are_muted() {
        for state in [
            State::Idle,
            State::Stopped,
            State::Failed,
            State::Starting,
            State::Login,
            State::Selecting,
            State::Entering,
            State::Online,
            State::Stale,
            State::Stopping,
        ] {
            let flags = indicator(state, false) as u8 | Badge::for_bot(state, None) as u8;
            assert_eq!(muted_name(flags), group("ls", state, None) == Group::Off);
        }
        assert!(!muted_name(Marker::Header as u8));
        assert!(!muted_name(Marker::Guest as u8 | LEADER));
        assert!(!muted_name(Marker::Paused as u8));
    }

    #[test]
    fn distinct_indicators_preserve_connection_and_failure_priority() {
        let colors = BTreeSet::from([
            indicator(State::Idle, false),
            indicator(State::Starting, false),
            indicator(State::Online, false),
            indicator(State::Online, true),
            indicator(State::Failed, false),
        ]);
        assert_eq!(colors.len(), 5);
        assert!(!colors.contains(&Marker::Header));
        assert_eq!(
            indicator(State::Stale, true),
            indicator(State::Starting, false)
        );
        assert_eq!(
            indicator(State::Failed, true),
            indicator(State::Failed, false)
        );
    }

    #[test]
    fn stopping_member_never_reappears_as_a_guest_during_delayed_logout() {
        let mut profiles = profiles();
        profiles[1].character = "Player2".into();
        profiles[2].world = "other".into();
        let mut registry = Registry::default();
        for (profile, own) in profiles.iter().zip([1, 2, 1]) {
            registry
                .reserve(profile, Default::default())
                .unwrap()
                .report(heartbeat(own));
        }
        let mut view = View::default();
        let now = Instant::now();
        view.refresh(&profiles, &registry, now);
        view.selected = Some(2);
        registry.0[&2].watch.stop();
        for state in [State::Stopping, State::Stopped] {
            if state == State::Stopped {
                registry.0.get_mut(&2).unwrap().result = Some(Ok(()));
            }
            view.refresh(&profiles, &registry, now);
            let row = view.rows.iter().find(|r| r.id == Some(2)).unwrap();
            assert_eq!(row.state, state);
            assert_eq!(row.group, Group::Active("ls".into(), vec![1, 2, 3]));
            if state == State::Stopped {
                assert_eq!(row.badge, Badge::BrokenLink);
                assert_eq!(row.marker, Marker::Offline);
            }
            assert!(view.rows.iter().any(|r| {
                r.group == row.group && r.marker == Marker::Guest && r.text == "Player3"
            }));
            assert_eq!(row.bars, Bars::EMPTY);
            assert_eq!(view.selected, Some(2));
            let guests: Vec<_> = view
                .rows
                .iter()
                .filter(|r| r.marker == Marker::Guest && r.text == "Player2")
                .map(|r| &r.group)
                .collect();
            assert_eq!(guests, [&Group::Active("other".into(), vec![1, 2, 3])]);
        }
        let mut remaining = heartbeat(1);
        remaining.party = Party::Solo;
        registry.0[&1].watch.report(remaining);
        view.refresh(&profiles, &registry, Instant::now());
        assert_eq!(view.rows.iter().filter(|r| r.id == Some(2)).count(), 1);
        assert!(view
            .rows
            .iter()
            .any(|r| r.id == Some(2) && r.group == Group::Off));
        assert_eq!(view.selected, Some(2));
    }

    #[test]
    fn disconnected_member_needs_a_fresh_witness_and_zero_never_implies_leadership() {
        let p = profiles();
        let mut registry = Registry::default();
        let mut view = View::default();
        let witness = registry.reserve(&p[0], Default::default()).unwrap();
        let member = registry.reserve(&p[1], Default::default()).unwrap();
        member.report(heartbeat(2));
        member
            .disconnected
            .store(true, std::sync::atomic::Ordering::Release);
        let mut sample = heartbeat(1);
        if let Party::Active { leader, .. } = &mut sample.party {
            *leader = 0;
        }
        let now = sample.at;
        witness.report(sample);
        view.refresh(&p[..2], &registry, now);
        assert!(!view.rows.iter().any(|r| r.leader));
        let row = view.rows.iter().find(|r| r.id == Some(2)).unwrap();
        assert!(matches!(row.group, Group::Active(..)));
        assert_eq!(row.badge, Badge::BrokenLink);
        assert_eq!(row.marker, Marker::Failed);
        view.refresh(&p[..2], &registry, now + std::time::Duration::from_secs(3));
        assert!(view
            .rows
            .iter()
            .any(|r| r.id == Some(2) && r.group == Group::Off));
    }

    #[test]
    fn guests_cannot_control_bots_or_collapse_groups() {
        let mut view = View::default();
        let mut p = profiles();
        p[2].world = "other".into();
        let mut registry = Registry::default();
        for (profile, own) in p.iter().zip([1, 2, 1]) {
            registry
                .reserve(profile, Default::default())
                .unwrap()
                .report(heartbeat(own));
        }
        view.refresh(&p, &registry, Instant::now());
        assert_eq!(view.rows.len(), 8);
        assert_eq!(view.rows[0].text, "−  Группа 1");
        assert_eq!(view.rows.iter().filter(|r| r.leader).count(), 2);
        let guest = &view.rows[3];
        assert_eq!(guest.marker, Marker::Guest);
        assert_eq!(guest.text, "Player3");
        assert!(guest.leader);
        view.choose(1);
        view.choose(3);
        assert_eq!(view.selected, None);
        assert!(view.collapsed.is_empty());
        view.choose(0);
        view.refresh(&p, &registry, Instant::now());
        assert_eq!(view.rows.len(), 5);
        view.choose(0);
        let mut changed = heartbeat(2);
        changed.party = Party::Solo;
        registry.0[&2].watch.report(changed);
        view.refresh(&p, &registry, Instant::now());
        assert!(view
            .rows
            .iter()
            .any(|r| r.text.contains("Состав неизвестен")));
    }

    #[test]
    fn known_leader_wins_over_zero_regardless_of_order_and_conflicts_clear_the_crown() {
        let mut view = View::default();
        let p = profiles();
        let mut registry = Registry::default();
        for profile in &p {
            registry.reserve(profile, Default::default()).unwrap();
        }
        let report = |id, leader| {
            let mut sample = heartbeat(id);
            if let Party::Active { leader: value, .. } = &mut sample.party {
                *value = leader;
            }
            registry.0[&i64::from(id)].watch.report(sample);
        };
        report(1, 2);
        report(2, 0);
        view.refresh(&p, &registry, Instant::now());
        assert_eq!(view.rows[1].id, Some(2));
        view.choose(1);
        for (first, second, expected) in
            [(2, 0, Some(2)), (0, 1, Some(1)), (0, 0, None), (1, 2, None)]
        {
            report(1, first);
            report(2, second);
            view.refresh(&p, &registry, Instant::now());
            assert_eq!(view.selected, Some(2));
            assert_eq!(
                view.rows.iter().find(|r| r.leader).and_then(|r| r.id),
                expected
            );
            assert!(view.rows.iter().filter(|r| r.leader).count() <= 1);
        }
    }
}
