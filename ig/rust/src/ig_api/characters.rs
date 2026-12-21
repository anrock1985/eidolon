//! Управляемый выбор через публичный API IG. После отправки создания
//! повторная потеря связи может остановить проверку, но не повторить команду.
use super::live_state::{
    character_state, request_with_events, session_state, Character, CharacterState,
};
use super::protocol::{put_string, take, take_string, Session, INVALID_FRAME, SESSION_EVENT};
use crate::release_login::Acceptance;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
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
    selecting: bool,
    selected_id: Option<u32>,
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
                if phase == 4 || phase == 0 && (reason != 0 || self.selecting) {
                    return Err(format!("ERR-IG-023: сессия завершена, причина {reason}"));
                }
                self.in_game = phase == 3;
            }
            2 if u16::from_le_bytes(take(&mut bytes)?) == 24 => {
                let name = take_string(&mut bytes)?;
                let id = u32::from_le_bytes(take(&mut bytes)?);
                if !bytes.is_empty()
                    || !self.selecting
                    || id == 0
                    || self.selected_id.is_some_and(|previous| previous != id)
                    || !name.eq_ignore_ascii_case(self.case.character())
                {
                    return Err("ERR-IG-022: подтверждён другой персонаж".into());
                }
                self.selected_id = Some(id);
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
        record: &mut impl FnMut(&str) -> Result<(), String>,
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
                    validate(&state.entries, record)?;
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
    ) -> Result<u32, String> {
        self.selecting = true;
        self.command(io, 17, &character.slot.to_le_bytes())?;
        let deadline = Instant::now() + Duration::from_secs(45);
        let mut enter_sent = false;
        loop {
            let phase = self.phase(io)?;
            if let (3, Some(id)) = (phase, self.selected_id) {
                return Ok(id);
            }
            if !matches!(phase, 2 | 3) || Instant::now() >= deadline {
                return Err("ERR-IG-025: выбор персонажа и вход в мир не подтверждены".into());
            }
            if self.selected_id.is_some() && phase == 2 && !self.in_game && !enter_sent {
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

fn validate(
    entries: &[Character],
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    if entries.len() > LS_SLOT_LIMIT {
        record(&format!(
            "event=roster_checked count={} result=slot_limit",
            entries.len()
        ))?;
        return Err("ERR-IG-022: список превышает лимит профиля LS".into());
    }
    // В списке LS у разных слотов бывает один object_id. Выбираем по имени,
    // а для сравнения входов используем только подтверждённый объект мира.
    let mut distinct_ids = 0;
    let mut problem = None;
    for (index, entry) in entries.iter().enumerate() {
        let previous = &entries[..index];
        if !previous.iter().any(|other| other.id == entry.id) {
            distinct_ids += 1;
        }
        if entry.id == 0 {
            problem.get_or_insert("zero_id");
        } else if entry.name.trim().is_empty() {
            problem.get_or_insert("empty_name");
        } else if previous.iter().any(|other| other.slot == entry.slot) {
            problem.get_or_insert("duplicate_slot");
        } else if previous
            .iter()
            .any(|other| other.name.eq_ignore_ascii_case(&entry.name))
        {
            problem.get_or_insert("duplicate_name");
        }
    }
    record(&format!(
        "event=roster_checked count={} distinct_ids={distinct_ids} result={}",
        entries.len(),
        problem.unwrap_or("ok")
    ))?;
    if let Some(reason) = problem {
        return Err(format!(
            "ERR-IG-022: неполный или неоднозначный список персонажей, reason={reason}"
        ));
    }
    Ok(())
}

pub(super) struct Selection {
    pub created: bool,
    pub recovered: bool,
}

fn identity_path(directory: &Path) -> Result<PathBuf, String> {
    Ok(directory
        .parent()
        .ok_or("ERR-IG-024: нет каталога журналов")?
        .join(format!("ls-{}.id", Acceptance::Create.character())))
}

pub(super) fn read_world_id(directory: &Path) -> Result<u32, String> {
    // В 0.2.100 файл содержал число из списка. Оно не подтверждает ID мира.
    let value = std::fs::read_to_string(identity_path(directory)?)
        .map_err(|_| "ERR-IG-022: нет подтверждённого ID мира из пункта 302")?;
    value
        .trim()
        .strip_prefix("world_id=")
        .and_then(|id| id.parse().ok())
        .filter(|&id| id != 0)
        .ok_or_else(|| "ERR-IG-022: устаревший или неверный ID мира из пункта 302".into())
}

impl Selection {
    // Вызывается после проверки сервера, сессии и имени в снимке InGame.
    pub(super) fn verify_world_id(
        &self,
        directory: &Path,
        world_id: u32,
        expected: Option<u32>,
    ) -> Result<(), String> {
        if world_id == 0 || expected.is_some_and(|id| id != world_id) {
            return Err("ERR-IG-022: ID персонажа в мире не подтверждён".into());
        }
        if self.created {
            std::fs::write(identity_path(directory)?, format!("world_id={world_id}\n"))
                .map_err(|error| format!("ERR-IG-024: не сохранён ID персонажа: {error}"))?;
        }
        Ok(())
    }
}

pub(super) struct EntryRequest<'a> {
    pub session: &'a Session,
    pub server: u8,
    pub case: Acceptance,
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
    } = request;
    let mut choice = Choice {
        cancelled,
        session,
        server,
        case,
        seq: 100_000,
        selecting: false,
        selected_id: None,
        in_game: false,
    };
    let initial = choice.roster(&mut io, false, &mut record)?;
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
            refreshed = choice.roster(&mut io, false, &mut record)?;
            recovered = true;
            find(&refreshed, name).ok_or("ERR-IG-022: персонаж не найден после восстановления")?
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
        refreshed = choice.roster(&mut io, true, &mut record)?;
        find(&refreshed, name).ok_or("ERR-IG-022: персонажа нет после создания")?
    };
    record(&format!(
        "event=character_choice slot={} created={} recovered={recovered}",
        character.slot,
        existing.is_none()
    ))?;
    let selected_id = choice.select(&mut io, character)?;
    record(&format!(
        "event=character_entered session={} name_confirmed=true selection_matches_roster_id={}",
        session.id,
        selected_id == character.id
    ))?;
    Ok((
        io,
        Selection {
            created: existing.is_none(),
            recovered,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeat_requires_the_world_id_from_creation_and_never_overwrites_it() {
        let root = crate::run_log::create_run_directory(&std::env::temp_dir(), "world-id").unwrap();
        let attempt = root.join("stage1-login-302");
        let marker = identity_path(&attempt).unwrap();
        for invalid in ["77", "world_id=0", "world_id=bad"] {
            std::fs::write(&marker, invalid).unwrap();
            assert!(read_world_id(&attempt).is_err());
        }
        let creation = Selection {
            created: true,
            recovered: true,
        };
        creation.verify_world_id(&attempt, 120, None).unwrap();
        let expected = read_world_id(&attempt).unwrap();
        assert_eq!(expected, 120);

        let repeat = Selection {
            created: false,
            recovered: false,
        };
        repeat
            .verify_world_id(&attempt, 120, Some(expected))
            .unwrap();
        assert!(repeat
            .verify_world_id(&attempt, 77, Some(expected))
            .is_err());
        assert_eq!(read_world_id(&attempt).unwrap(), expected);
        std::fs::remove_dir_all(root).unwrap();
    }
}
