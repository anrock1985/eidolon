//! Дополнительные команды встроенной страницы группы.
use super::super::desktop::PartyMenu;
use super::orders::Orders;
use super::*;

impl Panel<'_> {
    pub(super) fn party_commands(
        &mut self,
        window: HWND,
        button: PartyMenu,
        id: i64,
    ) -> Result<(), String> {
        let mut point = POINT::default();
        if unsafe { GetCursorPos(&mut point) } == 0 {
            return Err("ERR-IG-024: не удалось определить положение меню.".into());
        }
        let new_menu = || {
            let menu = unsafe { CreatePopupMenu() };
            if menu.is_null() {
                Err("ERR-IG-024: не удалось открыть меню.".to_owned())
            } else {
                Ok(menu)
            }
        };
        if button == PartyMenu::Launch {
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
            || (button == PartyMenu::Group && !matches!(row.group, Group::Active(..)))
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
            if button == PartyMenu::Group {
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
                let settings = self.store.party_settings(profile).unwrap_or_else(|error| {
                    failure = Some(error);
                    Default::default()
                });
                *entry.watch.invite_policy.lock().unwrap() = settings;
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
