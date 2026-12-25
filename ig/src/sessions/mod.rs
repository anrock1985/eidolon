//! У каждой попытки собственный почтовый ящик. Завершившийся исполнитель
//! физически не может опубликовать результат в ящик следующего запуска.
use crate::profiles::Profile;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(crate) mod assembly;
mod context;
pub(crate) mod coordination;
pub(crate) mod movement;
pub(crate) mod team;
pub(crate) use context::GameAction;

/// Наблюдаемый экземпляр объекта в пределах текущей сессии и поколения мира.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Actor {
    pub id: u32,
    pub incarnation: u32,
    pub kind: u8,
}

/// Пары [текущее значение, максимум]. Нулевой максимум означает отсутствие шкалы.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Vitals {
    pub cp: [u32; 2],
    pub hp: [u32; 2],
    pub mp: [u32; 2],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub id: u32,
    pub name: String,
    pub dead: Option<bool>,
    pub vitals: Vitals,
    pub level: u32,
    pub class_id: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Party {
    #[default]
    Unknown,
    /// Начальный ответ IG до первого события группы. Отсутствие группы не подтверждено.
    InitialUnknown,
    Solo,
    Active {
        leader: u32,
        distribution: u32,
        members: Vec<Member>,
    },
}

#[derive(Clone, Debug)]
pub struct Heartbeat {
    pub at: Instant,
    pub pid: u32,
    pub session: u32,
    pub generation: u32,
    pub own: u32,
    pub dead: bool,
    pub vitals: Vitals,
    pub class_id: Option<u32>,
    pub party: Party,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Idle,
    Starting,
    Login,
    Selecting,
    Entering,
    Online,
    Stale,
    Stopping,
    Stopped,
    Failed,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Не запущен",
            Self::Starting => "Запуск · Подключение",
            Self::Login => "Авторизация · Подключён",
            Self::Selecting => "Выбор персонажа · Подключён",
            Self::Entering => "Проверка мира · Подключён",
            Self::Online => "В мире · Подключён",
            Self::Stale => "Ожидание · Проверка связи",
            Self::Stopping => "Остановка · Закрытие клиента",
            Self::Stopped => "Остановлен · Отключён",
            Self::Failed => "Ошибка · Нет связи",
        }
    }
}

#[derive(Default)]
pub struct Watch {
    pub cancel: Arc<AtomicBool>,
    pub create: AtomicBool,
    pub published: std::sync::atomic::AtomicU64,
    pub paused: AtomicBool,
    pub step_requested: AtomicBool,
    pub step_busy: AtomicBool,
    context: Mutex<Option<context::Pending>>,
    pub(crate) team: Mutex<team::Team>,
    pub(crate) refresh_party: AtomicBool,
    pub(crate) party_actions: AtomicBool,
    pub(crate) invite_policy: Mutex<crate::profiles::party::Settings>,
    pub recovering: AtomicBool,
    pub action: Mutex<String>,
    pub scene: Mutex<String>,
    phase: Mutex<Option<(Instant, State)>>,
    last: Mutex<Option<Heartbeat>>,
    monitoring: std::sync::OnceLock<Instant>,
    pub uncertain: AtomicBool,
    pub disconnected: AtomicBool,
}

impl Watch {
    pub fn login_phase(&self, phase: u8) {
        let state = match phase {
            1 => State::Login,
            2 => State::Selecting,
            3 => State::Entering,
            _ => State::Starting,
        };
        *self.phase.lock().unwrap() = Some((Instant::now(), state));
    }

    #[cfg(test)]
    pub fn request_step(&self) -> bool {
        let context = self.context.lock().unwrap();
        if context.is_some()
            || self.team.lock().unwrap().active()
            || self.cancel.load(Ordering::Acquire)
            || self.paused.load(Ordering::Acquire)
            || self.recovering.load(Ordering::Acquire)
            || !self.has_sample()
            || self.step_busy.swap(true, Ordering::AcqRel)
        {
            return false;
        }
        *self.action.lock().unwrap() = "Шаг запрошен. Сверяем позицию.".into();
        self.step_requested.store(true, Ordering::Release);
        true
    }

    pub fn finish_step(&self, result: String) {
        *self.action.lock().unwrap() = result;
        self.step_requested.store(false, Ordering::Release);
        self.step_busy.store(false, Ordering::Release);
    }

    pub fn begin_monitoring(&self) {
        self.monitoring.get_or_init(Instant::now);
    }

    pub fn report(&self, value: Heartbeat) {
        *self.last.lock().unwrap() = Some(value);
        self.published.fetch_add(1, Ordering::Release);
    }

    pub fn latest(&self) -> Option<Heartbeat> {
        self.last.lock().unwrap().clone()
    }

    /// Идентификатор для сопоставления строк. Не подтверждает присутствие в мире.
    pub fn last_character_id(&self) -> Option<u32> {
        self.last.lock().unwrap().as_ref().map(|sample| sample.own)
    }

    pub fn has_sample(&self) -> bool {
        self.last.lock().unwrap().is_some()
    }

    pub fn timed_out(&self, now: Instant) -> bool {
        self.last
            .lock()
            .unwrap()
            .as_ref()
            .map(|last| last.at)
            .or_else(|| self.monitoring.get().copied())
            .is_some_and(|at| now.saturating_duration_since(at) >= Duration::from_secs(15))
    }

