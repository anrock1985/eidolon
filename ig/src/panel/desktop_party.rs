//! Редактор одного профиля. Факт вступления в группу приходит отдельно от настроек.
use super::desktop::{Command, Workspace, TEAL};
use super::following::{DELAYS, RADII, RANGES};
use super::party_setup;
use super::people::{Picker, Purpose};
use crate::profiles::party::{allowed_names, Settings};
use crate::profiles::routes::Route;
use crate::profiles::{Profile, Store};
use crate::sessions::movement::DEFAULT_RECOVERY;
use crate::sessions::team::{profile_roles, ROLES};
use eframe::egui::{self, Ui};
use std::time::Instant;

pub(super) struct Draft {
    profile: Profile,
    saved: Vec<Settings>,
    value: Settings,
    allowed: String,
    route: Route,
    changed: bool,
}

fn shift(ui: &mut Ui, up: bool, enabled: bool) -> bool {
    let response = ui.add_enabled(
        enabled,
        egui::Button::new("").min_size(egui::vec2(23.0, 23.0)),
    );
    let title = if up {
        "Поднять приоритет"
    } else {
        "Понизить приоритет"
    };
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, title));
    let center = response.rect.center();
    let dy = if up { 2.0 } else { -2.0 };
    let stroke = egui::Stroke::new(
        1.6_f32,
        if enabled {
            TEAL
        } else {
            egui::Color32::LIGHT_GRAY
        },
    );
    for dx in [-4.0, 4.0] {
        ui.painter().line_segment(
            [center + egui::vec2(dx, dy), center - egui::vec2(0.0, dy)],
            stroke,
        );
    }
    response.on_hover_text(title).clicked()
}

impl Draft {
    pub fn id(&self) -> i64 {
        self.profile.id
    }
    pub fn dirty(&self) -> bool {
        self.changed
    }

    pub fn load(profile: &Profile, store: &Store, profiles: &[Profile]) -> Result<Self, String> {
        let saved = profiles
            .iter()
            .map(|p| store.party_settings(p))
            .collect::<Result<Vec<_>, _>>()?;
        let value = store.party_settings(profile)?;
        Ok(Self {
            profile: profile.clone(),
            allowed: value.allowed.join(", "),
            route: value.route.clone().unwrap_or_else(party_setup::blank_route),
            changed: false,
            value,
            saved,
        })
    }

    fn save(&self, store: &Store) -> Result<(), String> {
        let mut settings = self.value.clone();
        settings.allowed = allowed_names(&self.allowed)?;
        if !settings.leader {
            settings.invitees.clear();
        }
        party_setup::apply_choices(
            &mut settings,
            self.route.clone(),
            RADII
                .iter()
                .position(|&n| n == self.route.radius)
                .unwrap_or(usize::MAX),
            self.route.reserve,
            DELAYS
                .iter()
                .position(|&n| n == self.route.loss_seconds)
                .unwrap_or(usize::MAX),
            DELAYS
                .iter()
                .position(|&n| n == self.route.recovery_seconds.unwrap_or(DEFAULT_RECOVERY))
                .unwrap_or(usize::MAX),
        )?;
        store.save_party(&self.profile, &settings)
    }

