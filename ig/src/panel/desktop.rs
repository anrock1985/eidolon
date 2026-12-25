//! Панель Windows. Виджеты читают снимок, а владельцу сессии возвращают одно намерение.
use super::desktop_party::Draft;
use super::splitter::Splitter;
use super::{
    profession, Badge, BarLayout, Hint, IconColumn, Marker, Registry, Row, State, View, UNKNOWN,
};
use crate::profiles::{Profile, Store};
use eframe::egui::*;
use std::collections::BTreeMap;
use std::time::Duration;

pub(super) const INK: Color32 = Color32::from_rgb(34, 54, 61);
pub(super) const TEAL: Color32 = Color32::from_rgb(14, 105, 99);
const MINT: Color32 = Color32::from_rgb(205, 235, 225);
const PAPER: Color32 = Color32::from_rgb(249, 248, 243);
const FIELD: Color32 = Color32::from_rgb(255, 254, 250);
const FEEDS: [Color32; 3] = [
    Color32::from_rgb(230, 163, 38),
    Color32::from_rgb(210, 68, 72),
    Color32::from_rgb(47, 134, 211),
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PartyMenu {
    Actor,
    Group,
    Launch,
}

pub(super) enum Command {
    New,
    Edit,
    Remove,
    Start,
    Create,
    Pause,
    Stop,
    Revive,
    Scenarios,
    Settings,
    PartySaved,
    Group(Box<super::party_controls::Action>),
    Actions(PartyMenu),
    SaveRejected(&'static str),
    Close,
}

pub(super) struct Workspace<'a> {
    pub view: &'a mut View,
    pub profiles: &'a [Profile],
    pub assembly: &'a crate::sessions::assembly::Assembly,
    pub registry: &'a Registry,
    pub store: &'a Store,
    pub splitter: &'a mut Splitter,
}

#[derive(Default, PartialEq)]
enum Page {
    #[default]
    Summary,
    Party,
    Diagnostics,
}

#[derive(Default)]
pub(super) struct Desktop {
    page: Page,
    draft: Option<Draft>,
    pub notice: String,
    marks: Option<TextureHandle>,
    classes: BTreeMap<u8, TextureHandle>,
}

fn session_button(ui: &mut Ui, action: Command, active: bool, paused: bool) -> bool {
    let (label, color) = match action {
        Command::Start => ("Войти", TEAL),
        Command::Pause if paused => ("Продолжить", TEAL),
        Command::Pause => ("Пауза", Color32::from_rgb(159, 108, 32)),
        Command::Stop => ("Стоп", Color32::from_rgb(174, 65, 58)),
        _ => unreachable!(),
    };
    let response = ui.add_enabled(active, Button::new("").min_size(vec2(32.0, 24.0)));
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, active, label));
    let color = if active {
        color
    } else {
        Color32::from_gray(188)
    };
    let center = response.rect.center();
    if matches!(action, Command::Stop) {
        ui.painter().rect_filled(
            Rect::from_center_size(center, Vec2::splat(11.0)),
            2.0,
            color,
        );
    } else if matches!(action, Command::Pause) && !paused {
        for offset in [-3.0, 3.0] {
            ui.painter().rect_filled(
                Rect::from_center_size(center + vec2(offset, 0.0), vec2(3.0, 12.0)),
                1.0,
                color,
            );
        }
    } else {
        ui.painter().add(Shape::convex_polygon(
            vec![
                center + vec2(-4.0, -6.0),
                center + vec2(6.0, 0.0),
                center + vec2(-4.0, 6.0),
            ],
            color,
            Stroke::NONE,
        ));
    }
    response.on_hover_text(label).clicked()
}

fn appearance(ctx: &Context) {
    ctx.set_visuals(Visuals::light());
    ctx.style_mut(|style| {
        style.spacing.item_spacing = vec2(6.0, 5.0);
        style.spacing.button_padding = vec2(8.0, 4.0);
        style.spacing.interact_size.y = 23.0;
        style.interaction.tooltip_delay = 0.0;
        let v = &mut style.visuals;
        v.panel_fill = PAPER;
        v.window_fill = FIELD;
        v.override_text_color = Some(INK);
        v.selection.bg_fill = MINT;
        v.selection.stroke.color = TEAL;
        v.widgets.inactive.weak_bg_fill = Color32::from_rgb(228, 235, 232);
        v.widgets.hovered.weak_bg_fill = MINT;
        v.widgets.active.weak_bg_fill = MINT;
        v.hyperlink_color = TEAL;
    });
}

type Draw<'a> = dyn FnMut(&mut Desktop, &Context, &mut eframe::Frame) -> Result<(), String> + 'a;