    pub fn stop(&self) {
        self.cancel.store(true, Ordering::Release);
    }
}

pub struct Attempt {
    pub profile: Profile,
    pub watch: Arc<Watch>,
    pub directory: std::path::PathBuf,
    pub result: Option<Result<(), String>>,
}

impl Attempt {
    pub fn snapshot(&self, now: Instant) -> (State, Option<Heartbeat>) {
        if let Some(result) = &self.result {
            return (
                if result.is_ok() {
                    State::Stopped
                } else {
                    State::Failed
                },
                None,
            );
        }
        if self.watch.disconnected.load(Ordering::Acquire) {
            return (State::Failed, None);
        }
        if self.watch.cancel.load(Ordering::Acquire) {
            return (State::Stopping, None);
        }
        if self.watch.recovering.load(Ordering::Acquire) {
            return (State::Stale, None);
        }
        match self.watch.latest() {
            None => match *self.watch.phase.lock().unwrap() {
                Some((at, _)) if now.saturating_duration_since(at) >= Duration::from_secs(3) => {
                    (State::Stale, None)
                }
                Some((_, state)) => (state, None),
                None => (State::Starting, None),
            },
            Some(last) if now.saturating_duration_since(last.at) >= Duration::from_secs(3) => {
                (State::Stale, None)
            }
            Some(last) => (State::Online, Some(last)),
        }
    }

    pub fn busy(&self) -> bool {
        self.result.is_none() || self.watch.uncertain.load(Ordering::Acquire)
    }
}

#[derive(Default)]
pub struct Registry(pub HashMap<i64, Attempt>);

impl Registry {
    pub fn busy(&self, profile: &Profile) -> bool {
        self.0.values().any(|a| {
            a.busy()
                && (a.profile.id == profile.id
                    || (a.profile.world == profile.world && a.profile.account == profile.account))
        })
    }

    pub fn reserve(
        &mut self,
        profile: &Profile,
        directory: std::path::PathBuf,
    ) -> Result<Arc<Watch>, String> {
        if self.busy(profile) {
            return Err(
                "ERR-IG-022: аккаунт в этом мире занят или завершение не подтверждено.".into(),
            );
        }
        let watch = Arc::new(Watch::default());
        self.0.insert(
            profile.id,
            Attempt {
                profile: profile.clone(),
                watch: watch.clone(),
                directory,
                result: None,
            },
        );
        Ok(watch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::{Store, LEGACY};
    #[test]
    fn reservations_are_scoped_and_old_heartbeats_cannot_revive_a_new_attempt() {
        let mut store = Store::open(":memory:".as_ref()).unwrap();
        store.save(None, LEGACY, "One").unwrap();
        store.save(None, LEGACY, "Two").unwrap();
        let other = store.new_key().unwrap();
        store.save(None, &other, "Three").unwrap();
        let p = store.list().unwrap();
        let mut registry = Registry::default();
        let first = registry.reserve(&p[0], Default::default()).unwrap();
        assert!(registry.reserve(&p[1], Default::default()).is_err());
        let second = registry.reserve(&p[2], Default::default()).unwrap();
        let now = Instant::now();
        let sample = Heartbeat {
            at: now,
            session: 1,
            pid: 2,
            generation: 3,
            own: 4,
            dead: false,
            vitals: Vitals::default(),
            class_id: None,
            party: Party::Solo,
        };
        assert!(!first.has_sample());
        assert!(!first.create.load(Ordering::Acquire));
        assert!(!first.request_step());
        first.login_phase(2);
        assert_eq!(registry.0[&p[0].id].snapshot(now).0, State::Selecting);
        first.report(sample.clone());
        assert!(first.request_step());
        assert!(!first.request_step());
        first.finish_step("Готово".into());
        first.paused.store(true, Ordering::Release);
        assert!(!first.request_step());
        assert!(first.has_sample());
        let entry = &registry.0[&p[0].id];
        assert_eq!(entry.snapshot(now).0, State::Online);
        assert_eq!(entry.snapshot(now + Duration::from_secs(3)).0, State::Stale);
        assert!(first.timed_out(now + Duration::from_secs(15)));
        first.disconnected.store(true, Ordering::Release);
        assert_eq!(entry.snapshot(now).0, State::Failed);
        first.disconnected.store(false, Ordering::Release);
        first.stop();
        assert_eq!(entry.snapshot(now).0, State::Stopping);
        assert_eq!(first.last_character_id(), Some(4));
        assert!(!second.cancel.load(Ordering::Acquire));
        registry.0.get_mut(&p[0].id).unwrap().result = Some(Ok(()));
        first.uncertain.store(true, Ordering::Release);
        assert!(registry.busy(&p[1]));
        first.uncertain.store(false, Ordering::Release);
        registry.reserve(&p[0], Default::default()).unwrap();
        first.report(sample);
        assert_eq!(registry.0[&p[0].id].snapshot(now).0, State::Starting);
        assert_eq!(registry.0[&p[0].id].watch.last_character_id(), None);
        assert_eq!(State::Failed.label(), "Ошибка · Нет связи");
    }
}
