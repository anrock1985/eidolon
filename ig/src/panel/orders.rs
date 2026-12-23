//! Меню привязывает исполнителя и адресата до открытия системного окна.
use super::super::following;
use super::*;
use crate::sessions::coordination::{Assignment, Roster, Stations, Task};
use crate::sessions::movement::{
    Formation, March, DEFAULT_RADIUS, DEFAULT_RECOVERY, LINE_STEP, RING_RADIUS, SLOT_RADIUS,
    STATION_RADIUS,
};
use crate::sessions::team::{same_roster, Resource, Selection, ROLES};
use crate::sessions::{Actor, Heartbeat, Party};
use std::sync::Arc;

const FIRST: usize = 200;
pub(super) enum Order {
    Refresh,
    Regroup(Vec<(i64, Heartbeat, Actor)>, March),
    Hold(Stations),
    Readiness(Roster),
    StopFollowing(Vec<(i64, Heartbeat, Formation)>),
    Assign(Roster, Task, Assignment),
    Pause(Vec<(i64, Heartbeat)>, bool),
    Role(&'static str),
    SaveRoute(Formation),
    RestoreRoute,
    ForgetRoute,
    Move(Box<(Formation, Formation)>),
    Select(Actor, Option<(i64, Heartbeat)>, Option<Resource>),
}

#[derive(Default)]
pub(super) struct Orders(Vec<(i64, Heartbeat, Order)>);

pub(super) unsafe fn submenu(menu: HMENU, title: &str) -> Option<HMENU> {
    let child = CreatePopupMenu();
    if child.is_null() {
        return None;
    }
    if AppendMenuW(
        menu,
        MF_POPUP,
        child as usize,
        wide(&title.replace('&', "&&")).as_ptr(),
    ) == 0
    {
        DestroyMenu(child);
        return None;
    }
    Some(child)
}

unsafe fn note(menu: HMENU, text: &str) {
    AppendMenuW(menu, MF_GRAYED, 0, wide(text).as_ptr());
}

impl Orders {
    unsafe fn add(
        &mut self,
        menu: HMENU,
        label: &str,
        checked: bool,
        id: i64,
        h: &Heartbeat,
        order: Order,
    ) {
        let flags = if checked { MF_CHECKED } else { MF_STRING };
        let number = FIRST + self.0.len();
        if number < GAME_FIRST as usize
            && AppendMenuW(
                menu,
                flags,
                number,
                wide(&label.replace('&', "&&")).as_ptr(),
            ) != 0
        {
            self.0.push((id, h.clone(), order));
        }
    }

