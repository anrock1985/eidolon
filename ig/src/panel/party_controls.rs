//! Операции текущей сессии отделены от редактирования постоянных правил.
use super::desktop::{Workspace, TEAL};
use super::Profile;
use crate::profiles::routes::Route;
use crate::sessions::movement::Formation;
use crate::sessions::{GameAction, Heartbeat, Party};
use eframe::egui::{self, Ui};
use std::sync::atomic::Ordering;
use std::time::Instant;

pub(super) enum Action {
    Follow(Heartbeat),
    Stop(Heartbeat, Formation),
    Transfer(Heartbeat, GameAction),
}

pub(super) const LOOT: [&str; 5] = [
    "Нашедшему",
    "Случайно",
    "Случайно со спойлом",
    "По очереди",
    "По очереди со спойлом",
];

pub(super) fn loot_name(code: u32) -> &'static str {
    LOOT.get(code as usize)
        .copied()
        .unwrap_or("Неизвестный режим")
}

fn roster(ui: &mut Ui, sample: &Heartbeat, choices: Vec<GameAction>) -> Option<Action> {
    let Party::Active {
        leader,
        members,
        distribution,
    } = &sample.party
    else {
        ui.small(if matches!(sample.party, Party::Solo) {
            "Вне группы"
        } else {
            "Состав пока неизвестен"
        });
        return None;
    };
    let mut action = None;
    let name = members
        .iter()
        .find(|m| m.id == *leader && *leader != 0)
        .map_or("не подтверждён", |m| m.name.as_str());
    ui.horizontal_wrapped(|ui| {
        ui.strong(format!("Лидер · {name}"));
        let recipients = choices
            .into_iter()
            .filter(|choice| matches!(choice, GameAction::Transfer(..)))
            .collect::<Vec<_>>();
        let key = (
            sample.session,
            sample.generation,
            sample.own,
            *leader,
            members.iter().map(|m| (m.id, &m.name)).collect::<Vec<_>>(),
        );
        ui.push_id(key, |ui| {
            ui.add_enabled_ui(!recipients.is_empty(), |ui| {
                ui.menu_button("Передать лидерство", |ui| {
                    for choice in recipients {
                        if let GameAction::Transfer(_, name) = &choice {
                            if ui.button(name).clicked() {
                                action = Some(Action::Transfer(sample.clone(), choice));
                                ui.close_menu();
                            }
                        }
                    }
                });
            })
            .response
            .on_disabled_hover_text(
                "Нужен живой лидер с подтверждёнными правами и свободной сессией.",
            );
        });
        ui.separator();
        ui.label(format!(
            "Добыча · {} ({distribution})",
            loot_name(*distribution)
        ))
        .on_hover_text("Фактический режим по составу. Смена в действующей группе недоступна.");
    });
    action
}

pub(super) fn composition(
    ui: &mut Ui,
    data: &Workspace<'_>,
    profile: &Profile,
    dirty: bool,
) -> Option<Action> {
    let entry = data.registry.0.get(&profile.id)?;
    let sample = entry.snapshot(Instant::now()).1?;
    let watch = &entry.watch;
    let ready = watch.can_act() && !watch.context_busy() && !dirty;
    let choices = data
        .view
        .rows
        .iter()
        .find(|row| row.id == Some(profile.id) && ready)
        .map(|row| row.menu_actions(&sample, true))
        .unwrap_or_default();
    let action = roster(ui, &sample, choices);
    if let Some((requested, actual)) = watch.team.lock().unwrap().creation_result {
        if actual != requested {
            ui.colored_label(
                egui::Color32::DARK_RED,
                format!(
                    "При сборе запрошено «{}», сервер назначил «{}» ({actual})",
                    loot_name(requested),
                    loot_name(actual)
                ),
            );
        }
    }
    action
}

pub(super) fn movement(
    ui: &mut Ui,
    data: &Workspace<'_>,
    profile: &Profile,
    route: &Route,
    dirty: bool,
) -> Option<Action> {
    let entry = data.registry.0.get(&profile.id)?;
    let sample = entry.snapshot(Instant::now()).1?;
    let watch = &entry.watch;
    let ready = watch.can_act() && !watch.context_busy() && !dirty;
    let mut action = None;
    let (plan, movement, busy) = {
        let team = watch.team.lock().unwrap();
        (
            team.formation.clone(),
            team.movement,
            team.pending.is_some(),
        )
    };
    ui.horizontal_wrapped(|ui| {
        if plan.assigned() {
            if ui.button("Остановить").clicked() {
                action = Some(Action::Stop(sample.clone(), plan.clone()));
            }
            let state = if watch.paused.load(Ordering::Acquire) {
                "Пауза"
            } else if plan.regroup {
                "Разовый сбор"
            } else if plan.station.is_some() {
                "Удержание позиции"
            } else {
                "Следование включено"
            };
            ui.colored_label(TEAL, state);
        } else {
            let reason = if dirty {
                "Сначала сохраните изменения"
            } else if route.links.is_empty() {
                "Выберите ведущего"
            } else if sample.dead {
                "Персонаж погиб"
            } else if !movement {
                "Нет данных для движения"
            } else if !ready || busy {
                "Пауза или выполняется команда"
            } else {
                ""
            };
            if ui
                .add_enabled(reason.is_empty(), egui::Button::new("Следовать"))
                .clicked()
            {
                action = Some(Action::Follow(sample.clone()));
            }
            if !reason.is_empty() {
                ui.small(reason);
            }
        }
    });
    let message = watch.action.lock().unwrap().clone();
    if !message.is_empty() {
        ui.small(message);
    }
    action
}