struct App<'a> {
    desktop: Desktop,
    draw: Box<Draw<'a>>,
}

impl eframe::App for App<'_> {
    fn update(&mut self, ctx: &Context, frame: &mut eframe::Frame) {
        if let Err(error) = (self.draw)(&mut self.desktop, ctx, frame) {
            self.desktop.notice = error;
            ctx.request_repaint();
        }
    }
}

pub(super) fn run(title: &str, draw: Box<Draw<'_>>) -> Result<(), String> {
    let mut viewport = ViewportBuilder::default()
        .with_title(title)
        .with_inner_size([780.0, 488.0])
        .with_min_inner_size([610.0, 360.0]);
    if let Ok(icon) =
        eframe::icon_data::from_png_bytes(include_bytes!("../../../docs/branding/eidolon.png"))
    {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        persist_window: false,
        ..Default::default()
    };
    eframe::run_native(
        "Eidolon",
        options,
        Box::new(move |cc| {
            appearance(&cc.egui_ctx);
            Ok(Box::new(App {
                desktop: Desktop::default(),
                draw,
            }))
        }),
    )
    .map_err(|error| format!("ERR-IG-024: окно Eidolon: {error}"))
}

impl Desktop {
    pub(super) fn reset_icons(&mut self) {
        self.classes.clear();
    }