    pub(super) unsafe fn group(
        &mut self,
        menu: HMENU,
        view: &View,
        registry: &Registry,
        group: &Group,
    ) {
        let now = Instant::now();
        let members: Vec<_> = view
            .rows
            .iter()
            .filter(|r| &r.group == group)
            .filter_map(|row| {
                let id = row.id?;
                let h = registry.0.get(&id)?.snapshot(now).1?;
                (super::super::group(&registry.0[&id].profile.world, State::Online, Some(&h))
                    == *group)
                    .then_some((id, h))
            })
            .collect();
        if let Some((id, h)) = members.first() {
            if members.len() > 1 {
                for (title, mode) in [
                    ("Собраться у…", March::Gather),
                    ("Следовать группой за…", March::Follow),
                    ("Кольцо вокруг…", March::Ring),
                    ("Линия вдоль оси X у…", March::Line),
                ] {
                    let Some(gather) = submenu(menu, title) else {
                        continue;
                    };
                    for (leader, anchor) in members.iter().filter(|(_, h)| !h.dead) {
                        let participants: Option<Vec<_>> = members
                            .iter()
                            .filter(|(id, _)| id != leader)
                            .map(|(id, sample)| {
                                let team = registry.0[id].watch.team.lock().unwrap();
                                let actor = *team.visible.get(&anchor.own)?;
                                (team.movement && !team.active() && !sample.dead)
                                    .then(|| (*id, sample.clone(), actor))
                            })
                            .collect();
                        let name = &registry.0[leader].profile.character;
                        if let Some(list) = participants {
                            self.add(
                                gather,
                                name,
                                false,
                                *leader,
                                anchor,
                                Order::Regroup(list, mode),
                            );
                        } else {
                            note(
                                gather,
                                &format!(
                                    "{} · проверьте видимость и назначения",
                                    name.replace('&', "&&")
                                ),
                            );
                        }
                    }
                }
            }
            self.add(
                menu,
                "Готовность участников",
                false,
                *id,
                h,
                Order::Readiness(members.clone()),
            );
            let stations: Option<Stations> = members
                .iter()
                .map(|(profile, sample)| {
                    let watch = &registry.0[profile].watch;
                    if sample.dead || !watch.can_act() || watch.context_busy() {
                        return None;
                    }
                    let team = watch.team.lock().unwrap();
                    let point = team.position?;
                    (!team.active()).then(|| (*profile, sample.clone(), point))
                })
                .collect();
            if let Some(points) = stations {
                self.add(
                    menu,
                    "Удерживать позиции группы…",
                    false,
                    *id,
                    h,
                    Order::Hold(points),
                );
            }
            let followers: Vec<_> = members
                .iter()
                .filter_map(|(profile, sample)| {
                    let team = registry.0[profile].watch.team.lock().unwrap();
                    team.formation
                        .assigned()
                        .then(|| (*profile, sample.clone(), team.formation.clone()))
                })
                .collect();
            if !followers.is_empty() {
                self.add(
                    menu,
                    "Снять назначения движения…",
                    false,
                    *id,
                    h,
                    Order::StopFollowing(followers),
                );
            }
            if let Some(tasks) = submenu(menu, "По ролям · только выбор цели")
            {
                for task in [
                    Task::Assist,
                    Task::Heal(30),
                    Task::Heal(60),
                    Task::Heal(90),
                    Task::Mana(30),
                    Task::Mana(60),
                    Task::Mana(90),
                ] {
                    let Some(assignment) = registry.assignment(&members, task, now) else {
                        note(tasks, &format!("{} · нет пары", task.label()));
                        continue;
                    };
                    let executor = &registry.0[&assignment.executor].profile.character;
                    let label =
                        format!("{} · {executor} → #{}", task.label(), assignment.target.id);
                    self.add(
                        tasks,
                        &label,
                        false,
                        *id,
                        h,
                        Order::Assign(members.clone(), task, assignment),
                    );
                }
            }
            for (title, pause) in [
                ("Пауза всех ботов группы", true),
                ("Продолжить всех ботов группы", false),
            ] {
                self.add(
                    menu,
                    title,
                    false,
                    *id,
                    h,
                    Order::Pause(members.clone(), pause),
                );
            }
        }
    }

