//! Управляемый выбор через публичный API IG. После отправки создания
//! повторная потеря связи может остановить проверку, но не повторить команду.
use super::live_state::{
    character_state, request_with_events, session_state, Character, CharacterState,
};
use super::protocol::{put_string, take, take_string, Session, INVALID_FRAME, SESSION_EVENT};
use crate::release_login::Acceptance;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(200);
const ROSTER_TIMEOUT: Duration = Duration::from_secs(20);
const LS_SLOT_LIMIT: usize = 7;

struct Choice<'a> {
    session: &'a Session,
    cancelled: &'a AtomicBool,
    server: u8,
    case: Acceptance,
    seq: u32,
    selecting: Option<u32>,
    selected: bool,
    in_game: bool,
}

impl Choice<'_> {
    fn observe(&mut self, kind: u16, mut bytes: &[u8]) -> Result<(), String> {
        if kind != SESSION_EVENT || u32::from_le_bytes(take(&mut bytes)?) != self.session.id {
            return Ok(());
        }
        let _revision = take::<4>(&mut bytes)?;
        match u16::from_le_bytes(take(&mut bytes)?) {
            1 => {
                let [phase] = take(&mut bytes)?;
                let reason = u32::from_le_bytes(take(&mut bytes)?);
                if phase == 4 || phase == 0 && (reason != 0 || self.selecting.is_some()) {
                    return Err(format!("ERR-IG-023: сессия завершена, причина {reason}"));
                }
                self.in_game = phase == 3;
            }
            2 if u16::from_le_bytes(take(&mut bytes)?) == 24 => {
                let name = take_string(&mut bytes)?;
                let id = u32::from_le_bytes(take(&mut bytes)?);
                if !bytes.is_empty()
                    || self.selecting != Some(id)
                    || !name.eq_ignore_ascii_case(self.case.character())
                {
                    return Err("ERR-IG-022: подтверждён другой персонаж".into());
                }
                self.selected = true;
            }
            3 => {
                let status = u32::from_le_bytes(take(&mut bytes)?);
                return Err(format!("ERR-IG-022: ошибка входа IG, status={status}"));
            }
            5 => {
                let [ok] = take(&mut bytes)?;
                let reason = u32::from_le_bytes(take(&mut bytes)?);
                if ok != 1 {
                    return Err(format!("ERR-IG-022: отказ создания, reason={reason}"));
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn request(
        &mut self,
        io: &mut (impl Read + Write),
        kind: u16,
        payload: &[u8],
    ) -> Result<Vec<u8>, String> {
        // Оператор мог остановить вход, пока рабочий поток получал список.
        // Не ждём, пока основной поток закроет канал после очередного опроса.
        if self.cancelled.load(Ordering::Acquire) {
            return Err("ERR-IG-025: выбор персонажа отменён оператором".into());
        }
        self.seq += 1;
        request_with_events(io, kind, kind + 1, self.seq, payload, |ty, event| {
            self.observe(ty, event)
        })
    }

    fn phase(&mut self, io: &mut (impl Read + Write)) -> Result<u8, String> {
        let reply = self.request(io, 0x50, &[])?;
        let (phase, server) = session_state(&reply, self.session)?;
        if phase == 4 || (phase >= 2 && server != u32::from(self.server)) {
            return Err(format!(
                "ERR-IG-022: неожиданный мир или стадия, server={server} phase={phase}"
            ));
        }
        Ok(phase)
    }

    fn roster(
        &mut self,
        io: &mut (impl Read + Write),
        after_create: bool,
    ) -> Result<CharacterState, String> {
        let deadline = Instant::now()
            + if after_create {
                ROSTER_TIMEOUT
            } else {
                Duration::from_secs(300)
            };
        loop {
            let phase = self.phase(io)?;
            if phase == 2 {
                let reply = self.request(io, 0x54, &self.session.id.to_le_bytes())?;
                let state = character_state(&reply, self.session.id)?;
                if let Some((false, reason)) = state.creation {
                    return Err(format!("ERR-IG-022: создание отклонено, reason={reason}"));
                }
                if state.ready && !state.pending {
                    validate(&state.entries)?;
                    let expected_present = find(&state, self.case.character()).is_some();
                    if state.creation.is_some() && expected_present
                        || !after_create && state.creation.is_none()
                    {
                        return Ok(state);
                    }
                }
            } else if phase == 3 || after_create {
                return Err("ERR-IG-023: стадия выбора изменилась до сверки списка".into());
            }
            if Instant::now() >= deadline {
                return Err(
                    "ERR-IG-025: нет актуального списка или исхода создания, повтор запрещён"
                        .into(),
                );
            }
            thread::sleep(POLL);
        }
    }

    fn command(
        &mut self,
        io: &mut (impl Read + Write),
        kind: u16,
        fields: &[u8],
    ) -> Result<(), String> {
        let id = self.seq + 1;
        let mut payload = self.session.id.to_le_bytes().to_vec();
        payload.extend(id.to_le_bytes());
        payload.extend(kind.to_le_bytes());
        payload.extend(fields);
        let reply = self.request(io, 0x30, &payload)?;
        let mut fields = reply.as_slice();
        let session = u32::from_le_bytes(take(&mut fields)?);
        let command = u32::from_le_bytes(take(&mut fields)?);
        let status = u32::from_le_bytes(take(&mut fields)?);
        take_string(&mut fields)?;
        if !fields.is_empty() || session != self.session.id || command != id {
            return Err(INVALID_FRAME.into());
        }
        if status != 0 {
            return Err(format!("ERR-IG-022: отказ команды {kind}, status={status}"));
        }
        Ok(())
    }

    fn select(
        &mut self,
        io: &mut (impl Read + Write),
        character: &Character,
    ) -> Result<(), String> {
        self.selecting = Some(character.id);
        self.command(io, 17, &character.slot.to_le_bytes())?;
        let deadline = Instant::now() + Duration::from_secs(45);
        let mut enter_sent = false;
        loop {
            let phase = self.phase(io)?;
            if phase == 3 && self.selected {
                return Ok(());
            }
            if !matches!(phase, 2 | 3) || Instant::now() >= deadline {
                return Err("ERR-IG-025: выбор персонажа и вход в мир не подтверждены".into());
            }
            if self.selected && phase == 2 && !self.in_game && !enter_sent {
                self.command(io, 8, &[])?;
                enter_sent = true;
            }
            thread::sleep(POLL);
        }
    }
}

fn find<'a>(state: &'a CharacterState, name: &str) -> Option<&'a Character> {
    state
        .entries
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case(name))
}

