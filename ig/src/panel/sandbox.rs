//! Изолированный источник снимков панели. Здесь нет клиента, сети и хранилища паролей.
use super::desktop::{self, Command, Desktop, Workspace, TEAL};
use super::scenarios::ACTIONS;
use super::splitter::Splitter;
use super::{Profile, Registry, View};
use crate::profiles::Store;
use crate::run_log::{self, RunLog};
use crate::sessions::team::Nearby;
use crate::sessions::{Heartbeat, Member, Party, Vitals};
use eframe::egui::{self, Context, Ui};
use std::collections::{BTreeMap, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const EXAMPLES: [&str; 10] = [
    "Aster", "Beryl", "Cedar", "Dawn", "Ember", "Flint", "Iris", "Mira", "Orion", "Vega",
];

#[derive(Clone, Copy, PartialEq)]
enum Dialog {
    Profile,
    Delete,
    Settings,
    Scenarios,
    Actions,
}

#[derive(Clone, PartialEq)]
struct Actor {
    vitals: Vitals,
    party: bool,
    offline: bool,
}

impl Actor {
    fn new(index: usize) -> Self {
        Self {
            vitals: Vitals {
                cp: [760, 1000],
                hp: [4000 - (index as u32 % 7) * 365, 4000],
                mp: [1900 + (index as u32 % 4) * 300, 3000],
            },
            party: false,
            offline: false,
        }
    }
}

#[derive(Clone, Default, PartialEq)]
struct Scene {
    actors: BTreeMap<i64, Actor>,
    leader: Option<i64>,
    distribution: u32,
    guest: bool,
}

impl Scene {
    fn normalize(&mut self) {
        let participants = self
            .actors
            .iter()
            .filter(|(_, actor)| actor.party && !actor.offline)
            .map(|(&id, _)| id)
            .collect::<Vec<_>>();
        if !self.leader.is_some_and(|id| participants.contains(&id)) {
            self.leader = participants.first().copied();
        }
    }

    fn members(&self, profiles: &[Profile]) -> Vec<Member> {
        let mut members = profiles
            .iter()
            .filter_map(|p| {
                let actor = self.actors.get(&p.id)?;
                actor.party.then(|| Member {
                    id: p.id as u32,
                    name: p.character.clone(),
                    dead: Some(actor.vitals.hp[0] == 0),
                    vitals: actor.vitals,
                    level: 76,
                    class_id: Some(class(p.id)),
                })
            })
            .collect::<Vec<_>>();
        if self.guest && members.len() < 9 {
            members.push(Member {
                id: u32::MAX,
                name: "Lyra".into(),
                dead: Some(false),
                vitals: Actor::new(4).vitals,
                level: 74,
                class_id: Some(30),
            });
        }
        members
    }
}

fn class(id: i64) -> u32 {
    [90, 97, 105, 98, 94, 100, 107, 112, 115, 89][id as usize % 10]
}

struct Sandbox {
    store: Store,
    profiles: Vec<Profile>,
    view: View,
    registry: Registry,
    splitter: Splitter,
    scene: Scene,
    history: VecDeque<Scene>,
    last: Instant,
    playing: bool,
    dialog: Option<Dialog>,
    previous: Option<Profile>,
    name: String,
    scenario: usize,
    replay: Option<JoinHandle<Result<String, String>>>,
    report: String,
    directory: PathBuf,
    error: String,
}

impl Sandbox {
    fn load(mut store: Store, directory: PathBuf, seed: bool) -> Result<Self, String> {
        if seed && store.list()?.is_empty() {
            for name in EXAMPLES {
                let key = store.new_key()?;
                store.save(None, &key, name)?;
            }
        }
        let profiles = store.list()?;
        let mut panel = Self {
            view: View {
                selected: profiles.first().map(|p| p.id),
                ..View::default()
            },
            splitter: Splitter::load(&directory),
            profiles,
            store,
            registry: Registry::default(),
            scene: Scene::default(),
            history: VecDeque::new(),
            directory,
            last: Instant::now(),
            playing: false,
            dialog: None,
            previous: None,
            name: String::new(),
            scenario: 0,
            replay: None,
            report: String::new(),
            error: String::new(),
        };
        panel.example(5);
        panel.scene.guest = true;
        if let Some((_, actor)) = panel.scene.actors.iter_mut().nth(3) {
            actor.vitals.hp[0] = 0;
        }
        panel.publish(Instant::now())?;
        Ok(panel)
    }

    fn example(&mut self, count: usize) {
        self.scene = Scene::default();
        for (i, p) in self.profiles.iter().take(count.min(9)).enumerate() {
            let mut actor = Actor::new(i);
            actor.party = count > 1;
            self.scene.actors.insert(p.id, actor);
        }
        self.scene.normalize();
    }

    fn publish(&mut self, now: Instant) -> Result<(), String> {
        self.scene.normalize();
        let members = self.scene.members(&self.profiles);
        self.registry
            .0
            .retain(|id, _| self.scene.actors.contains_key(id));
        for p in &self.profiles {
            let Some(actor) = self.scene.actors.get(&p.id) else {
                continue;
            };
            if !self.registry.0.contains_key(&p.id) {
                self.registry.reserve(p, self.directory.clone())?;
            }
            let watch = &self.registry.0[&p.id].watch;
            let party = if actor.party && members.len() > 1 {
                Party::Active {
                    leader: self.scene.leader.unwrap_or_default() as u32,
                    distribution: self.scene.distribution,
                    members: members.clone(),
                }
            } else {
                Party::Solo
            };
            let own = p.id as u32;
            watch.report(Heartbeat {
                at: now,
                pid: 0,
                session: own,
                generation: 1,
                own,
                dead: actor.vitals.hp[0] == 0,
                vitals: actor.vitals,
                class_id: Some(class(p.id)),
                party,
            });
            watch.disconnected.store(actor.offline, Ordering::Release);
            let mut team = watch.team.lock().unwrap();
            team.generation = Some(1);
            team.nearby = members
                .iter()
                .filter(|m| m.id != own)
                .enumerate()
                .map(|(i, m)| Nearby {
                    id: m.id,
                    name: m.name.clone(),
                    distance: (i as u64 + 1) * 45,
                })
                .collect::<Vec<_>>()
                .into();
        }
        self.view.refresh(&self.profiles, &self.registry, now);
        Ok(())
    }

    fn execute(&mut self, action: Command) -> Result<(), String> {
        let selected = self
            .profiles
            .iter()
            .find(|p| Some(p.id) == self.view.selected);
        let id = self.view.selected;
        self.error.clear();
        match action {
            Command::New | Command::Edit => {
                self.previous = if matches!(action, Command::Edit) {
                    selected.cloned()
                } else {
                    None
                };
                self.name = self
                    .previous
                    .as_ref()
                    .map(|p| p.character.clone())
                    .unwrap_or_default();
                self.dialog = Some(Dialog::Profile);
            }
            Command::Remove => self.dialog = Some(Dialog::Delete),
            Command::Settings => self.dialog = Some(Dialog::Settings),
            Command::Scenarios => self.dialog = Some(Dialog::Scenarios),
            Command::Actions => self.dialog = Some(Dialog::Actions),
            Command::Start | Command::Create => {
                if let Some(id) = id {
                    self.scene.actors.insert(id, Actor::new(id as usize));
                }
            }
            Command::Pause => {
                if let Some(attempt) = id.and_then(|id| self.registry.0.get(&id)) {
                    attempt.watch.paused.fetch_xor(true, Ordering::AcqRel);
                }
            }
            Command::Stop => {
                if let Some(id) = id {
                    self.scene.actors.remove(&id);
                }
            }
            Command::Revive => {
                if let Some(a) = id.and_then(|id| self.scene.actors.get_mut(&id)) {
                    a.vitals.hp[0] = a.vitals.hp[1];
                }
            }
            Command::Close | Command::PartySaved => {}
        }
        Ok(())
    }

    fn profile(&mut self, ui: &mut Ui) -> Result<bool, String> {
        ui.label("Имя персонажа");
        ui.text_edit_singleline(&mut self.name);
        ui.small("У каждого тестового персонажа своя локальная запись без пароля.");
        if ui.button("Сохранить").clicked() {
            let key = match &self.previous {
                Some(p) => p.key.clone(),
                None => self.store.new_key()?,
            };
            let id = self
                .store
                .save(self.previous.as_ref(), &key, self.name.trim())?;
            self.profiles = self.store.list()?;
            self.view.selected = Some(id);
            self.history.clear();
            return Ok(true);
        }
        Ok(false)
    }

    fn actions(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            if ui.button("Группа из 9").clicked() {
                self.example(9);
            }
            if ui.button("Один в мире").clicked() {
                self.example(1);
            }
            if ui.button("Остановить всех").clicked() {
                self.example(0);
            }
        });
        let count = self.scene.actors.values().filter(|a| a.party).count();
        ui.add_enabled(
            count < 9,
            egui::Checkbox::new(&mut self.scene.guest, "Внешний игрок"),
        );
        let mut distribution = self.scene.distribution as usize;
        egui::ComboBox::from_label("Распределение добычи").show_index(
            ui,
            &mut distribution,
            5,
            |i| {
                [
                    "Нашедшему",
                    "Случайно",
                    "Случайно со спойлом",
                    "По очереди",
                    "По очереди со спойлом",
                ][i]
            },
        );
        self.scene.distribution = distribution as u32;
        if let Some(id) = self.view.selected {
            if let Some(actor) = self.scene.actors.get_mut(&id) {
                ui.separator();
                if let Some(profile) = self.profiles.iter().find(|p| p.id == id) {
                    ui.strong(&profile.character);
                }
                ui.horizontal_wrapped(|ui| {
                    ui.add_enabled(
                        actor.party || count + usize::from(self.scene.guest) < 9,
                        egui::Checkbox::new(&mut actor.party, "В группе"),
                    );
                    ui.checkbox(&mut actor.offline, "Нет связи");
                    if ui
                        .add_enabled(
                            actor.party && !actor.offline,
                            egui::Button::new("Передать лидерство"),
                        )
                        .clicked()
                    {
                        self.scene.leader = Some(id);
                    }
                });
                for (title, pair) in [
                    ("CP", &mut actor.vitals.cp),
                    ("HP", &mut actor.vitals.hp),
                    ("MP", &mut actor.vitals.mp),
                ] {
                    let max = pair[1];
                    ui.add(egui::Slider::new(&mut pair[0], 0..=max).text(title));
                }
                ui.horizontal(|ui| {
                    if ui.button("Смерть").clicked() {
                        actor.vitals.hp[0] = 0;
                    }
                    if ui.button("Восстановить").clicked() {
                        actor.vitals.hp[0] = actor.vitals.hp[1];
                        actor.offline = false;
                    }
                });
            }
        }
        ui.separator();
        ui.checkbox(&mut self.playing, "Изменять ресурсы каждую секунду");
        if ui
            .add_enabled(
                !self.history.is_empty(),
                egui::Button::new("Вернуться на один снимок"),
            )
            .clicked()
        {
            self.playing = false;
            if let Some(scene) = self.history.pop_back() {
                self.scene = scene;
            }
        }
    }

    fn scenarios(&mut self, ui: &mut Ui) {
        ui.colored_label(TEAL, "Локальная проверка");
        if ui.button("Изменить состав и состояние группы…").clicked()
        {
            self.dialog = Some(Dialog::Actions);
        }

        ui.separator();
        ui.strong("Повтор записи");
        ui.small(
            "Перетащите в окно CSV этапа 1 (до 1 МиБ). Повтор проверяет решения без отправки команд.",
        );
        if self.replay.is_some() {
            ui.spinner();
        }
        if !self.report.is_empty() {
            ui.collapsing("Журнал повтора", |ui| {
                ui.monospace(&self.report);
            });
            if let Some(line) = self.report.lines().last() {
                ui.label(line);
            }
        }

        ui.separator();
        ui.strong("Действия Windows · только описание");
        egui::ComboBox::from_id_salt("scenario")
            .width(390.0)
            .show_index(ui, &mut self.scenario, ACTIONS.len(), |i| ACTIONS[i].0);
        ui.label(ACTIONS[self.scenario].1.hint());
    }

    fn settings(&mut self, ui: &mut Ui) {
        ui.label("Масштаб панели");
        let mut scale = ui.ctx().zoom_factor();
        let slider = egui::Slider::new(&mut scale, 0.8..=1.35).step_by(0.05);
        if ui.add(slider).changed() {
            ui.ctx().set_zoom_factor(scale);
        }
        if ui.button("Сбросить ширину списка").clicked() {
            self.splitter.reset();
        }
        ui.small("Клиент, импорт ресурсов и глобальные горячие клавиши доступны в Windows.");
    }

    fn modal(&mut self, ctx: &Context, dialog: Dialog) {
        let mut close = false;
        let response = egui::Modal::new(egui::Id::new("simulation")).show(ctx, |ui| {
            ui.set_width(410.0);
            ui.horizontal(|ui| {
                ui.heading(match dialog {
                    Dialog::Settings => "Настройки",
                    Dialog::Profile => "Профиль",
                    Dialog::Delete => "Удалить профиль?",
                    Dialog::Actions => "Состояние группы",
                    Dialog::Scenarios => "Сценарии",
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    close = ui.button("Закрыть").clicked();
                });
            });
            ui.separator();
            egui::ScrollArea::vertical()
                .max_height((ctx.screen_rect().height() - 110.0).max(170.0))
                .show(ui, |ui| {
                    let result = match dialog {
                        Dialog::Profile => self.profile(ui),
                        Dialog::Delete => {
                            if ui.button("Удалить из тестового списка").clicked()
                            {
                                self.remove_selected()
                            } else {
                                Ok(false)
                            }
                        }
                        Dialog::Settings => {
                            self.settings(ui);
                            Ok(false)
                        }
                        Dialog::Actions => {
                            self.actions(ui);
                            Ok(false)
                        }
                        Dialog::Scenarios => {
                            self.scenarios(ui);
                            Ok(false)
                        }
                    };
                    match result {
                        Ok(done) => close |= done,
                        Err(error) => self.error = error,
                    }
                    if !self.error.is_empty() {
                        ui.colored_label(egui::Color32::DARK_RED, &self.error);
                    }
                });
        });
        if close || response.should_close() {
            self.dialog = None;
            self.error.clear();
        }
    }

    fn remove_selected(&mut self) -> Result<bool, String> {
        let p = self
            .profiles
            .iter()
            .find(|p| Some(p.id) == self.view.selected)
            .ok_or("ERR-IG-024: выберите профиль.")?;
        if self.registry.busy(p) {
            return Err("ERR-IG-022: остановите персонажа.".into());
        }
        self.store.remove(p)?;
        self.profiles = self.store.list()?;
        self.history.clear();
        self.view.selected = None;
        Ok(true)
    }

    fn update(&mut self, desktop: &mut Desktop, ctx: &Context) -> Result<(), String> {
        let now = Instant::now();
        if self.replay.as_ref().is_some_and(|job| job.is_finished()) {
            if let Some(job) = self.replay.take() {
                match job
                    .join()
                    .unwrap_or_else(|_| Err("ERR-IG-021: повтор прерван.".into()))
                {
                    Ok(report) => self.report = report,
                    Err(error) => self.error = error,
                }
            }
        }
        let dropped =
            ctx.input(|input| input.raw.dropped_files.first().and_then(|f| f.path.clone()));
        if let Some(path) = dropped {
            if self.replay.is_none() && matches!(self.dialog, None | Some(Dialog::Scenarios)) {
                self.dialog = Some(Dialog::Scenarios);
                self.report.clear();
                self.error.clear();
                self.replay = Some(
                    std::thread::Builder::new()
                        .name("preview-replay".into())
                        .spawn(move || repeat_csv(&path))
                        .map_err(|e| format!("ERR-IG-021: запуск повтора: {e}"))?,
                );
            } else {
                desktop.notice =
                    "Закройте диалог или дождитесь повтора, затем перенесите CSV снова.".into();
            }
        }
        let before = self.scene.clone();
        let history_len = self.history.len();
        if self.playing && now.duration_since(self.last) >= Duration::from_secs(1) {
            self.last = now;
            for (id, a) in &mut self.scene.actors {
                if a.offline
                    || a.vitals.hp[0] == 0
                    || self
                        .registry
                        .0
                        .get(id)
                        .is_some_and(|e| e.watch.paused.load(Ordering::Acquire))
                {
                    continue;
                }
                a.vitals.hp[0] = 1 + (a.vitals.hp[0] + 3700) % 4000;
                a.vitals.mp[0] = (a.vitals.mp[0] + 124) % 3000;
            }
        }
        self.publish(now)?;
        let action = desktop.show(
            ctx,
            Workspace {
                view: &mut self.view,
                registry: &self.registry,
                store: &self.store,
                profiles: &self.profiles,
                splitter: &mut self.splitter,
                simulation: true,
            },
        );
        if matches!(action, Some(Command::Close)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if let Some(action) = action {
            self.execute(action)?;
        }
        if let Some(dialog) = self.dialog {
            self.modal(ctx, dialog);
        }
        if self.scene != before && self.history.len() == history_len {
            if self.history.len() == 120 {
                self.history.pop_front();
            }
            self.history.push_back(before);
        }
        Ok(())
    }
}