    fn picker(&mut self, ui: &mut Ui, data: &Workspace<'_>, purpose: Purpose, label: &str) {
        ui.menu_button(label, |ui| {
            let mut allowed = match allowed_names(&self.allowed) {
                Ok(names) => names,
                Err(error) => {
                    ui.label(error);
                    return;
                }
            };
            let anchors = self
                .route
                .links
                .iter()
                .map(|l| l.leader)
                .collect::<Vec<_>>();
            let picker = Picker {
                profiles: data.profiles,
                saved: &self.saved,
                actor: &self.profile,
                chosen: if purpose == Purpose::Follow {
                    &anchors
                } else {
                    &self.value.invitees
                },
                allowed: &allowed,
            };
            let nearby = data
                .registry
                .0
                .get(&self.id())
                .and_then(|entry| {
                    let sample = entry.snapshot(Instant::now()).1?;
                    let team = entry.watch.team.lock().unwrap();
                    (team.generation == Some(sample.generation)).then(|| team.nearby.clone())
                })
                .unwrap_or_default();
            let choices = picker.choices(purpose, &nearby);
            if choices.is_empty() {
                ui.label("Нет кандидатов");
            }
            egui::ScrollArea::vertical()
                .max_height(240.0)
                .show(ui, |ui| {
                    for choice in choices {
                        let mut selected = choice.selected;
                        let enabled =
                            choice.blocked.is_none() && !(purpose == Purpose::Follow && selected);
                        if !ui
                            .add_enabled(
                                enabled,
                                egui::Checkbox::new(&mut selected, choice.label()),
                            )
                            .changed()
                        {
                            continue;
                        }
                        ui.close_menu();
                        match purpose {
                            Purpose::Trust => {
                                if selected {
                                    allowed.push(choice.name);
                                } else {
                                    allowed.retain(|s| !s.eq_ignore_ascii_case(&choice.name));
                                }
                                self.allowed = allowed.join(", ");
                            }
                            Purpose::Invite => {
                                if let Some(id) = choice.profile {
                                    if selected {
                                        self.value.invitees.push(id);
                                    } else {
                                        self.value.invitees.retain(|v| *v != id);
                                    }
                                }
                            }
                            Purpose::Follow => {
                                if let Some(id) = choice.profile {
                                    if party_setup::add_leader(&mut self.route, self.profile.id, id)
                                        .is_err()
                                    {
                                        continue;
                                    }
                                }
                            }
                        }
                        self.changed = true;
                    }
                });
        });
    }

