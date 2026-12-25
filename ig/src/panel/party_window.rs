//! Окно группы хранит черновик отдельно от живых сессий главной панели.
use super::super::people::{owner, Choice, Picker, Purpose};
use super::super::{following, party_setup};
use super::orders::{Order, Orders};
use super::*;
use crate::profiles::party::{allowed_names, Settings};
use crate::profiles::routes::Route;
use crate::sessions::movement::DEFAULT_RECOVERY;
use crate::sessions::Party;
use windows_sys::Win32::UI::Controls::EM_SETLIMITTEXT;

const MEMBERS: i32 = 300;
const LIVE: i32 = 301;
const ROLE_BOX: i32 = 302;
const ROLE: i32 = 310;
const _: () = assert!(ROLES.len() == 12);
const INVITED: i32 = 330;
const PICK_ALLOWED: i32 = 359;
const PICK_INVITED: i32 = 360;
const LEADER_HINT: i32 = 361;
const CANDIDATE: i32 = 331;
const UP: i32 = 333;
const DOWN: i32 = 334;
const UNLINK: i32 = 335;
const CAPTURE: i32 = 336;
const LEADERS: i32 = 337;
const RANGE: i32 = 338;
const RADIUS: i32 = 339;
const MODE: i32 = 340;
const LOSS: i32 = 341;
const RECOVERY: i32 = 342;
const HINT: i32 = 343;
const SAVE: i32 = 350;
const FOLLOW: i32 = 351;
const RELEASE: i32 = 352;
const LEADER: i32 = 353;
const ALLOWED: i32 = 354;
const ACCEPT_HINT: i32 = 355;
const ACTOR_MENU: i32 = 356;
const GROUP_MENU: i32 = 357;
const LAUNCH_MENU: i32 = 358;

impl Panel<'_> {
    fn party_commands(&mut self, window: HWND, button: i32, id: i64) -> Result<(), String> {
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(GetDlgItem(window, button), &mut rect) } == 0 {
            return Err("ERR-IG-024: кнопка действий недоступна.".into());
        }
        let point = POINT {
            x: rect.left,
            y: rect.bottom,
        };
        let new_menu = || {
            let menu = unsafe { CreatePopupMenu() };
            if menu.is_null() {
                Err("ERR-IG-024: не удалось открыть меню.".to_owned())
            } else {
                Ok(menu)
            }
        };
        if button == LAUNCH_MENU {
            let menu = new_menu()?;
            for (index, (_, label)) in ROLES.iter().enumerate() {
                unsafe {
                    AppendMenuW(
                        menu,
                        MF_STRING,
                        ROLE_FIRST as usize + index,
                        wide(label).as_ptr(),
                    )
                };
            }
            let command = unsafe { popup_command(window, menu, point) };
            if let Some(&(role, label)) = ROLES.get((command - ROLE_FIRST) as usize) {
                self.launch_role(window, role, label)?;
            }
            return Ok(());
        }

        // Разворачиваем состав независимо от свёрнутых секций и выбора главного окна.
        let now = Instant::now();
        let mut view = View::default();
        view.refresh(&self.profiles, &self.registry, now);
        let changed = "ERR-IG-022: сессия или состав изменились. Откройте меню заново.";
        let row = view
            .rows
            .iter()
            .find(|row| row.id == Some(id))
            .ok_or(changed)?;
        let entry = self.registry.0.get(&id).ok_or(changed)?;
        let before = entry.snapshot(now).1.ok_or(changed)?;
        if super::super::group(&entry.profile.world, State::Online, Some(&before)) != row.group
            || (button == GROUP_MENU && !matches!(row.group, Group::Active(..)))
        {
            return Err(changed.into());
        }
        let nearby = {
            let team = entry.watch.team.lock().unwrap();
            if team.generation == Some(before.generation) {
                team.nearby.clone()
            } else {
                Default::default()
            }
        };
        let distances = Distances(nearby.iter().map(|p| (p.id, p.distance)).collect());
        let mut orders = Orders::default();
        let menu = new_menu()?;
        let mut choices = Vec::new();
        let command = unsafe {
            if button == GROUP_MENU {
                orders.group(menu, &view, &self.registry, &row.group, &distances);
            } else {
                orders.actor(menu, &self.registry, id, &before, row.leader, &distances);
                if entry.watch.can_act() && !entry.watch.context_busy() {
                    choices = row.menu_actions(&before, true);
                    choices.sort_by_key(|action| match action {
                        GameAction::Transfer(target, _) => (1, distances.rank(*target)),
                        GameAction::Expel(target, _) => (2, distances.rank(*target)),
                        _ => (0, 0),
                    });
                    append_game_actions(menu, &choices, &distances);
                }
            }
            if GetMenuItemCount(menu) == 0 {
                AppendMenuW(menu, MF_GRAYED, 0, wide("Нет доступных действий").as_ptr());
            }
            popup_command(window, menu, point)
        };
        if let Some(action) = choices.into_iter().nth((command - GAME_FIRST) as usize) {
            return self.dispatch_game(id, before, action);
        }
        if (200..GAME_FIRST).contains(&command) {
            orders.execute(window, command, self)?;
        }
        Ok(())
    }

    pub(super) fn refresh_assembly(&mut self) -> Result<(), String> {
        // При добавлении и удалении профиля обновляем доверие уже работающих ботов.
        let mut failure = None;
        for profile in &self.profiles {
            if let Some(entry) = self.registry.0.get(&profile.id) {
                let allowed = self.store.allowed_senders(profile).unwrap_or_else(|error| {
                    failure = Some(error);
                    Vec::new()
                });
                entry.watch.invite_policy.lock().unwrap().allowed = allowed;
            }
        }
        if let Some(error) = failure {
            self.assembly.configure(Vec::new());
            return Err(error);
        }
        let rules = self.store.auto_invites();
        if rules.is_err() {
            self.assembly.configure(Vec::new());
        }
        self.assembly.configure(rules?);
        Ok(())
    }
}