    pub(super) unsafe fn actor(
        &mut self,
        menu: HMENU,
        registry: &Registry,
        id: i64,
        h: &Heartbeat,
        leader: bool,
        guest: Option<&str>,
    ) {
        let entry = &registry.0[&id];
        let team = entry.watch.team.lock().unwrap();
        let visible = team.visible.clone();
        let plan = team.formation.clone();
        let change = |next| Order::Move(Box::new((plan.clone(), next)));
        let stop = || {
            let mut next = plan.clone();
            next.clear_targets();
            change(next)
        };
        let movement = team.movement;
        let position = team.position;
        let target = team.target;
        let roles = team.roles.clone();
        drop(team);

        let mut names = std::collections::BTreeMap::new();
        if let Party::Active {
            members,
            leader: own_leader,
            ..
        } = &h.party
        {
            self.add(menu, "Сверить состав", false, id, h, Order::Refresh);
            if *own_leader == 0 {
                note(menu, "Сессия ещё не подтвердила лидера");
            } else if *own_leader == h.own && !leader {
                note(menu, "Окна расходятся по лидерству");
            }
            for member in members {
                if !member.name.is_empty() {
                    names.insert(member.id, member.name.clone());
                }
            }
        }
        let mut peers = Vec::new();
        let mut followers = Vec::new();
        for (&other, attempt) in &registry.0 {
            if id == other || attempt.profile.world != entry.profile.world {
                continue;
            }
            if let Some(peer) = attempt.snapshot(Instant::now()).1.filter(|p| !p.dead) {
                names
                    .entry(peer.own)
                    .or_insert_with(|| attempt.profile.character.clone());
                let other_team = attempt.watch.team.lock().unwrap();
                if other_team.formation.leaders.iter().any(|a| a.id == h.own) {
                    followers.push(attempt.profile.character.as_str());
                }
                if let Some(actor) = visible.get(&other_team.target) {
                    peers.push((other_team.roles.contains("assist"), other, peer, *actor));
                }
            }
        }
        if let Some(actor) = visible.get(&target).filter(|a| a.kind == 1) {
            names
                .entry(actor.id)
                .or_insert_with(|| format!("Текущая цель #{}", actor.id));
        }
        let matches = |object: &u32| {
            guest.is_none_or(|name| {
                names
                    .get(object)
                    .is_some_and(|s| s.eq_ignore_ascii_case(name))
                    && names
                        .values()
                        .filter(|s| s.eq_ignore_ascii_case(name))
                        .count()
                        == 1
            })
        };
        if guest.is_none() {
            if !followers.is_empty() {
                followers.sort_unstable();
                note(
                    menu,
                    &format!(
                        "Следуют за мной · {}",
                        followers.join(", ").replace('&', "&&")
                    ),
                );
            }
            if let Some(roles_menu) = submenu(menu, "Роли профиля") {
                for &(role, label) in ROLES {
                    self.add(
                        roles_menu,
                        label,
                        roles.contains(role),
                        id,
                        h,
                        Order::Role(role),
                    );
                }
            }
        }
        if h.dead {
            return;
        }
        let players: Vec<_> = names
            .iter()
            .filter(|(object, _)| matches(object))
            .filter_map(|(object, name)| {
                visible
                    .get(object)
                    .filter(|a| a.kind == 1)
                    .map(|a| (*a, name))
            })
            .collect();
        if !entry.watch.can_act() || entry.watch.context_busy() {
            if guest.is_none() && plan.assigned() {
                self.add(menu, "Снять назначение движения", false, id, h, stop());
            }
            return;
        }
        if !players.is_empty() {
            if let Some(select) = submenu(menu, "Выбрать целью") {
                for &(actor, name) in &players {
                    self.add(
                        select,
                        name,
                        target == actor.id,
                        id,
                        h,
                        Order::Select(actor, None, None),
                    );
                }
                if guest.is_none() {
                    for (label, resource) in [("HP", Resource::Hp), ("MP", Resource::Mp)] {
                        if let Some((actor, name)) = resource
                            .recipient(h)
                            .and_then(|recipient| players.iter().find(|(a, _)| a.id == recipient))
                        {
                            self.add(
                                select,
                                &format!("Минимум {label} % · {name}"),
                                false,
                                id,
                                h,
                                Order::Select(*actor, None, Some(resource)),
                            );
                        }
                    }
                }
            }
        } else if guest.is_some() {
            note(menu, "Участник не наблюдается в этой сессии");
        }
        peers.sort_by_key(|(primary, other, ..)| (!primary, *other));
        if guest.is_none() && !peers.is_empty() {
            if let Some(assist) = submenu(menu, "Ассист · только выбор цели")
            {
                for (primary, other, peer, actor) in peers {
                    let prefix = if primary { "★ " } else { "" };
                    let label = format!("{prefix}{} → #{}", names[&peer.own], actor.id);
                    self.add(
                        assist,
                        &label,
                        false,
                        id,
                        h,
                        Order::Select(actor, Some((other, peer)), None),
                    );
                }
            }
        }
        let Some(moves) = submenu(menu, "Движение") else {
            return;
        };
        if guest.is_none() {
            if !plan.assigned() {
                if let Some(point) = position {
                    self.add(
                        moves,
                        "Удерживать эту позицию…",
                        false,
                        id,
                        h,
                        Order::Hold(vec![(id, h.clone(), point)]),
                    );
                }
            }
            if let Some(template) = submenu(moves, "Шаблон следования") {
                if !plan.leaders.is_empty() && !plan.regroup {
                    self.add(
                        template,
                        "Сохранить текущий…",
                        false,
                        id,
                        h,
                        Order::SaveRoute(plan.clone()),
                    );
                }
                if !plan.assigned() && movement {
                    self.add(template, "Применить…", false, id, h, Order::RestoreRoute);
                }
                self.add(template, "Удалить…", false, id, h, Order::ForgetRoute);
            }
        }
        if plan.assigned() && guest.is_none() {
            self.add(moves, "Снять назначение движения", false, id, h, stop());
        }
        if let Some([x, y, z]) = plan.station {
            note(
                moves,
                &format!("Позиция [{x}, {y}, {z}] · радиус {STATION_RADIUS}"),
            );
            return;
        }
        if let Some([dx, dy]) = plan.offset {
            note(
                moves,
                &format!("Смещение места [{dx}, {dy}] · радиус {SLOT_RADIUS}"),
            );
            return;
        }
        if !movement {
            note(moves, "Нет подтверждённой позиции или остановки");
            return;
        }
        if guest.is_none() {
            for reserve in [false, true] {
                let mut next = plan.clone();
                next.reserve = reserve;
                let label = if reserve {
                    "По приоритету добавления"
                } else {
                    "Совместно"
                };
                self.add(moves, label, plan.reserve == reserve, id, h, change(next));
            }
            if plan.reserve {
                for (title, loss) in [
                    ("Ожидать ведущего", true),
                    ("Возврат к приоритетному", false),
                ] {
                    if let Some(delays) = submenu(moves, title) {
                        for seconds in [0, 1, 2, 5, 10] {
                            let mut next = plan.clone();
                            let selected = if loss {
                                next.loss_seconds = seconds;
                                plan.loss_seconds == seconds
                            } else {
                                next.recovery_seconds = Some(seconds);
                                plan.recovery_seconds.unwrap_or(DEFAULT_RECOVERY) == seconds
                            };
                            self.add(
                                delays,
                                &format!("{seconds} с"),
                                selected,
                                id,
                                h,
                                change(next),
                            );
                        }
                    }
                }
            }
            if let Some(distance) = submenu(moves, "Радиус") {
                for radius in [80, 120, 180, 250, 400, 600] {
                    let mut next = plan.clone();
                    next.radius = radius;
                    self.add(
                        distance,
                        &radius.to_string(),
                        plan.radius() == radius,
                        id,
                        h,
                        change(next),
                    );
                }
            }
            for actor in &plan.leaders {
                let mut next = plan.clone();
                next.leaders.retain(|a| a != actor);
                next.ranges.remove(&actor.id);
                let label = names
                    .get(&actor.id)
                    .cloned()
                    .unwrap_or_else(|| format!("#{}", actor.id));
                if let Some(person) = submenu(moves, &label) {
                    self.add(person, "Снять", false, id, h, change(next));
                    for range in [
                        None,
                        Some((0, 80)),
                        Some((60, 180)),
                        Some((120, 250)),
                        Some((200, 400)),
                        Some((300, 600)),
                    ] {
                        let mut updated = plan.clone();
                        let label = if let Some((min, max)) = range {
                            updated.ranges.insert(actor.id, (min, max));
                            format!("{min}–{max}")
                        } else {
                            updated.ranges.remove(&actor.id);
                            "Общий радиус".to_string()
                        };
                        self.add(
                            person,
                            &label,
                            plan.ranges.get(&actor.id).copied() == range,
                            id,
                            h,
                            change(updated),
                        );
                    }
                }
            }
        }
        for (actor, name) in players {
            if !plan.leaders.contains(&actor) {
                let mut next = plan.clone();
                next.leaders.retain(|a| a.id != actor.id);
                next.ranges.remove(&actor.id);
                next.leaders.push(actor);
                next.regroup = false;
                self.add(
                    moves,
                    &format!("Следовать · {name}"),
                    false,
                    id,
                    h,
                    change(next),
                );
            }
        }
    }

