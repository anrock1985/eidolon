//! Команды из меню привязаны к снимку при открытии и проверяются ещё раз перед отправкой.
use super::{Heartbeat, Party, Watch};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GameAction {
    Town,
    Leave,
    Invite(u32, String),
    Transfer(u32, String),
    Expel(u32, String),
}

impl GameAction {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Town => "town",
            Self::Leave => "leave",
            Self::Invite(..) => "invite",
            Self::Transfer(..) => "transfer",
            Self::Expel(..) => "expel",
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Town => "Возродиться в городе".into(),
            Self::Leave => "Выйти из группы".into(),
            Self::Invite(_, name) => format!("Пригласить в группу — {name}"),
            Self::Transfer(_, name) => format!("Передать лидерство — {name}"),
            Self::Expel(_, name) => format!("Исключить из группы — {name}"),
        }
    }

    fn confirmed(&self, before: &Heartbeat, current: &Heartbeat) -> bool {
        match (self, &current.party) {
            (Self::Town, _) => !current.dead,
            (Self::Invite(id, name), _) => current.includes(*id, name),
            (
                Self::Transfer(id, _) | Self::Expel(id, _),
                Party::Active {
                    members, leader, ..
                },
            ) => {
                let Party::Active { members: old, .. } = &before.party else {
                    return false;
                };
                let expelling = matches!(self, Self::Expel(..));
                let expected_leader = if expelling { before.own } else { *id };
                // Уход в другую группу или повторное использование ID не подтверждает команду.
                *leader == expected_leader
                    && old
                        .iter()
                        .filter(|m| !expelling || m.id != *id)
                        .map(|m| (m.id, &m.name))
                        .eq(members.iter().map(|m| (m.id, &m.name)))
            }
            _ => false,
        }
    }
}

impl Heartbeat {
    pub fn choices(&self) -> Vec<GameAction> {
        let mut actions = Vec::new();
        if self.dead {
            actions.push(GameAction::Town);
        }
        if let Party::Active {
            leader, members, ..
        } = &self.party
        {
            actions.push(GameAction::Leave);
            if self.own != 0 && self.own == *leader && !self.dead {
                for member in members {
                    if member.id != self.own
                        && !member.name.is_empty()
                        && member.name.encode_utf16().count() <= 16
                        && members
                            .iter()
                            .filter(|m| m.name.eq_ignore_ascii_case(&member.name))
                            .count()
                            == 1
                    {
                        actions.push(GameAction::Transfer(member.id, member.name.clone()));
                        actions.push(GameAction::Expel(member.id, member.name.clone()));
                    }
                }
            }
        }
        actions
    }

    pub(crate) fn same_session(&self, other: &Self) -> bool {
        self.own == other.own
            && self.session == other.session
            && self.pid == other.pid
            && self.generation == other.generation
    }

    fn allows(&self, before: &Self, action: &GameAction) -> bool {
        if !self.same_session(before) || self.dead != before.dead {
            return false;
        }
        if matches!(action, GameAction::Town) {
            return self.dead;
        }
        super::team::same_roster(before, self)
            && match action {
                GameAction::Invite(id, name) => self.may_invite(*id, name),
                _ => self.choices().contains(action),
            }
    }
}

pub(super) struct Pending {
    before: Heartbeat,
    action: GameAction,
    requested: Instant,
    sent: Option<Instant>,
    solo_since: Option<Instant>,
    permit: Option<super::assembly::Permit>,
}

impl Pending {
    fn confirmed(&mut self, current: &Heartbeat, sent: Instant) -> bool {
        if current.at <= sent {
            return false;
        }
        if current.party != Party::Solo {
            self.solo_since = None;
            return self.action.confirmed(&self.before, current);
        }
        // При передаче лидерства между очисткой и новым составом возможен временный Solo.
        match self.action {
            GameAction::Leave => {}
            GameAction::Expel(..)
                if matches!(
                    &self.before.party, Party::Active { members, .. } if members.len() == 2
                ) => {}
            _ => return self.action.confirmed(&self.before, current),
        }
        let first = *self.solo_since.get_or_insert(current.at);
        current.at.saturating_duration_since(first) >= Duration::from_secs(1)
    }
}

impl Watch {
    pub fn context_busy(&self) -> bool {
        self.context.lock().unwrap().is_some()
    }

    pub fn can_act(&self) -> bool {
        !self.cancel.load(Ordering::Acquire)
            && !self.paused.load(Ordering::Acquire)
            && !self.disconnected.load(Ordering::Acquire)
            && !self.recovering.load(Ordering::Acquire)
            && !self.step_busy.load(Ordering::Acquire)
    }

    pub fn request_context(&self, before: Heartbeat, action: GameAction) -> bool {
        self.enqueue(before, action, None)
    }

    pub(super) fn enqueue(
        &self,
        before: Heartbeat,
        action: GameAction,
        permit: Option<super::assembly::Permit>,
    ) -> bool {
        let mut slot = self.context.lock().unwrap();
        let now = Instant::now();
        if slot.is_some()
            || !self.can_act()
            || matches!(action, GameAction::Invite(..)) != permit.is_some()
            || !before.allows(&before, &action)
            || !self.latest().is_some_and(|h| {
                now.saturating_duration_since(h.at) < Duration::from_secs(3)
                    && h.allows(&before, &action)
            })
        {
            return false;
        }
        *self.action.lock().unwrap() = format!("{} · проверка состояния", action.label());
        *slot = Some(Pending {
            before,
            action,
            requested: now,
            sent: None,
            solo_since: None,
            permit,
        });
        true
    }

    pub fn finish_context(&self, result: &str) {
        if let Some(pending) = self.context.lock().unwrap().take() {
            *self.action.lock().unwrap() = format!("{} · {result}", pending.action.label());
        }
    }

    pub fn context_tick(&self, h: &Heartbeat, now: Instant) -> Option<GameAction> {
        let mut slot = self.context.lock().unwrap();
        let pending = slot.as_mut()?;
        let result = if !h.same_session(&pending.before) {
            "Сессия изменилась. Результат не подтверждён."
        } else if let Some(sent) = pending.sent {
            if now.saturating_duration_since(sent) >= Duration::from_secs(15) {
                self.refresh_party.store(true, Ordering::Release);
                "ERR-IG-025: результат не подтверждён за 15 с. Повтора нет."
            } else if pending.confirmed(h, sent) {
                "Подтверждено."
            } else {
                return None;
            }
        } else if now.saturating_duration_since(pending.requested) >= Duration::from_secs(3)
            || !self.can_act()
            || !h.allows(&pending.before, &pending.action)
        {
            "Состояние изменилось. Команда отменена."
        } else if h.at < pending.requested {
            // Дождаться снимка, запрос которого начался после выбора команды.
            return None;
        } else if pending.permit.as_ref().is_some_and(|p| !p.take(now)) {
            "Автоприглашение отменено. Изменились настройки или состояние участника."
        } else {
            pending.sent = Some(now);
            *self.action.lock().unwrap() =
                format!("{} · ожидаем подтверждение", pending.action.label());
            return Some(pending.action.clone());
        };
        *self.action.lock().unwrap() = format!("{} · {result}", pending.action.label());
        *slot = None;
        None
    }
}