struct Screen<'a, 'b> {
    parent: &'a RefCell<Panel<'b>>,
    profiles: Vec<Profile>,
    saved: Vec<Settings>,
    index: usize,
    invitees: Vec<i64>,
    route: Route,
    dirty: bool,
    live: String,
}

pub(super) fn open(window: HWND, parent: &RefCell<Panel<'_>>) -> Result<(), String> {
    let (profiles, index, saved) = {
        let panel = parent.borrow();
        let profiles = panel.profiles.clone();
        if profiles.is_empty() {
            return Ok(());
        }
        let index = profiles
            .iter()
            .position(|p| Some(p.id) == panel.view.selected)
            .unwrap_or(0);
        let saved = profiles
            .iter()
            .map(|p| panel.store.party_settings(p))
            .collect::<Result<Vec<_>, _>>()?;
        panel.log.record("event=party_screen_open")?;
        (profiles, index, saved)
    };
    let screen = RefCell::new(Screen {
        parent,
        profiles,
        index,
        saved,
        invitees: Vec::new(),
        route: party_setup::blank_route(),
        dirty: false,
        live: String::new(),
    });
    dialog(108, window, procedure, &screen)?;
    Ok(())
}

unsafe extern "system" fn procedure(window: HWND, msg: u32, w: WPARAM, l: LPARAM) -> isize {
    if let Some(brush) = palette(msg, w, l) {
        return brush;
    }
    if msg == WM_DRAWITEM && w == MEMBERS as usize {
        draw_member(window, &*(l as *const DRAWITEMSTRUCT));
        return 1;
    }
    if msg == WM_INITDIALOG {
        SetWindowLongPtrW(window, GWLP_USERDATA, l);
    }
    let ptr = GetWindowLongPtrW(window, GWLP_USERDATA) as *const RefCell<Screen<'_, '_>>;
    if ptr.is_null() {
        return 0;
    }
    let Ok(mut screen) = (*ptr).try_borrow_mut() else {
        return 0;
    };
    let result = match msg {
        WM_INITDIALOG => {
            screen.init(window);
            if SetTimer(window, 1, 500, None) == 0 {
                Err("ERR-IG-024: таймер группы недоступен.".to_string())
            } else {
                Ok(())
            }
        }
        WM_TIMER => {
            screen.refresh(window);
            Ok(())
        }
        WM_CLOSE => screen.command(window, IDCANCEL, 0),
        WM_COMMAND => screen.command(window, (w & 0xffff) as i32, (w >> 16) as u32),
        _ => return 0,
    };
    if let Err(error) = result {
        if let Ok(panel) = screen.parent.try_borrow() {
            let _ = panel
                .log
                .record(format_args!("event=party_screen_error error={error:?}"));
        }
        message(window, &error, MB_ICONERROR);
        if msg == WM_INITDIALOG {
            EndDialog(window, 0);
        }
    }
    1
}