    fn route(&mut self, ui: &mut Ui, data: &Workspace<'_>) {
        ui.horizontal(|ui| {
            ui.strong("Следование");
            if self.route.offset.is_none() {
                self.picker(ui, data, Purpose::Follow, "+ Ведущий");
            } else if ui.button("Убрать место в строю").clicked() {
                self.route.offset = None;
                self.changed = true;
            }
        });
        let mut change = None;
        let count = self.route.links.len();
        for (i, link) in self.route.links.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                let name = data
                    .profiles
                    .iter()
                    .find(|p| p.id == link.leader)
                    .map_or("—", |p| p.character.as_str());
                ui.label(format!("{}. {name}", i + 1));
                let range = |r: Option<(u32, u32)>| {
                    r.map_or("По радиусу".to_string(), |(a, b)| {
                        format!("{a}–{b}")
                    })
                };
                egui::ComboBox::from_id_salt(("range", i))
                    .selected_text(range(link.range))
                    .show_ui(ui, |ui| {
                        for r in RANGES {
                            self.changed |=
                                ui.selectable_value(&mut link.range, r, range(r)).changed();
                        }
                    });
                if shift(ui, true, i > 0) {
                    change = Some((i, Some(i - 1)));
                }
                if shift(ui, false, i + 1 < count) {
                    change = Some((i, Some(i + 1)));
                }
                if ui.small_button("×").clicked() {
                    change = Some((i, None));
                }
            });
        }
        if let Some((i, dest)) = change {
            if let Some(j) = dest {
                self.route.links.swap(i, j);
            } else {
                self.route.links.remove(i);
                if self.route.links.is_empty() {
                    self.route = party_setup::blank_route();
                }
            }
            self.changed = true;
        }
        if !self.route.links.is_empty() && self.route.offset.is_none() {
            ui.horizontal_wrapped(|ui| {
                ui.label("Радиус");
                egui::ComboBox::from_id_salt("radius")
                    .width(65.0)
                    .selected_text(self.route.radius.to_string())
                    .show_ui(ui, |ui| {
                        for n in RADII {
                            self.changed |= ui
                                .selectable_value(&mut self.route.radius, n, n.to_string())
                                .changed();
                        }
                    });
                self.changed |= ui
                    .checkbox(&mut self.route.reserve, "Резервный режим")
                    .changed();
            });
            ui.horizontal_wrapped(|ui| {
                let mut recovery = self.route.recovery_seconds.unwrap_or(DEFAULT_RECOVERY);
                for (title, value) in [
                    ("Потеря", &mut self.route.loss_seconds),
                    ("Возврат", &mut recovery),
                ] {
                    ui.label(title);
                    egui::ComboBox::from_id_salt(title)
                        .width(62.0)
                        .selected_text(format!("{value} с"))
                        .show_ui(ui, |ui| {
                            for n in DELAYS {
                                self.changed |=
                                    ui.selectable_value(value, n, format!("{n} с")).changed();
                            }
                        });
                }
                self.route.recovery_seconds = (recovery != DEFAULT_RECOVERY).then_some(recovery);
            });
        }
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        data: &Workspace<'_>,
        profile: &Profile,
    ) -> Result<Option<Command>, String> {
        let mut action = None;
        let mut discard = false;
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(self.changed, egui::Button::new("Сохранить"))
                .clicked()
            {
                action = Some(Command::PartySaved);
            }
            if ui
                .add_enabled(self.changed, egui::Button::new("Отменить"))
                .clicked()
            {
                discard = true;
            }
            if ui
                .add_enabled(!self.changed, egui::Button::new("Действия группы…"))
                .clicked()
            {
                action = Some(Command::Actions);
            }
        });
        if discard {
            *self = Self::load(profile, data.store, data.profiles)?;
        }
        if action.is_some() {
            if matches!(action, Some(Command::PartySaved)) {
                self.save(data.store)?;
            }
            return Ok(action);
        }
        let mut roles = profile_roles(&self.value.roles);
        ui.collapsing("Роли персонажа", |ui| {
            ui.horizontal_wrapped(|ui| {
                for &(role, title) in ROLES {
                    let mut checked = roles.contains(role);
                    if ui.checkbox(&mut checked, title).changed() {
                        if checked {
                            roles.insert(role);
                        } else {
                            roles.remove(role);
                        }
                        self.value.roles = roles.iter().copied().collect::<Vec<_>>().join(" ");
                        self.changed = true;
                    }
                }
            });
        });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            self.changed |= ui.checkbox(&mut self.value.leader, "Пати лидер").changed();
            if self.value.leader {
                self.picker(ui, data, Purpose::Invite, "Приглашать…");
                ui.colored_label(TEAL, format!("{} / 8", self.value.invitees.len()));
            }
        });
        if self.value.leader {
            let names = self
                .value
                .invitees
                .iter()
                .filter_map(|id| data.profiles.iter().find(|p| p.id == *id))
                .map(|p| p.character.as_str())
                .collect::<Vec<_>>();
            let sample = data
                .registry
                .0
                .get(&profile.id)
                .and_then(|a| a.snapshot(Instant::now()).1);
            ui.small(party_setup::assembly_status(
                &profile.character,
                &names,
                sample.as_ref().map(|h| &h.party),
            ));
            if !names.is_empty() {
                ui.label(names.join(", "));
            }
        }
        ui.horizontal(|ui| {
            ui.label("Принимать от");
            self.picker(ui, data, Purpose::Trust, "Выбрать…");
        });
        self.changed |= ui
            .add(
                egui::TextEdit::multiline(&mut self.allowed)
                    .desired_width(f32::INFINITY)
                    .desired_rows(2),
            )
            .changed();
        ui.separator();
        self.route(ui, data);
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn party_edits_are_atomic_and_do_not_reassign_members() {
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        for name in ["Aster", "Mira", "Orion"] {
            let key = store.new_key().unwrap();
            store.save(None, &key, name).unwrap();
        }
        let profiles = store.list().unwrap();
        let mut first = Draft::load(&profiles[0], &store, &profiles).unwrap();
        let mut second = Draft::load(&profiles[1], &store, &profiles).unwrap();
        first.value.leader = true;
        first.value.invitees.push(profiles[2].id);
        first.allowed = profiles[2].character.clone();
        assert!(store.auto_invites().unwrap().is_empty());
        first.save(&store).unwrap();
        let saved = store.party_settings(&profiles[0]).unwrap();
        assert!(saved.leader);
        assert_eq!(saved.allowed, [profiles[2].character.clone()]);
        second.value.leader = true;
        second.value.roles = "heal".into();
        second.value.invitees.push(profiles[2].id);
        assert!(second.save(&store).is_err());
        assert_eq!(store.party_settings(&profiles[0]).unwrap(), saved);
        assert!(store.roles(&profiles[1]).unwrap().is_empty());
    }
}