fn repeat_csv(path: &Path) -> Result<String, String> {
    const LIMIT: u64 = 1024 * 1024;
    let invalid = "ERR-IG-021: выберите обычный CSV этапа 1 до 1 МиБ.";
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("csv"))
        || !path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= LIMIT)
    {
        return Err(invalid.into());
    }
    let mut input = Vec::new();
    std::fs::File::open(path)
        .map_err(|_| invalid)?
        .take(LIMIT + 1)
        .read_to_end(&mut input)
        .map_err(|_| invalid)?;
    if input.len() as u64 > LIMIT {
        return Err(invalid.into());
    }
    let mut output = Vec::new();
    if let Err(crate::stage1::RunError::Log(error)) =
        crate::stage1::replay_to(Ok(input.as_slice()), &mut output)
    {
        return Err(format!("ERR-IG-021: журнал повтора: {error}"));
    }
    // Последняя строка содержит результат даже при отказе сценария.
    let text = String::from_utf8_lossy(&output);
    let lines = text.lines().collect::<Vec<_>>();
    Ok(lines[lines.len().saturating_sub(100)..].join("\n"))
}

pub fn preview() -> Result<(), String> {
    let base = if cfg!(windows) {
        "LOCALAPPDATA"
    } else {
        "HOME"
    };
    let mut directory = std::env::var_os(base)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or("ERR-IG-024: недоступен каталог пользователя.")?;
    if cfg!(target_os = "macos") {
        directory.push("Library/Application Support");
    }
    directory.push("Eidolon Preview");
    let run = run_log::create_run_directory(&directory.join("logs"), "preview")
        .map_err(|e| format!("ERR-IG-024: каталог журнала: {e}"))?;
    let log =
        RunLog::create(&run.join("debug.log")).map_err(|e| format!("ERR-IG-024: журнал: {e}"))?;
    log.record("event=preview_started")?;
    let result = run_preview(&directory, &log);
    log.finish(format_args!("event=preview_finished result={result:?}"))?;
    result
}