// Рисуем по строке самого списка. Windows может запросить перерисовку во время смены профиля.
unsafe fn draw_member(window: HWND, item: &DRAWITEMSTRUCT) {
    let Some(text) = list_text(item) else {
        return;
    };
    let dc = item.hDC;
    let saved = SaveDC(dc);
    let background = if item.itemState & ODS_SELECTED != 0 {
        MINT
    } else {
        FIELD
    };
    SetDCBrushColor(dc, background);
    FillRect(dc, &item.rcItem, GetStockObject(DC_BRUSH));
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, INK);
    let widths = [(2, 52), (54, 100), (102, 147), (149, 207)];
    for (column, (left, right)) in text.split(|c| *c == b'\t' as u16).zip(widths) {
        let mut cell = RECT {
            left,
            right,
            ..Default::default()
        };
        MapDialogRect(window, &mut cell);
        cell.top = item.rcItem.top;
        cell.bottom = item.rcItem.bottom;
        cell.right = cell.right.min(item.rcItem.right - 2);
        DrawTextW(
            dc,
            column.as_ptr(),
            column.len() as i32,
            &mut cell,
            DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
    }
    RestoreDC(dc, saved);
}

fn add(window: HWND, id: i32, text: &str) {
    let kind = if matches!(id, MEMBERS | LEADERS) {
        LB_ADDSTRING
    } else {
        CB_ADDSTRING
    };
    send(window, id, kind, 0, wide(text).as_ptr() as isize);
}

fn choose(window: HWND, id: i32, index: usize) {
    let kind = if matches!(id, MEMBERS | LEADERS) {
        LB_SETCURSEL
    } else {
        CB_SETCURSEL
    };
    send(window, id, kind, index, 0);
}

fn selected(window: HWND, id: i32) -> usize {
    let kind = if matches!(id, MEMBERS | LEADERS) {
        LB_GETCURSEL
    } else {
        CB_GETCURSEL
    };
    send(window, id, kind, 0, 0) as usize
}

fn select_value<T: PartialEq>(window: HWND, id: i32, choices: &[T], value: T) {
    choose(
        window,
        id,
        choices
            .iter()
            .position(|v| *v == value)
            .unwrap_or(usize::MAX),
    );
}

// Список принадлежит открытому меню. Изменение снимка не переназначает индекс другому имени.
fn pick_name(window: HWND, button: i32, choices: &[Choice]) -> Result<Option<&Choice>, String> {
    let error = "ERR-IG-024: не удалось открыть список имён.";
    let mut rect = RECT::default();
    unsafe {
        if GetWindowRect(GetDlgItem(window, button), &mut rect) == 0 {
            return Err(error.into());
        }
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return Err(error.into());
        }
        let mut page = menu;
        for (i, row) in choices.iter().enumerate() {
            if i > 0 && i % 18 == 0 {
                let Some(next) = super::orders::submenu(page, "Ещё…") else {
                    DestroyMenu(menu);
                    return Err(error.into());
                };
                page = next;
            }
            if i == 0 || row.distance.is_none() && choices[i - 1].distance.is_some() {
                let heading = if row.distance.is_some() {
                    "Рядом · расстояние"
                } else {
                    "Сохранённые имена"
                };
                AppendMenuW(page, MF_GRAYED, 0, wide(heading).as_ptr());
            }
            let flags = if row.blocked.is_some() {
                MF_GRAYED
            } else if row.selected {
                MF_CHECKED
            } else {
                MF_STRING
            };
            if AppendMenuW(
                page,
                flags,
                i + 1,
                wide(&row.label().replace('&', "&&")).as_ptr(),
            ) == 0
            {
                DestroyMenu(menu);
                return Err(error.into());
            }
        }
        if choices.is_empty() {
            AppendMenuW(menu, MF_GRAYED, 0, wide("Нет доступных имён").as_ptr());
        }
        let command = popup_command(
            window,
            menu,
            POINT {
                x: rect.left,
                y: rect.bottom,
            },
        );
        Ok(choices
            .get((command - 1) as usize)
            .filter(|row| row.blocked.is_none()))
    }
}

