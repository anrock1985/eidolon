//! Связь главного окна с владельцем сессий Windows. Вложенные диалоги сохраняют цикл событий Win32.
use super::super::desktop::{self, Command, Workspace};
use super::super::party_controls::Action;
use super::orders::{Order, Orders};
use super::*;
use eframe::egui::ViewportCommand;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};

const TIMER: usize = 0x4549;

// Ссылка на состояние действует до снятия обработчика в том же оконном потоке.
struct Binding<'a, 'b> {
    window: HWND,
    state: &'a RefCell<Panel<'b>>,
}

impl Binding<'_, '_> {
    fn install(&mut self, window: HWND) -> Result<(), String> {
        if self.window == window {
            return Ok(());
        }
        self.remove();
        unsafe {
            if SetWindowSubclass(
                window,
                Some(events),
                TIMER,
                std::ptr::from_ref(self.state) as usize,
            ) == 0
            {
                return Err("ERR-IG-024: не удалось подключить события панели.".into());
            }
            self.window = window;
            if SetTimer(window, TIMER, 250, None) == 0 {
                self.remove();
                return Err("ERR-IG-024: таймер панели недоступен.".into());
            }
        }
        Ok(())
    }

    fn remove(&mut self) {
        if !self.window.is_null() {
            unsafe {
                RemoveWindowSubclass(self.window, Some(events), TIMER);
                KillTimer(self.window, TIMER);
            }
            self.window = std::ptr::null_mut();
        }
    }
}

impl Drop for Binding<'_, '_> {
    fn drop(&mut self) {
        self.remove();
    }
}