fn run_preview(directory: &Path, log: &RunLog) -> Result<(), String> {
    let path = directory.join("profiles.sqlite3");
    let seed = !path.exists();
    let mut sandbox = Sandbox::load(Store::open(&path)?, directory.into(), seed)?;
    log.record(format_args!(
        "event=preview_ready profiles={}",
        sandbox.profiles.len()
    ))?;
    desktop::run(
        "Eidolon · Симуляция",
        Box::new(|desktop, ctx, _| {
            let result = sandbox.update(desktop, ctx);
            if let Err(error) = &result {
                log.record(format_args!("event=preview_error error={error:?}"))?;
            }
            result
        }),
    )?;
    sandbox
        .splitter
        .save(directory)
        .map_err(|e| format!("ERR-IG-024: ширина списка: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::{Badge, Marker};

    fn panel() -> Sandbox {
        Sandbox::load(
            Store::open(Path::new(":memory:")).unwrap(),
            PathBuf::new(),
            true,
        )
        .unwrap()
    }

    #[test]
    fn nine_members_then_disconnect_keep_stable_selection() {
        let mut panel = panel();
        panel.example(9);
        let id = panel.profiles[2].id;
        panel.view.selected = Some(id);
        panel.scene.leader = Some(id);
        panel.publish(Instant::now()).unwrap();
        assert_eq!(
            panel
                .view
                .rows
                .iter()
                .filter(|r| r.marker == Marker::Connected)
                .count(),
            9
        );
        assert!(panel.view.rows.iter().any(|r| r.id == Some(id) && r.leader));
        panel.scene.actors.get_mut(&id).unwrap().offline = true;
        panel.publish(Instant::now()).unwrap();
        let row = panel.view.rows.iter().find(|r| r.id == Some(id)).unwrap();
        assert_eq!(panel.view.selected, Some(id));
        assert_eq!(row.badge, Badge::BrokenLink);
        assert_eq!(row.marker, Marker::Failed);
        assert!(!row.leader);
        assert_eq!(
            panel
                .view
                .rows
                .iter()
                .filter(|r| r.text == row.text)
                .count(),
            1
        );
    }

    #[test]
    fn offline_controls_change_only_the_selected_virtual_session() {
        let mut panel = panel();
        let id = panel.profiles[3].id;
        panel.view.selected = Some(id);
        panel.execute(Command::Revive).unwrap();
        panel.execute(Command::Pause).unwrap();
        panel.publish(Instant::now()).unwrap();
        assert!(panel
            .view
            .rows
            .iter()
            .any(|r| r.id == Some(id) && r.badge == Badge::None && r.marker == Marker::Paused));
        panel.execute(Command::Stop).unwrap();
        panel.publish(Instant::now()).unwrap();
        assert!(!panel.registry.0.contains_key(&id));
        assert_eq!(panel.registry.0.len(), 4);
        panel.execute(Command::Start).unwrap();
        panel.publish(Instant::now()).unwrap();
        assert_eq!(
            panel.registry.0[&id].snapshot(Instant::now()).0,
            crate::sessions::State::Online
        );
        assert!(panel.store.pending().unwrap().is_empty());
    }

    #[test]
    fn headless_panel_draws_all_local_dialogs_without_external_services() {
        let ctx = Context::default();
        let mut panel = panel();
        let mut desktop = Desktop::default();
        for dialog in [
            None,
            Some(Dialog::Actions),
            Some(Dialog::Settings),
            Some(Dialog::Scenarios),
            Some(Dialog::Profile),
            Some(Dialog::Delete),
        ] {
            panel.dialog = dialog;
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(780.0, 488.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    panel.update(&mut desktop, ctx).unwrap();
                },
            );
            assert!(!output.shapes.is_empty());
            assert_eq!(panel.store.list().unwrap().len(), 10);
        }
    }

    #[test]
    fn replay_uses_offline_format_and_reports_rejected_data() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
        let text = repeat_csv(&fixtures.join("stage1-existing.csv")).unwrap();
        assert!(text.contains("result=success stage=Complete"));
        assert!(repeat_csv(&fixtures.join("world.csv"))
            .unwrap()
            .contains("result=failed"));
        assert!(repeat_csv(&fixtures.join("README.md")).is_err());
    }
}