fn validate(entries: &[Character]) -> Result<(), String> {
    if entries.len() > LS_SLOT_LIMIT {
        return Err("ERR-IG-022: список превышает лимит профиля LS".into());
    }
    for (index, entry) in entries.iter().enumerate() {
        if entry.id == 0
            || entry.name.is_empty()
            || entries[..index].iter().any(|other| {
                other.id == entry.id
                    || other.slot == entry.slot
                    || other.name.eq_ignore_ascii_case(&entry.name)
            })
        {
            return Err("ERR-IG-022: неполный или неоднозначный список персонажей".into());
        }
    }
    Ok(())
}

pub(super) struct Selection {
    pub id: u32,
    pub created: bool,
    pub recovered: bool,
}

pub(super) struct EntryRequest<'a> {
    pub session: &'a Session,
    pub server: u8,
    pub case: Acceptance,
    pub expected_id: Option<u32>,
}

pub(super) fn enter<S: Read + Write>(
    mut io: S,
    request: EntryRequest<'_>,
    cancelled: &AtomicBool,
    reconnect: impl FnOnce() -> Result<S, String>,
    mut record: impl FnMut(&str) -> Result<(), String>,
) -> Result<(S, Selection), String> {
    let EntryRequest {
        session,
        server,
        case,
        expected_id,
    } = request;
    let mut choice = Choice {
        cancelled,
        session,
        server,
        case,
        seq: 100_000,
        selecting: None,
        selected: false,
        in_game: false,
    };
    let initial = choice.roster(&mut io, false)?;
    let name = case.character();
    let existing = find(&initial, name);
    record(&format!(
        "event=initial_roster session={} count={} found={}",
        session.id,
        initial.entries.len(),
        existing.is_some()
    ))?;
    let refreshed;
    let mut recovered = false;
    let character = if let Some(entry) = existing {
        if case == Acceptance::Recover {
            drop(io);
            record("event=restore_requested reason=controlled_disconnect repeat_create=false")?;
            io = reconnect()?;
            refreshed = choice.roster(&mut io, false)?;
            recovered = true;
            find(&refreshed, name)
                .filter(|c| c.id == entry.id)
                .ok_or("ERR-IG-022: исходный ID не найден после восстановления")?
        } else {
            entry
        }
    } else {
        if case != Acceptance::Create {
            return Err(
                "ERR-IG-022: персонажа профиля нет, создание в этом сценарии запрещено".into(),
            );
        }
        if initial.entries.is_empty()
            || initial.entries.len() >= LS_SLOT_LIMIT
            || find(&initial, "Pawn").is_none()
        {
            return Err("ERR-IG-022: ожидается список с Pawn и свободным слотом".into());
        }
        let mut fields = Vec::new();
        put_string(&mut fields, name)?;
        // Профиль Interlude: человек, мужчина, воин, стандартная внешность.
        fields.extend([0u8; 24]);
        record("event=create_requested count=1")?;
        let sent = choice.command(&mut io, 16, &fields);
        // Проверяем потерю результата до чтения списка. Даже если событие
        // опередило CommandAck, решение принимает только новый QueryCharacters.
        if let Err(error) = sent {
            if !error.starts_with("ERR-IG-023:") {
                return Err(error);
            }
        }
        drop(io);
        record("event=restore_requested reason=after_create repeat_create=false")?;
        io = reconnect()?;
        recovered = true;
        refreshed = choice.roster(&mut io, true)?;
        let entry = find(&refreshed, name).ok_or("ERR-IG-022: персонажа нет после создания")?;
        if initial.entries.iter().any(|old| old.id == entry.id) {
            return Err("ERR-IG-022: новый персонаж получил уже известный ID".into());
        }
        entry
    };
    if expected_id.is_some_and(|id| id != character.id) {
        return Err("ERR-IG-022: ID при повторном входе изменился".into());
    }
    record(&format!(
        "event=character_choice slot={} character_id={} created={} recovered={recovered}",
        character.slot,
        character.id,
        existing.is_none()
    ))?;
    choice.select(&mut io, character)?;
    record(&format!(
        "event=character_entered session={} character_id={}",
        session.id, character.id
    ))?;
    Ok((
        io,
        Selection {
            id: character.id,
            created: existing.is_none(),
            recovered,
        },
    ))
}