unsafe extern "system" fn events(
    window: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    data: usize,
) -> isize {
    if msg == WM_NCDESTROY {
        RemoveWindowSubclass(window, Some(events), id);
    } else if (msg == WM_TIMER && w == TIMER)
        || (msg == WM_HOTKEY && matches!(w as i32, PAUSE | STOP))
    {
        let state = &*(data as *const RefCell<Panel<'_>>);
        if let Ok(mut panel) = state.try_borrow_mut() {
            let result = if msg == WM_TIMER {
                panel.tick()
            } else if !panel.closing {
                panel.action(window, w as i32)
            } else {
                Ok(())
            };
            if let Err(error) = result {
                let _ = panel
                    .log
                    .record(format_args!("event=panel_error error={error:?}"));
                panel.init_error = Some(error);
            }
        }
        return 0;
    }
    DefSubclassProc(window, msg, w, l)
}

pub(super) fn run(state: &RefCell<Panel<'_>>) -> Result<bool, String> {
    let mut binding = Binding {
        window: std::ptr::null_mut(),
        state,
    };
    let mut ready = false;
    let mut fatal = None;
    let result = desktop::run(
        "Eidolon",
        Box::new(|desktop, ctx, frame| {
            let handle = frame.window_handle().map(|h| h.as_raw());
            let Ok(RawWindowHandle::Win32(handle)) = handle else {
                fatal = Some("ERR-IG-024: недоступно окно Windows.".to_owned());
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return Ok(());
            };
            let window = handle.hwnd.get() as HWND;
            if !ready {
                if let Err(error) = binding.install(window) {
                    fatal = Some(error);
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    return Ok(());
                }
                ready = true;
                if let Err(error) = state.borrow().log.record("event=panel_ready renderer=egui") {
                    fatal = Some(error);
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    return Ok(());
                }
            }
            let mut panel = state.borrow_mut();
            if panel.closing {
                // На выходе egui может рисовать кадры без очередного WM_TIMER.
                // Сначала подбираем завершённые потоки, потом решаем, можно ли закрываться.
                if let Err(error) = panel.tick() {
                    panel.init_error = Some(error);
                }
                if panel.jobs.is_empty() {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                } else {
                    if ctx.input(|input| input.viewport().close_requested()) {
                        ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                    }
                    eframe::egui::CentralPanel::default().show(ctx, |ui| {
                        ui.label(format!("Остановка сессий… Осталось: {}", panel.jobs.len()));
                    });
                    ctx.request_repaint_after(std::time::Duration::from_millis(100));
                }
                return Ok(());
            }
            if let Some(error) = panel.init_error.take() {
                desktop.notice = error;
            }
            panel.refresh_rows();
            if let Err(error) = panel.record_updates() {
                desktop.notice = error;
            }
            let model = &mut *panel;
            let action = desktop.show(
                ctx,
                Workspace {
                    profiles: &model.profiles,
                    view: &mut model.view,
                    assembly: &model.assembly,
                    registry: &model.registry,
                    store: &model.store,
                    splitter: &mut model.splitter,
                },
            );
            let Some(command) = action else {
                return Ok(());
            };
            let result = match command {
                Command::Close => {
                    panel.close(window);
                    if panel.closing && panel.jobs.is_empty() {
                        ctx.send_viewport_cmd(ViewportCommand::Close);
                    } else {
                        if ctx.input(|input| input.viewport().close_requested()) {
                            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                        }
                        ctx.request_repaint();
                    }
                    Ok(())
                }
                Command::Group(action) => {
                    let id = panel
                        .view
                        .selected
                        .ok_or("ERR-IG-022: не выбран персонаж.")?;
                    match *action {
                        Action::Follow(before) => {
                            Orders::execute_one(window, &panel, id, before, Order::RestoreRoute)
                        }
                        Action::Stop(before, plan) => Orders::execute_one(
                            window,
                            &panel,
                            id,
                            before.clone(),
                            Order::StopFollowing(vec![(id, before, plan)]),
                        ),
                        Action::Transfer(before, action) => panel.dispatch_game(id, before, action),
                    }
                }
                Command::PartySaved => {
                    let profile = panel
                        .profiles
                        .iter()
                        .find(|p| Some(p.id) == panel.view.selected)
                        .ok_or("ERR-IG-022: не выбран персонаж.")?;
                    let id = profile.id;
                    let settings = panel.store.party_settings(profile)?;
                    if let Some(entry) = panel.registry.0.get(&id) {
                        entry.watch.team.lock().unwrap().roles = profile_roles(&settings.roles);
                    }
                    panel.refresh_assembly()?;
                    panel.log.record(format_args!(
                        "event=party_settings_saved profile_id={} leaders={} party_leader={} invitees={} allow_count={} distribution={}",
                        id,
                        settings.route.as_ref().map_or(0, |route| route.links.len()),
                        settings.leader,
                        settings.invitees.len(),
                        settings.allowed.len(), settings.distribution
                    ))
                }
                Command::SaveRejected(reason) => panel.log.record(format_args!(
                    "event=party_settings_rejected profile_id={:?} reason={reason}",
                    panel.view.selected
                )),
                Command::Actions(menu) => {
                    let id = panel
                        .view
                        .selected
                        .ok_or("ERR-IG-022: не выбран персонаж.")?;
                    panel.party_commands(window, menu, id)
                }
                Command::Revive => {
                    let id = panel
                        .view
                        .selected
                        .ok_or("ERR-IG-022: не выбран персонаж.")?;
                    let before = panel
                        .registry
                        .0
                        .get(&id)
                        .and_then(|a| a.snapshot(Instant::now()).1)
                        .filter(|h| h.dead)
                        .ok_or("ERR-IG-022: состояние персонажа изменилось.")?;
                    panel.dispatch_game(id, before, GameAction::Town)
                }
                other => {
                    let id = match other {
                        Command::New => ADD,
                        Command::Edit => EDIT,
                        Command::Remove => REMOVE,
                        Command::Start => START,
                        Command::Create => CREATE,
                        Command::Pause => PAUSE,
                        Command::Stop => STOP,
                        Command::Settings => {
                            desktop.reset_icons();
                            SETTINGS
                        }
                        Command::Scenarios => TOOLS,
                        _ => unreachable!(),
                    };
                    panel.action(window, id)
                }
            };
            if let Err(error) = &result {
                panel
                    .log
                    .record(format_args!("event=panel_error error={error:?}"))?;
            }
            result
        }),
    );
    drop(binding);
    let result = if let Some(error) = fatal {
        Err(error)
    } else {
        result
    };
    if let Err(error) = result {
        if ready {
            return Err(error);
        }
        // На Windows без аппаратного OpenGL остаётся доступен исходный диалог.
        state
            .borrow()
            .log
            .record(format_args!("event=panel_fallback error={error:?}"))?;
        return dialog(101, std::ptr::null_mut(), procedure, state);
    }
    Ok(true)
}
