//! Команды из меню привязаны к снимку при открытии и проверяются ещё раз перед отправкой.
use super::{Heartbeat, Party, Watch};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GameAction {
    Town,
    Leave,
    Transfer(u32, String),
    Expel(u32, String),
}

impl GameAction {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Town => "town",
            Self::Leave => "leave",
            Self::Transfer(..) => "transfer",
            Self::Expel(..) => "expel",
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Town => "Возродиться в городе".into(),
            Self::Leave => "Выйти из группы".into(),
            Self::Transfer(_, name) => format!("Передать лидерство — {name}"),
            Self::Expel(_, name) => format!("Исключить из группы — {name}"),
        }
    }

    fn confirmed(&self, current: &Heartbeat) -> bool {
        match (self, &current.party) {
            (Self::Town, _) => !current.dead,
            (Self::Leave | Self::Expel(..), Party::Solo) => true,
            (Self::Transfer(id, _), Party::Active { leader, .. }) => id == leader,
            (Self::Expel(id, _), Party::Active { members, .. }) => {
                !members.iter().any(|m| m.id == *id)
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
            if self.own == *leader && !self.dead {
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

    fn same_session(&self, other: &Self) -> bool {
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
        let Party::Active {
            members, leader, ..
        } = &self.party
        else {
            return false;
        };
        let Party::Active {
            members: old,
            leader: prior,
            ..
        } = &before.party
        else {
            return false;
        };
        leader == prior
            && members.iter().map(|m| m.id).eq(old.iter().map(|m| m.id))
            && self.choices().contains(action)
    }
}

pub(super) struct Pending {
    before: Heartbeat,
    action: GameAction,
    requested: Instant,
    sent: Option<Instant>,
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
        let mut slot = self.context.lock().unwrap();
        let now = Instant::now();
        if slot.is_some()
            || !self.can_act()
            || !before.choices().contains(&action)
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
            if pending.action.confirmed(h) {
                "Подтверждено."
            } else if now.saturating_duration_since(sent) >= Duration::from_secs(15) {
                "ERR-IG-025: результат не подтверждён за 15 с. Повтора нет."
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