fn range_label(range: Option<(u32, u32)>) -> String {
    range
        .map(|(a, b)| format!("{a}–{b}"))
        .unwrap_or_else(|| "Общий".into())
}

impl Screen<'_, '_> {
    fn name(&self, id: i64) -> &str {
        self.profiles
            .iter()
            .find(|p| p.id == id)
            .map_or("?", |p| p.character.as_str())
    }

    fn init(&mut self, window: HWND) {
        let mut row = RECT {
            bottom: 12,
            ..Default::default()
        };
        unsafe {
            MapDialogRect(window, &mut row);
        }
        send(window, MEMBERS, LB_SETITEMHEIGHT, 0, row.bottom as isize);
        for (i, (_, label)) in ROLES.iter().enumerate() {
            set(window, ROLE + i as i32, label);
        }
        for mode in ["Совместно", "По приоритету"] {
            add(window, MODE, mode);
        }
        for n in following::RADII {
            add(window, RADIUS, &n.to_string());
        }
        for n in following::DELAYS {
            for id in [LOSS, RECOVERY] {
                add(window, id, &format!("{n} с"));
            }
        }
        for range in following::RANGES {
            add(window, RANGE, &range_label(range));
        }
        send(window, ALLOWED, EM_SETLIMITTEXT, 4095, 0);
        self.roster(window);
        self.load(window);
    }

