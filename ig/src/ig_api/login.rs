//! Вход через API IG от запуска клиента до проверенного снимка мира.
//! На каждую попытку нужен новый запрос. Транспорт и действия после входа выбирает вызывающий код.
use super::characters::{self, EntryRequest, Selection, SlotPolicy};
use super::live_state::{self, WorldFormat, WorldSnapshot};
use super::protocol::{self, HelloAck, Session};
use super::Backend;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

const AGENT_CAP_CREATE_CHARACTER: u32 = 0x0040;
const LOGIN_RECHECK: Duration = Duration::from_secs(121);

struct Target {
    server: u8,
    name: String,
    selection: Option<SlotPolicy>,
}

pub(super) struct Login {
    payload: Vec<u8>,
    target: Option<Target>,
}

pub(super) struct Control<'a> {
    pub panel: Option<&'a crate::sessions::Watch>,
    pub cancelled: &'a AtomicBool,
    pub launched_session: &'a AtomicU32,
}

pub(super) struct Outcome<S> {
    pub stream: S,
    pub agent: HelloAck,
    pub session: Session,
    pub snapshot: Option<WorldSnapshot>,
    pub selection: Option<Selection>,
}

impl<S: Read + Write> Outcome<S> {
    fn verify_login_phase(
        &mut self,
        seq: u32,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        let (phase, _) = live_state::query_session(&mut self.stream, &self.session, seq, record)?;
        let name = protocol::phase_name(phase);
        record(&format!(
            "event=launch_phase session_id={} pid={} phase={name} phase_code={phase} source=ListSessionsAck",
            self.session.id, self.session.pid
        ))?;
        if phase != 1 {
            return Err(format!(
                "ERR-IG-022: без автовхода ожидалась стадия Login, получена {name}"
            ));
        }
        Ok(())
    }

    // Только пункт 6. Проверяем ту же сессию за пределами 120 секунд автовхода.
    pub(super) fn recheck_login_phase(
        &mut self,
        started: Instant,
        cancelled: &AtomicBool,
        mut record: impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        while !cancelled.load(Ordering::Acquire) {
            let remaining = LOGIN_RECHECK.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                self.verify_login_phase(4, &mut record)?;
                return record(&format!(
                    "event=login_phase_retained session_id={} pid={} waited_ms={}",
                    self.session.id,
                    self.session.pid,
                    started.elapsed().as_millis()
                ));
            }
            std::thread::sleep(remaining.min(Duration::from_millis(100)));
        }
        Err("ERR-IG-025: повторная сверка стадии отменена оператором".into())
    }
}

impl Login {
    pub(super) fn prepare(
        game_path: &str,
        backend: Backend,
        server: u8,
        name: &str,
        credentials: Option<(&str, &str)>,
        log_dir: &str,
        selection: Option<SlotPolicy>,
    ) -> Result<Self, String> {
        if selection.is_some() && (credentials.is_none() || name.trim().is_empty()) {
            return Err("ERR-IG-001: для выбора слота нужны учётная запись и имя персонажа".into());
        }
        let payload = protocol::launch_payload(
            game_path,
            backend,
            server,
            name,
            credentials,
            log_dir,
            selection.is_none(),
        )?;
        let target = credentials.map(|_| Target {
            server,
            name: name.to_owned(),
            selection,
        });
        Ok(Self { payload, target })
    }

    pub(super) fn server(&self) -> Option<u8> {
        self.target.as_ref().map(|target| target.server)
    }

    pub(super) fn run<S: Read + Write>(
        self,
        mut stream: S,
        agent: HelloAck,
        format: WorldFormat,
        control: Control<'_>,
        reconnect: impl FnOnce() -> Result<(S, HelloAck), String>,
        mut record: impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Outcome<S>, String> {
        let selection = self.target.as_ref().and_then(|target| target.selection);
        if selection.is_some() && agent.capabilities & AGENT_CAP_CREATE_CHARACTER == 0 {
            return Err("ERR-IG-032: нет AGENT_CAP_CREATE_CHARACTER для выбора слота".into());
        }
        if control.cancelled.load(Ordering::Acquire) {
            return Err("ERR-IG-025: запуск отменён оператором".into());
        }
        // Тот же режим определяет флаги LaunchClient и владельца ожидания InGame.
        let (agent, session) = protocol::launch_and_login(
            &mut stream,
            agent,
            self.payload,
            self.target.is_some() && selection.is_none(),
            |id| control.launched_session.store(id, Ordering::Release),
            &mut record,
        )?;
        let mut outcome = Outcome {
            stream,
            agent,
            session,
            snapshot: None,
            selection: None,
        };
        let Some(target) = self.target else {
            if control.cancelled.load(Ordering::Acquire) {
                return Err("ERR-IG-025: запуск отменён оператором".into());
            }
            // LaunchAck подтверждает запуск, но сам по себе не доказывает стадию Login.
            outcome.verify_login_phase(3, &mut record)?;
            return Ok(outcome);
        };
        if let Some(policy) = target.selection {
            let (restored, chosen) = characters::enter(
                outcome.stream,
                EntryRequest {
                    panel: control.panel,
                    session: &outcome.session,
                    server: target.server,
                    name: &target.name,
                    policy,
                },
                control.cancelled,
                || {
                    let (channel, hello) = reconnect()?;
                    if hello.version != outcome.agent.version
                        || hello.capabilities != outcome.agent.capabilities
                    {
                        return Err("ERR-IG-027: изменился профиль API IG после обрыва".into());
                    }
                    Ok(channel)
                },
                &mut record,
            )?;
            outcome.stream = restored;
            outcome.selection = Some(chosen);
        }
        if control.cancelled.load(Ordering::Acquire) {
            return Err("ERR-IG-025: вход отменён оператором".into());
        }
        let world = live_state::verify_in_game(
            &mut outcome.stream,
            &outcome.session,
            target.server,
            &target.name,
            format,
            &mut record,
        )?;
        #[cfg(windows)]
        if !cfg!(test) && !control.cancelled.load(Ordering::Acquire) {
            let pid = outcome.session.pid;
            let result = crate::launch::set_character_title(pid, &world.own_name);
            let failure = if result == "confirmed" {
                ""
            } else {
                " code=ERR-IG-006"
            };
            record(&format!(
                "event=client_title pid={pid} result={result}{failure}"
            ))?;
        }
        outcome.snapshot = Some(world);
        Ok(outcome)
    }
}
