//! Окно группы хранит черновик отдельно от живых сессий главной панели.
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
const ORGANIZER: i32 = 330;
const CANDIDATE: i32 = 331;
const LINK: i32 = 332;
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
const STATUS: i32 = 344;
const SAVE: i32 = 350;
const FOLLOW: i32 = 351;
const RELEASE: i32 = 352;
const AUTO_INVITE: i32 = 353;
const ALLOWED: i32 = 354;
const ACCEPT_HINT: i32 = 355;

impl Panel<'_> {
    pub(super) fn refresh_assembly(&mut self) -> Result<(), String> {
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
    candidates: Vec<i64>,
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
        candidates: Vec::new(),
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
        add(window, ORGANIZER, "Без назначения");
        send(window, ALLOWED, EM_SETLIMITTEXT, 4095, 0);
        for p in &self.profiles {
            add(window, ORGANIZER, &p.character);
        }
        self.roster(window);
        self.load(window);
    }

    fn roster(&self, window: HWND) {
        let top = send(window, MEMBERS, LB_GETTOPINDEX, 0, 0);
        send(window, MEMBERS, LB_RESETCONTENT, 0, 0);
        for (profile, settings) in self.profiles.iter().zip(&self.saved) {
            let owner = match settings.organizer {
                None => "—",
                Some(id) if id == profile.id => "Сам",
                Some(id) => self.name(id),
            };
            let owner = if settings.auto_invite {
                format!("+ {owner}")
            } else {
                owner.to_owned()
            };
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
        let organizer = self
            .profiles
            .iter()
            .position(|p| Some(p.id) == saved.organizer)
            .map_or(0, |i| i + 1);
        choose(window, ORGANIZER, organizer);
        send(
            window,
            AUTO_INVITE,
            BM_SETCHECK,
            usize::from(saved.auto_invite),
            0,
        );
        set(window, ALLOWED, &saved.allowed.join(", "));
        send(window, CANDIDATE, CB_RESETCONTENT, 0, 0);
        self.candidates.clear();
        for other in &self.profiles {
            if other.account != profile.account && other.world == profile.world {
                add(window, CANDIDATE, &other.character);
                self.candidates.push(other.id);
            }
        }
        choose(window, CANDIDATE, 0);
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
        let organizer = selected(window, ORGANIZER)
            .checked_sub(1)
            .and_then(|i| self.profiles.get(i))
            .filter(|p| p.id != self.profiles[self.index].id);
        enable(window, AUTO_INVITE, organizer.is_some());
        if organizer.is_none() {
            send(window, AUTO_INVITE, BM_SETCHECK, 0, 0);
        }
        let hint = match allowed_names(&get(window, ALLOWED)) {
            Err(_) => "Проверьте имена. Разделитель — запятая.",
            Ok(allowed) => {
                let draft = Settings {
                    allowed,
                    ..Settings::default()
                };
                if draft.allowed.is_empty() {
                    "Список пуст. Приём вручную."
                } else if organizer.is_some_and(|p| !draft.permits(&p.character)) {
                    "Лидер вне списка. От него — вручную."
                } else {
                    "Автоприём только от игроков из списка."
                }
            }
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
        enable(window, LINK, normal && !self.candidates.is_empty());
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
        let mut assigned = false;
        let mut capture = false;
        let mut ready = false;
        if let (Some(entry), Some(h)) = (attempt, sample) {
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
                    leader, members, ..
                } => {
                    let name = if *leader == 0 {
                        "неизвестен".into()
                    } else {
                        member_name(*leader)
                    };
                    format!("Лидер · {name}  /  В группе · {}", members.len())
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
        if let Some(organizer) = saved.organizer {
            let invited = self
                .profiles
                .iter()
                .zip(&self.saved)
                .filter(|(p, s)| p.id != organizer && s.organizer == Some(organizer))
                .map(|(p, _)| p.character.as_str())
                .collect::<Vec<_>>();
            let source = panel
                .registry
                .0
                .get(&organizer)
                .and_then(|a| a.snapshot(now).1);
            if saved.auto_invite {
                if let Some(reason) =
                    panel
                        .assembly
                        .wait_reason(&panel.registry, organizer, id, now)
                {
                    lines.push(format!("Автосбор · {reason}"));
                }
            }
            lines.push(party_setup::assembly_status(
                self.name(organizer),
                &invited,
                source.as_ref().map(|h| &h.party),
            ));
            if !invited.is_empty() {
                lines.push(format!("План · {}", invited.join(", ")));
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
        let mut settings = Settings {
            roles,
            auto_invite: send(window, AUTO_INVITE, BM_GETCHECK, 0, 0) == 1,
            allowed: allowed_names(&get(window, ALLOWED))?,
            organizer: match selected(window, ORGANIZER) {
                0 => None,
                n => Some(
                    self.profiles
                        .get(n - 1)
                        .ok_or("ERR-IG-024: выберите организатора.")?
                        .id,
                ),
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
                entry
                    .watch
                    .invite_policy
                    .lock()
                    .unwrap()
                    .allowed
                    .clone_from(&settings.allowed);
                entry.watch.team.lock().unwrap().roles = profile_roles(&settings.roles);
            }
            panel.refresh_assembly()?;
            self.saved = self
                .profiles
                .iter()
                .map(|p| panel.store.party_settings(p))
                .collect::<Result<Vec<_>, _>>()?;
            panel.log.record(format_args!(
                "event=party_settings_saved profile_id={} leaders={} organizer={:?} auto_invite={} allow_count={}",
                profile.id,
                settings.route.as_ref().map_or(0, |r| r.links.len()),
                settings.organizer, settings.auto_invite, settings.allowed.len()
            ))?;
        }
        self.roster(window);
        self.load(window);
        set(window, STATUS, "Настройки сохранены");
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
                set(window, STATUS, "Из игры · сохраните изменения");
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
                set(window, STATUS, "");
                return Ok(());
            }
            (SAVE, 0) => return self.save(window),
            (CAPTURE | FOLLOW | RELEASE, 0) => {
                self.movement(window, id)?;
                self.refresh(window);
                return Ok(());
            }
            (LEADERS, LBN_SELCHANGE) => {
                self.controls(window);
                return Ok(());
            }
            (LINK, 0) => {
                let leader = *self
                    .candidates
                    .get(selected(window, CANDIDATE))
                    .ok_or("ERR-IG-022: выберите ведущего.")?;
                party_setup::add_leader(&mut self.route, self.profiles[self.index].id, leader)?;
                self.show_links(window, self.route.links.len() - 1);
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
            (ORGANIZER | RADIUS | MODE | LOSS | RECOVERY, CBN_SELCHANGE)
            | (310..=321 | AUTO_INVITE, 0)
            | (ALLOWED, EN_CHANGE) => {}
            _ => return Ok(()),
        }
        self.dirty = true;
        self.controls(window);
        self.refresh(window);
        set(window, STATUS, "Есть изменения");
        Ok(())
    }
}