    fn row(&mut self, ui: &mut Ui, row: &Row, selected: bool) -> Response {
        let header = row.marker == Marker::Header;
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
        response.widget_info(|| {
            WidgetInfo::selected(
                WidgetType::SelectableLabel,
                true,
                selected,
                format!(
                    "{} {}",
                    row.text,
                    if row.id.is_some() {
                        row.state.label()
                    } else {
                        ""
                    }
                ),
            )
        });
        if !ui.is_rect_visible(rect) {
            return response;
        }
        let painter = ui.painter_at(rect);
        let muted = matches!(row.marker, Marker::Offline | Marker::Failed);
        let dead = row.badge == Badge::Skull;
        let fill = match (dead, selected) {
            (true, true) => Color32::from_rgb(250, 209, 208),
            (true, false) => Color32::from_rgb(255, 237, 235),
            (_, true) => MINT,
            _ if header => Color32::from_rgb(232, 236, 232),
            _ if response.hovered() => Color32::from_rgb(237, 246, 240),
            _ => FIELD,
        };
        painter.rect_filled(rect, 3.0, fill);
        if header {
            painter.text(
                rect.left_center() + vec2(6.0, 0.0),
                Align2::LEFT_CENTER,
                &row.text,
                FontId::proportional(13.0),
                TEAL,
            );
            return response;
        }
        let icons = IconColumn::new(24);
        let slot = |n| {
            Rect::from_min_size(
                rect.min + vec2(icons.left(n) as f32, icons.top as f32),
                Vec2::splat(icons.size as f32),
            )
        };
        let marks = self.marks.get_or_insert_with(|| {
            ui.ctx().load_texture(
                "markers",
                ColorImage::from_rgba_unmultiplied(
                    [144, 16],
                    include_bytes!("assets/markers.rgba"),
                ),
                TextureOptions::LINEAR,
            )
        });
        let sprite = |n, index: usize| {
            let uv = Rect::from_min_max(
                pos2(index as f32 / 9.0, 0.0),
                pos2((index + 1) as f32 / 9.0, 1.0),
            );
            let color = if muted && index != 2 {
                Color32::from_white_alpha(125)
            } else {
                Color32::WHITE
            };
            painter.image(marks.id(), slot(n), uv, color);
        };
        sprite(
            0,
            match row.marker {
                Marker::Connected => 0,
                Marker::Paused => 1,
                Marker::Failed => 2,
                Marker::Offline => 3,
                Marker::Pending => 4,
                Marker::Guest => 5,
                Marker::Header => unreachable!(),
            },
        );
        if row.leader {
            sprite(1, 8);
        }
        match row.badge {
            Badge::Skull => sprite(2, 6),
            Badge::BrokenLink => sprite(2, 7),
            Badge::None => {}
        }
        if let Some((id, class)) = row
            .class_id
            .and_then(|id| profession::find(id.into()).map(|class| (id, class)))
        {
            let icon = self.classes.entry(id).or_insert_with(|| {
                let pixels = super::artwork::pixels(id, 0xfafeff).unwrap_or(class.pixels);
                let image = ColorImage {
                    size: [16, 16],
                    pixels: pixels
                        .iter()
                        .map(|pixel| {
                            let [b, g, r, _] = pixel.to_le_bytes();
                            Color32::from_rgb(r, g, b)
                        })
                        .collect(),
                };
                ui.ctx()
                    .load_texture(class.name, image, TextureOptions::LINEAR)
            });
            painter.image(
                icon.id(),
                slot(IconColumn::CLASS_SLOT),
                Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        let layout = BarLayout::new(rect.width() as i32, 24);
        let mut end = rect.right() - 3.0;
        for (i, pct) in row.bars.percentages().iter().copied().enumerate() {
            if pct == UNKNOWN {
                continue;
            }
            let start = rect.min
                + vec2(
                    layout.left as f32,
                    (layout.top + i as i32 * (layout.stripe + 1)) as f32,
                );
            let mut bar = Rect::from_min_size(
                start,
                vec2((layout.right - layout.left) as f32, layout.stripe as f32),
            );
            end = bar.left() - 4.0;
            painter.rect_filled(bar, 1.0, Color32::from_rgb(239, 240, 236));
            bar.set_width(bar.width() * f32::from(pct) / 100.0);
            painter.rect_filled(bar, 1.0, FEEDS[i]);
        }
        let color = if dead {
            Color32::from_rgb(176, 48, 53)
        } else if muted {
            Color32::from_gray(175)
        } else {
            INK
        };
        painter
            .with_clip_rect(Rect::from_min_max(rect.min, pos2(end, rect.bottom())))
            .text(
                rect.left_center() + vec2(icons.name_left() as f32, 0.0),
                Align2::LEFT_CENTER,
                &row.text,
                FontId::proportional(14.0),
                color,
            );
        if let Some(pos) = response.hover_pos() {
            let delta = pos - rect.min;
            if let Some(hint) = row.hint(rect.width() as i32, 24, delta.x as i32, delta.y as i32) {
                return response.on_hover_text(hint.text().replace('\r', ""));
            }
            if row.id.is_some() {
                return response.on_hover_text(format!("{} · {}", row.text, row.state.label()));
            }
        }
        response
    }
    pub(super) fn show(&mut self, ctx: &Context, data: Workspace<'_>) -> Option<Command> {
        self.classes
            .retain(|id, _| data.view.rows.iter().any(|row| row.class_id == Some(*id)));
        let mut command = None;
        let running = data
            .registry
            .0
            .values()
            .filter(|a| a.result.is_none())
            .count();
        let tools = running == 0;
        let locked = self.draft.as_ref().is_some_and(Draft::dirty);
        TopBottomPanel::top("toolbar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("EIDOLON").strong().color(TEAL));
                ui.separator();
                ui.menu_button("Бот", |ui| {
                    let free = data
                        .profiles
                        .iter()
                        .any(|p| Some(p.id) == data.view.selected && !data.registry.busy(p));
                    if ui
                        .add_enabled(free && !locked, Button::new("Создать и войти…"))
                        .clicked()
                    {
                        command = Some(Command::Create);
                        ui.close_menu();
                    }
                    if ui.button("Выход").clicked() {
                        command = Some(Command::Close);
                        ui.close_menu();
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let settings = ui.add_enabled(tools, Button::new("⚙").frame(false));
                    settings.widget_info(|| {
                        WidgetInfo::labeled(WidgetType::Button, tools, "Настройки")
                    });
                    if settings.on_hover_text("Настройки").clicked() {
                        command = Some(Command::Settings);
                    }
                    if ui.add_enabled(tools, Button::new("Сценарии…")).clicked() {
                        command = Some(Command::Scenarios);
                    }
                });
            });
        });
        TopBottomPanel::bottom("status").show(ctx, |ui| {
            if !self.notice.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    if ui.small_button("×").clicked() {
                        self.notice.clear();
                    }
                    let color = if self.notice == "Настройки сохранены" {
                        TEAL
                    } else {
                        Color32::from_rgb(165, 69, 45)
                    };
                    ui.colored_label(color, &self.notice);
                });
            }
            ui.horizontal(|ui| {
                ui.small(format!(
                    "Персонажей  {}     В работе  {running}",
                    data.profiles.len()
                ));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.small("Interlude   /   LS ×10");
                });
            });
        });
        let extra = (ctx.available_rect().width() - 610.0).max(0.0) as i32;
        let width = 242.0 + data.splitter.visible(extra) as f32;
        SidePanel::left("characters")
            .resizable(false)
            .exact_width(width)
            .frame(Frame::new().fill(FIELD).inner_margin(5))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let add = ui.add_enabled(
                        !locked,
                        Button::new(RichText::new("+").color(TEAL).size(20.0)).frame(false),
                    );
                    add.widget_info(|| {
                        WidgetInfo::labeled(WidgetType::Button, !locked, "Добавить персонажа")
                    });
                    if add.on_hover_text("Добавить персонажа").clicked() {
                        command = Some(Command::New);
                    }
                    ui.strong("Персонажи");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ComboBox::from_id_salt("sort").width(97.0).show_index(
                            ui,
                            &mut data.view.sort,
                            2,
                            |i| ["По имени", "По статусу"][i],
                        );
                    });
                });
                let boundary = ui.max_rect().right() + 4.0;
                let separator = Rect::from_min_max(
                    pos2(boundary - 2.0, ui.max_rect().top()),
                    pos2(boundary + 2.0, ui.max_rect().bottom()),
                );
                let drag = ui
                    .interact(separator, ui.id().with("divider"), Sense::click_and_drag())
                    .on_hover_cursor(CursorIcon::ResizeHorizontal);
                if drag.double_clicked() {
                    data.splitter.reset();
                }
                if drag.has_focus() {
                    if ui.input(|input| input.key_pressed(Key::Home)) {
                        data.splitter.reset();
                    }
                    let delta = ui.input(|input| {
                        i32::from(input.key_pressed(Key::ArrowRight))
                            - i32::from(input.key_pressed(Key::ArrowLeft))
                    });
                    if delta != 0 {
                        data.splitter.step(delta * 8, extra);
                    }
                }
                if drag.drag_started() {
                    if let Some(pos) = ui.input(|i| i.pointer.press_origin()) {
                        data.splitter.begin(pos.x as i32, extra);
                    }
                }
                if drag.dragged() {
                    if let Some(pos) = drag.interact_pointer_pos() {
                        data.splitter.drag_to(pos.x as i32, extra);
                    }
                }
                if drag.drag_stopped() {
                    data.splitter.end();
                }
                ui.painter().vline(
                    boundary,
                    separator.y_range(),
                    Stroke::new(
                        1.0_f32,
                        if drag.hovered() {
                            TEAL
                        } else {
                            Color32::from_gray(202)
                        },
                    ),
                );
                let mut choice = None;
                ScrollArea::vertical().show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    for (i, row) in data.view.rows.iter().enumerate() {
                        let selected = row.id.is_some() && row.id == data.view.selected;
                        let response = ui
                            .push_id((&row.text, row.id), |ui| self.row(ui, row, selected))
                            .inner;
                        if (response.clicked()
                            || (row.id.is_some() && response.secondary_clicked()))
                            && row.marker != Marker::Guest
                        {
                            if !locked || selected {
                                choice = Some(i);
                            } else {
                                self.notice =
                                    "Сначала сохраните или отмените правки группы.".into();
                            }
                        }
                        if let Some(id) = row.id {
                            if locked {
                                continue;
                            }
                            let editable = data
                                .profiles
                                .iter()
                                .any(|p| p.id == id && !data.registry.busy(p));
                            let popup_id = ui.make_persistent_id(("profile-actions", id));
                            if selected
                                && ui.input_mut(|input| {
                                    input.consume_key(Modifiers::SHIFT, Key::F10)
                                })
                            {
                                ui.memory_mut(|memory| memory.toggle_popup(popup_id));
                            }
                            let actions = |ui: &mut Ui| {
                                if row.badge == Badge::Skull && ui.button("В город").clicked()
                                {
                                    command = Some(Command::Revive);
                                    ui.close_menu();
                                }
                                if ui.add_enabled(editable, Button::new("Изменить…")).clicked()
                                {
                                    command = Some(Command::Edit);
                                    ui.close_menu();
                                }
                                if ui
                                    .add_enabled(editable, Button::new("×  Удалить…"))
                                    .clicked()
                                {
                                    command = Some(Command::Remove);
                                    ui.close_menu();
                                }
                            };
                            if ui.memory(|memory| memory.is_popup_open(popup_id)) {
                                popup::popup_below_widget(
                                    ui,
                                    popup_id,
                                    &response,
                                    popup::PopupCloseBehavior::CloseOnClick,
                                    actions,
                                );
                            } else {
                                response.context_menu(actions);
                            }
                        }
                    }
                });
                if let Some(index) = choice {
                    data.view.choose(index);
                    self.notice.clear();
                }
            });
        let profile = data
            .profiles
            .iter()
            .find(|p| Some(p.id) == data.view.selected);
        let row = data
            .view
            .rows
            .iter()
            .find(|r| r.id.is_some() && r.id == data.view.selected);
        let live = row.is_some_and(|r| r.state == State::Online);
        let paused = row.is_some_and(|r| r.marker == Marker::Paused);
        let busy = profile.is_some_and(|p| data.registry.busy(p));
        CentralPanel::default().show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.allocate_ui(vec2((ui.available_width() - 128.0).max(50.0), 24.0), |ui| {
                    ui.add(
                        Label::new(
                            RichText::new(profile.map_or("Обзор", |p| p.character.as_str()))
                                .heading(),
                        )
                        .truncate(),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let stoppable = profile.is_some_and(|p| {
                        data.registry
                            .0
                            .get(&p.id)
                            .is_some_and(|a| a.result.is_none())
                    });
                    if session_button(ui, Command::Stop, stoppable, paused) {
                        command = Some(Command::Stop);
                    }
                    if session_button(ui, Command::Pause, live, paused) {
                        command = Some(Command::Pause);
                    }
                    if session_button(ui, Command::Start, profile.is_some() && !busy, paused) {
                        command = Some(Command::Start);
                    }
                });
            });
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.page, Page::Summary, "Сводка");
                ui.selectable_value(&mut self.page, Page::Party, "Группа");
                ui.selectable_value(&mut self.page, Page::Diagnostics, "Диагностика");
                if locked {
                    ui.small("Изменено");
                }
            });
            ui.separator();
            ScrollArea::vertical().id_salt("body").show(ui, |ui| {
                let (Some(row), Some(profile)) = (row, profile) else {
                    ui.label(if data.profiles.is_empty() {
                        "Нажмите +, чтобы добавить персонажа."
                    } else {
                        "Выберите персонажа слева."
                    });
                    self.draft = None;
                    return;
                };
                if self.draft.as_ref().is_some_and(|d| d.id() != profile.id) {
                    self.draft = None;
                }
                match self.page {
                    Page::Summary => {
                        if let Some(class) = row.class_id.and_then(|id| profession::find(id.into()))
                        {
                            ui.colored_label(TEAL, class.name);
                        }
                        ui.label(row.overview.replace('\r', ""));
                        if row.bars != super::Bars::EMPTY {
                            ui.add_space(6.0);
                            for (i, [value, max]) in row.bars.0.into_iter().enumerate() {
                                if max == 0 {
                                    continue;
                                }
                                ui.horizontal(|ui| {
                                    ui.monospace(["CP", "HP", "MP"][i]);
                                    ui.add(
                                        ProgressBar::new(value as f32 / max as f32)
                                            .fill(FEEDS[i])
                                            .desired_width(ui.available_width() - 5.0)
                                            .desired_height(11.0),
                                    )
                                    .on_hover_text(Hint::Vitals(row.bars).text().replace('\r', ""));
                                });
                            }
                        }
                    }
                    Page::Diagnostics => {
                        ui.monospace(row.diagnostics.replace('\r', ""));
                    }
                    Page::Party => {
                        if self.draft.is_none() {
                            match Draft::load(profile, data.store, data.profiles) {
                                Ok(draft) => self.draft = Some(draft),
                                Err(e) => {
                                    ui.label(e);
                                    return;
                                }
                            }
                        }
                        if let Some(draft) = &mut self.draft {
                            match draft.show(ui, &data, profile) {
                                Ok(Some(action)) => {
                                    command = Some(action);
                                    if !matches!(command, Some(Command::Group(_))) {
                                        self.draft = None;
                                    }
                                    self.notice = if matches!(command, Some(Command::PartySaved)) {
                                        "Настройки сохранены".into()
                                    } else {
                                        String::new()
                                    };
                                }
                                Ok(None) => {
                                    if (draft.dirty() && self.notice == "Настройки сохранены")
                                        || (locked && !draft.dirty())
                                    {
                                        self.notice.clear();
                                    }
                                }
                                Err(error) => {
                                    let reason = if error.contains("цикл") {
                                        "cycle"
                                    } else if error.starts_with("ERR-IG-022") {
                                        "conflict"
                                    } else {
                                        "validation_or_storage"
                                    };
                                    self.notice = error;
                                    command = Some(Command::SaveRejected(reason));
                                }
                            }
                        }
                    }
                }
            });
        });
        if matches!(
            command,
            Some(Command::New | Command::Remove | Command::Edit | Command::Actions(_))
        ) {
            self.draft = None;
        }
        if matches!(command, Some(Command::Close)) || ctx.input(|i| i.viewport().close_requested())
        {
            if locked {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.page = Page::Party;
                self.notice =
                    "Есть несохранённые настройки группы. Сохраните или отмените изменения.".into();
                return None;
            }
            return Some(Command::Close);
        }
        ctx.request_repaint_after(Duration::from_millis(250));
        command
    }
}