    fn roster(&self, window: HWND) {
        let top = send(window, MEMBERS, LB_GETTOPINDEX, 0, 0);
        send(window, MEMBERS, LB_RESETCONTENT, 0, 0);
        for (profile, settings) in self.profiles.iter().zip(&self.saved) {
            let owner = if settings.leader { "Да" } else { "—" };
            let leaders = settings
                .route
                .as_ref()
                .map(|route| {
                    route
                        .links
                        .iter()
                        .map(|link| self.name(link.leader))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_else(|| "—".into());
            let roles = profile_roles(&settings.roles);
            let labels = ROLES
                .iter()
                .filter(|(key, _)| roles.contains(key))
                .map(|(key, label)| match *key {
                    "assist" => "Ассист",
                    "mana" => "Мана",
                    "backup" => "Резерв",
                    _ => *label,
                })
                .collect::<Vec<_>>()
                .join(", ");
            let labels = if labels.is_empty() { "—" } else { &labels };
            add(
                window,
                MEMBERS,
                &format!("{}\t{labels}\t{owner}\t{leaders}", profile.character),
            );
        }
        send(window, MEMBERS, LB_SETTOPINDEX, top.max(0) as usize, 0);
        choose(window, MEMBERS, self.index);
    }

    fn load(&mut self, window: HWND) {
        let profile = &self.profiles[self.index];
        let saved = &self.saved[self.index];
        set(window, ROLE_BOX, &format!("Роли · {}", profile.character));
        let roles = profile_roles(&saved.roles);
        for (index, (key, _)) in ROLES.iter().enumerate() {
            send(
                window,
                ROLE + index as i32,
                BM_SETCHECK,
                usize::from(roles.contains(key)),
                0,
            );
        }
        send(window, LEADER, BM_SETCHECK, usize::from(saved.leader), 0);
        self.invitees.clone_from(&saved.invitees);
        set(window, ALLOWED, &saved.allowed.join(", "));
        self.route = saved.route.clone().unwrap_or_else(party_setup::blank_route);
        self.dirty = false;
        self.show_route(window);
        self.refresh(window);
    }

    fn show_route(&self, window: HWND) {
        choose(window, MODE, usize::from(self.route.reserve));
        select_value(window, RADIUS, &following::RADII, self.route.radius);
        select_value(window, LOSS, &following::DELAYS, self.route.loss_seconds);
        select_value(
            window,
            RECOVERY,
            &following::DELAYS,
            self.route.recovery_seconds.unwrap_or(DEFAULT_RECOVERY),
        );
        self.show_links(window, 0);
    }

    fn show_links(&self, window: HWND, index: usize) {
        send(window, LEADERS, LB_RESETCONTENT, 0, 0);
        for link in &self.route.links {
            add(
                window,
                LEADERS,
                &format!("{} · {}", self.name(link.leader), range_label(link.range)),
            );
        }
        choose(
            window,
            LEADERS,
            index.min(self.route.links.len().saturating_sub(1)),
        );
        self.controls(window);
    }

    fn controls(&self, window: HWND) {
        let profile = &self.profiles[self.index];
        let assigned =
            owner(&self.profiles, &self.saved, profile.id).filter(|leader| leader.id != profile.id);
        let leader = send(window, LEADER, BM_GETCHECK, 0, 0) == 1;
        enable(window, LEADER, assigned.is_none());
        enable(window, PICK_INVITED, leader);
        enable(window, INVITED, leader);
        let names = self
            .invitees
            .iter()
            .map(|&id| self.name(id))
            .collect::<Vec<_>>()
            .join(", ");
        set(window, INVITED, if leader { &names } else { "" });
        let reason = if let Some(other) = assigned {
            format!(
                "Занят в списке {}. Сначала снимите назначение.",
                other.character
            )
        } else if leader {
            format!(
                "Выбрано {} из 8 · повторный инвайт после выхода.",
                self.invitees.len()
            )
        } else {
            "Лидер собирает свою группу по списку.".to_string()
        };
        set(window, LEADER_HINT, &reason);
        let hint = match allowed_names(&get(window, ALLOWED)) {
            Err(_) => "Проверьте имена. Разделитель — запятая.",
            Ok(names) if names.is_empty() => "Список пуст. Приём вручную.",
            Ok(names)
                if assigned.is_some_and(|p| {
                    !names.iter().any(|n| n.eq_ignore_ascii_case(&p.character))
                }) =>
            {
                "Лидер исключён. Приём вручную."
            }
            Ok(_) => "Свои по умолчанию · снимите лишние отметки.",
        };
        set(window, ACCEPT_HINT, hint);
        let index = selected(window, LEADERS);
        let link = self.route.links.get(index);
        select_value(
            window,
            RANGE,
            &following::RANGES,
            link.and_then(|l| l.range),
        );
        let normal = self.route.offset.is_none();
        let reserve = selected(window, MODE) == 1;
        let has_links = !self.route.links.is_empty();
        enable(window, CANDIDATE, normal);
        enable(window, UNLINK, link.is_some());
        enable(window, UP, link.is_some() && index > 0);
        enable(
            window,
            DOWN,
            link.is_some() && index + 1 < self.route.links.len(),
        );
        enable(window, RANGE, normal && link.is_some());
        for id in [RADIUS, MODE] {
            enable(window, id, normal && has_links);
        }
        for id in [LOSS, RECOVERY] {
            enable(window, id, normal && reserve && has_links);
        }
        let hint = if let Some([x, y]) = self.route.offset {
            format!("Место в строю [{x}, {y}]. Для смены удалите связь.")
        } else if reserve {
            "Верхний ведущий — основной, остальные в резерве.".into()
        } else {
            "Совместно · держать дистанцию до всех ведущих.".into()
        };
        set(window, HINT, &hint);
        enable(window, SAVE, self.dirty);
    }

    fn refresh(&mut self, window: HWND) {
        let Ok(panel) = self.parent.try_borrow() else {
            return;
        };
        let now = Instant::now();
        let id = self.profiles[self.index].id;
        let saved = &self.saved[self.index];
        let attempt = panel.registry.0.get(&id);
        let (state, sample) = attempt.map_or((State::Idle, None), |entry| entry.snapshot(now));
        let mut lines = vec![state.label().to_string()];
        let in_party = sample
            .as_ref()
            .is_some_and(|h| matches!(h.party, Party::Active { .. }));
        enable(window, ACTOR_MENU, !self.dirty && sample.is_some());
        enable(window, GROUP_MENU, !self.dirty && in_party);
        enable(window, LAUNCH_MENU, !self.dirty);
        if self.dirty {
            lines.push("Есть изменения · сохраните настройки".into());
        }
        let mut assigned = false;
        let mut capture = false;
        let mut ready = false;
        if let (Some(entry), Some(h)) = (attempt, sample.as_ref()) {
            let watch = &entry.watch;
            let plan = watch.team.lock().unwrap().formation.clone();
            if !saved.allowed.is_empty() {
                lines.push(if watch.party_actions.load(Ordering::Acquire) {
                    "Автоприём · по сохранённому списку".into()
                } else {
                    "Приём вручную · нет поддержки IG".into()
                });
            }
            assigned = plan.assigned();
            capture = !plan.regroup && !plan.leaders.is_empty();
            ready = watch.can_act() && !h.dead && !watch.context_busy() && !assigned;
            if watch.paused.load(Ordering::Acquire) {
                lines.push("Пауза".into());
            }
            let member_name = |id: u32| {
                if let Party::Active { members, .. } = &h.party {
                    if let Some(person) = members.iter().find(|m| m.id == id && !m.name.is_empty())
                    {
                        return person.name.clone();
                    }
                }
                panel
                    .registry
                    .0
                    .values()
                    .find(|other| {
                        other.profile.world == entry.profile.world
                            && other.snapshot(now).1.is_some_and(|s| s.own == id)
                    })
                    .map_or_else(|| format!("#{id}"), |other| other.profile.character.clone())
            };
            lines.push(match &h.party {
                Party::Solo => "Вне группы".into(),
                Party::Active {
                    leader, members, distribution
                } => {
                    let name = if *leader == 0 {
                        "неизвестен".into()
                    } else {
                        member_name(*leader)
                    };
                    let loot = match distribution {
                        0 => "Нашедшему",
                        1 => "Случайно",
                        2 => "Случайно со спойлом",
                        3 => "По очереди",
                        4 => "По очереди со спойлом",
                        _ => "Неизвестный режим",
                    };
                    format!("Лидер · {name}  /  В группе · {}\r\nДобыча · {loot} ({distribution}) · только просмотр", members.len())
                }
                Party::Unknown | Party::InitialUnknown => "Состав неизвестен".into(),
            });
            lines.push(if plan.station.is_some() {
                "Удержание позиции".into()
            } else if assigned {
                let mode = if plan.regroup {
                    "Сбор"
                } else if plan.offset.is_some() {
                    "Строй"
                } else {
                    "Ведущие"
                };
                let names = plan
                    .leaders
                    .iter()
                    .map(|a| member_name(a.id))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("{mode} · {names}")
            } else {
                "Без назначения движения".into()
            });
        }
        if saved.leader {
            let invited = saved
                .invitees
                .iter()
                .map(|&id| self.name(id))
                .collect::<Vec<_>>();
            lines.push(party_setup::assembly_status(
                &self.profiles[self.index].character,
                &invited,
                sample.as_ref().map(|h| &h.party),
            ));
            for &member in &saved.invitees {
                if let Some(reason) = panel.assembly.wait_reason(&panel.registry, id, member, now) {
                    lines.push(format!("{} · {reason}", self.name(member)));
                }
            }
        }
        let text = lines.join("\r\n");
        if text != self.live {
            set(window, LIVE, &text);
            self.live = text;
        }
        enable(
            window,
            FOLLOW,
            !self.dirty && ready && saved.route.is_some(),
        );
        enable(window, RELEASE, assigned);
        enable(window, CAPTURE, capture);
    }

    fn save(&mut self, window: HWND) -> Result<(), String> {
        let profile = &self.profiles[self.index];
        let roles = ROLES
            .iter()
            .enumerate()
            .filter(|(i, _)| send(window, ROLE + *i as i32, BM_GETCHECK, 0, 0) == 1)
            .map(|(_, (key, _))| *key)
            .collect::<Vec<_>>()
            .join(" ");
        let leader = send(window, LEADER, BM_GETCHECK, 0, 0) == 1;
        let mut settings = Settings {
            roles,
            allowed: allowed_names(&get(window, ALLOWED))?,
            leader,
            invitees: if leader {
                self.invitees.clone()
            } else {
                Vec::new()
            },
            route: None,
        };
        party_setup::apply_choices(
            &mut settings,
            self.route.clone(),
            selected(window, RADIUS),
            selected(window, MODE) == 1,
            selected(window, LOSS),
            selected(window, RECOVERY),
        )?;
        {
            let mut panel = self.parent.borrow_mut();
            panel.store.save_party(profile, &settings)?;
            if let Some(entry) = panel.registry.0.get(&profile.id) {
                entry.watch.team.lock().unwrap().roles = profile_roles(&settings.roles);
            }
            panel.refresh_assembly()?;
            self.saved = self
                .profiles
                .iter()
                .map(|p| panel.store.party_settings(p))
                .collect::<Result<Vec<_>, _>>()?;
            panel.log.record(format_args!(
                "event=party_settings_saved profile_id={} leaders={} party_leader={} invitees={} allow_count={}",
                profile.id,
                settings.route.as_ref().map_or(0, |r| r.links.len()),
                settings.leader, settings.invitees.len(), settings.allowed.len()
            ))?;
        }
        self.roster(window);
        self.load(window);
        Ok(())
    }

    fn movement(&mut self, window: HWND, action: i32) -> Result<(), String> {
        let panel = self.parent.borrow();
        let id = self.profiles[self.index].id;
        let now = Instant::now();
        let missing = "ERR-IG-022: дождитесь подтверждения входа.";
        let entry = panel.registry.0.get(&id).ok_or(missing)?;
        let h = entry.snapshot(now).1.ok_or(missing)?;
        let current = entry.watch.team.lock().unwrap().formation.clone();
        let order = match action {
            CAPTURE => {
                self.route = following::save(&panel.registry, id, &h, &current, now)?;
                self.dirty = true;
                self.show_route(window);
                return Ok(());
            }
            RELEASE => Order::StopFollowing(vec![(id, h.clone(), current)]),
            _ => Order::RestoreRoute,
        };
        Orders::execute_one(window, &panel, id, h, order)
    }

    fn may_discard(&self, window: HWND) -> bool {
        !self.dirty
            || message(
                window,
                "Отменить несохранённые изменения этого профиля?",
                MB_YESNO | MB_DEFBUTTON2,
            ) == IDYES
    }

    fn pick(&mut self, window: HWND, purpose: Purpose) -> Result<bool, String> {
        let actor = &self.profiles[self.index];
        let nearby = {
            let panel = self.parent.borrow();
            panel
                .registry
                .0
                .get(&actor.id)
                .and_then(|entry| {
                    let sample = entry.snapshot(Instant::now()).1?;
                    let team = entry.watch.team.lock().unwrap();
                    (team.generation == Some(sample.generation)).then(|| team.nearby.clone())
                })
                .unwrap_or_default()
        };
        let mut allowed = if purpose == Purpose::Trust {
            allowed_names(&get(window, ALLOWED))?
        } else {
            Vec::new()
        };
        let anchors: Vec<_> = self.route.links.iter().map(|l| l.leader).collect();
        let picker = Picker {
            profiles: &self.profiles,
            saved: &self.saved,
            actor,
            chosen: if purpose == Purpose::Follow {
                &anchors
            } else {
                &self.invitees
            },
            allowed: &allowed,
        };
        let choices = picker.choices(purpose, &nearby);
        let button = match purpose {
            Purpose::Trust => PICK_ALLOWED,
            Purpose::Invite => PICK_INVITED,
            Purpose::Follow => CANDIDATE,
        };
        let Some(row) = pick_name(window, button, &choices)? else {
            return Ok(false);
        };
        match purpose {
            Purpose::Trust => {
                if row.selected {
                    allowed.retain(|n| !n.eq_ignore_ascii_case(&row.name));
                } else {
                    allowed.push(row.name.clone());
                }
                let names = allowed_names(&allowed.join(", "))?;
                set(window, ALLOWED, &names.join(", "));
            }
            Purpose::Invite => {
                if let Some(id) = row.profile {
                    if row.selected {
                        self.invitees.retain(|p| *p != id);
                    } else {
                        self.invitees.push(id);
                    }
                }
            }
            Purpose::Follow => {
                if let Some(id) = row.profile {
                    if let Some(i) = self.route.links.iter().position(|l| l.leader == id) {
                        self.show_links(window, i);
                        return Ok(false);
                    }
                    party_setup::add_leader(&mut self.route, actor.id, id)?;
                    self.show_links(window, self.route.links.len() - 1);
                }
            }
        }
        Ok(true)
    }

    fn command(&mut self, window: HWND, id: i32, event: u32) -> Result<(), String> {
        match (id, event) {
            (IDCANCEL, _) => {
                if self.may_discard(window) {
                    unsafe {
                        KillTimer(window, 1);
                        EndDialog(window, 1);
                    }
                }
                return Ok(());
            }
            (MEMBERS, LBN_SELCHANGE) => {
                let index = selected(window, MEMBERS);
                if index == self.index {
                    return Ok(());
                }
                if index >= self.profiles.len() || !self.may_discard(window) {
                    choose(window, MEMBERS, self.index);
                    return Ok(());
                }
                self.index = index;
                self.load(window);
                return Ok(());
            }
            (SAVE, 0) => return self.save(window),
            (ACTOR_MENU | GROUP_MENU | LAUNCH_MENU, 0) if !self.dirty => {
                let profile = self.profiles[self.index].id;
                let mut panel = self.parent.borrow_mut();
                panel.party_commands(window, id, profile)?;
                self.saved[self.index] = panel.store.party_settings(&self.profiles[self.index])?;
                drop(panel);
                self.roster(window);
                self.load(window);
                return Ok(());
            }
            (CAPTURE | FOLLOW | RELEASE, 0) => {
                self.movement(window, id)?;
                self.refresh(window);
                return Ok(());
            }
            (LEADERS, LBN_SELCHANGE) => {
                self.controls(window);
                return Ok(());
            }
            (PICK_ALLOWED | PICK_INVITED | CANDIDATE, 0) => {
                let purpose = match id {
                    PICK_ALLOWED => Purpose::Trust,
                    PICK_INVITED => Purpose::Invite,
                    _ => Purpose::Follow,
                };
                if !self.pick(window, purpose)? {
                    return Ok(());
                }
            }
            (UP | DOWN | UNLINK, 0) => {
                let i = selected(window, LEADERS);
                if i >= self.route.links.len() {
                    return Ok(());
                }
                let next = match id {
                    UP => i.saturating_sub(1),
                    DOWN => (i + 1).min(self.route.links.len() - 1),
                    _ => i,
                };
                if id == UNLINK {
                    self.route.links.remove(i);
                    self.route.offset = None;
                } else {
                    self.route.links.swap(i, next);
                }
                self.show_links(window, next);
            }
            (RANGE, CBN_SELCHANGE) => {
                let i = selected(window, LEADERS);
                if let Some(link) = self.route.links.get_mut(i) {
                    link.range = following::RANGES
                        .get(selected(window, RANGE))
                        .copied()
                        .flatten();
                    self.show_links(window, i);
                }
            }
            (RADIUS | MODE | LOSS | RECOVERY, CBN_SELCHANGE)
            | (310..=321 | LEADER, 0)
            | (ALLOWED, EN_CHANGE) => {}
            _ => return Ok(()),
        }
        self.dirty = true;
        self.controls(window);
        self.refresh(window);
        Ok(())
    }
}