    pub(super) fn execute(
        self,
        window: HWND,
        command: i32,
        panel: &Panel<'_>,
    ) -> Result<(), String> {
        let Some((id, before, order)) = self
            .0
            .into_iter()
            .nth((command as usize).wrapping_sub(FIRST))
        else {
            return Ok(());
        };
        let now = Instant::now();
        let lookup = |id: i64, old: &Heartbeat| {
            let entry = panel.registry.0.get(&id)?;
            let h = entry.snapshot(now).1?;
            (same_roster(old, &h) && h.dead == old.dead).then_some(entry)
        };
        let changed = "ERR-IG-022: состояние изменилось. Откройте меню заново.";
        if let Order::Readiness(members) = &order {
            let report = panel.registry.readiness(members, now)?;
            message(window, &report, MB_ICONINFORMATION);
            return Ok(());
        }
        if let Order::Assign(members, task, assignment) = &order {
            let accepted = panel
                .registry
                .request_assignment(members, *task, *assignment, now);
            panel.log.record(format_args!(
                "event=team_assignment profile_id={} source={:?} target={} accepted={accepted}",
                assignment.executor, assignment.source, assignment.target.id
            ))?;
            if !accepted {
                return Err(changed.into());
            }
            return Ok(());
        }
        if let Order::StopFollowing(followers) = &order {
            let names = followers
                .iter()
                .map(|(profile, _, _)| panel.registry.0[profile].profile.character.as_str())
                .collect::<Vec<_>>();
            if message(window, &format!("Снять все назначения движения у этих ботов, включая ведущих из других групп?\n{}", names.join(", ")), MB_YESNO | MB_DEFBUTTON2) != IDYES {
                return Ok(());
            }
            let now = Instant::now();
            let mut skipped = 0;
            for (profile, sample, plan) in followers {
                let accepted = panel.registry.stop_following(*profile, sample, plan, now);
                skipped += usize::from(!accepted);
                panel.log.record(format_args!(
                    "event=group_follow_stop profile_id={profile} accepted={accepted}"
                ))?;
            }
            if skipped > 0 {
                return Err(format!(
                    "ERR-IG-022: изменились сессии или назначения. Пропущено ботов: {skipped}."
                ));
            }
            return Ok(());
        }
        if let Order::Pause(members, pause) = order {
            let names = members
                .iter()
                .map(|(id, _)| panel.registry.0[id].profile.character.as_str())
                .collect::<Vec<_>>();
            let title = if pause {
                "Поставить на паузу"
            } else {
                "Продолжить"
            };
            if message(
                window,
                &format!("{title}?\n{}", names.join(", ")),
                MB_YESNO | MB_DEFBUTTON2,
            ) != IDYES
            {
                return Ok(());
            }
            let now = Instant::now();
            let mut skipped = 0;
            for (profile, sample) in members {
                let accepted = panel
                    .registry
                    .0
                    .get(&profile)
                    .filter(|entry| {
                        entry
                            .snapshot(now)
                            .1
                            .is_some_and(|h| same_roster(&sample, &h))
                    })
                    .is_some_and(|entry| {
                        entry.watch.paused.store(pause, Ordering::Release);
                        true
                    });
                skipped += usize::from(!accepted);
                panel.log.record(format_args!(
                    "event=group_pause profile_id={profile} pause={pause} accepted={accepted}"
                ))?;
            }
            if skipped > 0 {
                return Err(format!(
                    "ERR-IG-022: пропущено сессий после изменения состава: {skipped}."
                ));
            }
            return Ok(());
        }
        let entry = lookup(id, &before).ok_or(changed)?;
        let watch = &entry.watch;
        let kind = match order {
            Order::Hold(stations) => {
                let list = stations
                    .iter()
                    .map(|(profile, _, point)| {
                        format!(
                            "{} · {point:?}",
                            panel.registry.0[profile].profile.character
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let prompt = format!("Удерживать позиции в радиусе {STATION_RADIUS}? После смещения каждый бот вернётся к своей точке.\n{list}");
                if message(window, &prompt, MB_YESNO | MB_DEFBUTTON2) != IDYES {
                    return Ok(());
                }
                let accepted = panel.registry.hold_positions(&stations, Instant::now());
                for (profile, _, _) in stations {
                    panel.log.record(format_args!(
                        "event=team_hold profile_id={profile} accepted={accepted}"
                    ))?;
                }
                if !accepted {
                    return Err(changed.into());
                }
                "hold"
            }
            Order::Regroup(members, mode) => {
                let names = members
                    .iter()
                    .map(|(id, _, _)| panel.registry.0[id].profile.character.as_str())
                    .collect::<Vec<_>>();
                let anchor = &entry.profile.character;
                let once = mode == March::Gather;
                let action = match mode {
                    March::Gather => format!("Собраться у {anchor} в радиусе {DEFAULT_RADIUS}?"),
                    March::Follow => format!("Следовать за {anchor} до отмены?"),
                    March::Ring => {
                        format!("Удерживать места вокруг {anchor} на расстоянии {RING_RADIUS}?")
                    }
                    March::Line => {
                        format!("Выстроиться по оси X с шагом {LINE_STEP} вокруг {anchor}?")
                    }
                };
                let prompt = format!("{action}\n{}", names.join(", "));
                if message(window, &prompt, MB_YESNO | MB_DEFBUTTON2) != IDYES {
                    return Ok(());
                }
                if once {
                    panel
                        .registry
                        .regroup(id, &before, &members, Instant::now())?;
                } else {
                    panel
                        .registry
                        .assign_followers(id, &before, &members, Instant::now(), mode)?;
                }
                for (member, _, _) in members {
                    panel.log.record(format_args!(
                        "event=group_regroup profile_id={member} anchor={id} once={once} mode={mode:?}"
                    ))?;
                }
                "regroup"
            }
            Order::Refresh => {
                watch.refresh_party.store(true, Ordering::Release);
                "refresh"
            }
            Order::Pause(..)
            | Order::Readiness(..)
            | Order::Assign(..)
            | Order::StopFollowing(..) => unreachable!(),
            Order::Role(role) => {
                let roles = super::super::role_launch::toggle(&panel.store, &entry.profile, role)?;
                watch.team.lock().unwrap().roles = roles;
                "role"
            }
            Order::SaveRoute(_) | Order::RestoreRoute | Order::ForgetRoute => {
                let saved = panel.store.route(&entry.profile)?;
                let (title, route) = match &order {
                    Order::SaveRoute(plan) => (
                        "Сохранить вместо прежнего шаблона",
                        following::save(&panel.registry, id, &before, plan, now)?,
                    ),
                    Order::RestoreRoute => (
                        "Начать следование",
                        saved.ok_or("ERR-IG-022: нет сохранённого шаблона.")?,
                    ),
                    _ => (
                        "Удалить шаблон",
                        saved.ok_or("ERR-IG-022: нет сохранённого шаблона.")?,
                    ),
                };
                let mut lines = Vec::new();
                for link in &route.links {
                    let profile = panel
                        .profiles
                        .iter()
                        .find(|p| p.id == link.leader)
                        .ok_or(changed)?;
                    let (min, max) = link.range.unwrap_or((0, route.radius));
                    lines.push(format!("{} · {min}–{max}", profile.character));
                }
                let mode = if let Some([dx, dy]) = route.offset {
                    lines.clear();
                    let profile = panel
                        .profiles
                        .iter()
                        .find(|p| p.id == route.links[0].leader)
                        .ok_or(changed)?;
                    format!(
                        "Место относительно {} · [{dx}, {dy}] ± {SLOT_RADIUS}",
                        profile.character
                    )
                } else if route.reserve {
                    format!(
                        "По приоритету · ожидание {} с, возврат {} с",
                        route.loss_seconds,
                        route.recovery_seconds.unwrap_or(DEFAULT_RECOVERY)
                    )
                } else {
                    "Совместно".into()
                };
                let prompt = format!(
                    "{title} для {}?\n{mode}\n{}",
                    entry.profile.character,
                    lines.join("\n")
                );
                if message(window, &prompt, MB_YESNO | MB_DEFBUTTON2) != IDYES {
                    return Ok(());
                }
                let now = Instant::now();
                let current = entry
                    .snapshot(now)
                    .1
                    .filter(|h| !h.dead && same_roster(&before, h))
                    .ok_or(changed)?;
                match order {
                    Order::SaveRoute(plan) => {
                        let unchanged = watch.team.lock().unwrap().formation == plan;
                        if !unchanged
                            || following::save(&panel.registry, id, &current, &plan, now)? != route
                        {
                            return Err(changed.into());
                        }
                        panel.store.save_route(&entry.profile, Some(&route))?;
                        "route_saved"
                    }
                    Order::RestoreRoute => {
                        let plan = following::restore(&panel.registry, id, &current, &route, now)?;
                        let mut team = watch.team.lock().unwrap();
                        if team.active()
                            || !team.movement
                            || !watch.can_act()
                            || team.generation != Some(current.generation)
                            || plan
                                .leaders
                                .iter()
                                .any(|a| team.visible.get(&a.id) != Some(a))
                        {
                            return Err(changed.into());
                        }
                        team.formation = plan;
                        "route_restored"
                    }
                    _ => {
                        panel.store.save_route(&entry.profile, None)?;
                        "route_removed"
                    }
                }
            }
            Order::Move(update) => {
                let (shown, plan) = *update;
                if panel
                    .registry
                    .cyclic(&entry.profile.world, before.own, &plan)
                {
                    return Err("ERR-IG-022: назначение создаёт цикл следования.".into());
                }
                if !watch.change_formation(before.generation, &shown, plan) {
                    return Err(changed.into());
                }
                "formation"
            }
            Order::Select(actor, peer, resource) => {
                let source = if let Some((other, old)) = peer {
                    let other = lookup(other, &old).ok_or(changed)?;
                    Some((Arc::downgrade(&other.watch), old))
                } else {
                    None
                };
                if !watch.select_once(Selection {
                    actor,
                    source,
                    resource,
                    requested: now,
                    before,
                }) {
                    return Err(changed.into());
                }
                "select"
            }
        };
        panel
            .log
            .record(format_args!("event=team_order profile_id={id} kind={kind}"))
    }
}
