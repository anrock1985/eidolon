//! Управляемый выбор через публичный API IG. После отправки создания
//! повторная потеря связи может остановить проверку, но не повторить команду.
use super::live_state::{
    character_state, request_with_events, session_state, status_hint, Character, CharacterState,
};
use super::protocol::{put_string, take, take_string, Session, INVALID_FRAME, SESSION_EVENT};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(200);
const ROSTER_TIMEOUT: Duration = Duration::from_secs(20);
const SELECTION_TIMEOUT: Duration = Duration::from_secs(45);
const SELECT_DELAYS_MS: [u64; 5] = [500, 1000, 2000, 4000, 5000];
const LS_SLOT_LIMIT: usize = 7;

fn creation_error(reason: u32) -> String {
    // Типовые значения Interlude. Конкретный сервер может менять их смысл.
    let hint = match reason {
        0 => "общая ошибка создания. Проверьте список персонажей и доступность создания в этом мире.",
        1 => "достигнут лимит персонажей. Выберите существующего персонажа.",
        2 => "имя уже занято. Если нужного персонажа нет в списке, выберите другое имя.",
        3 => "имя слишком длинное. Укажите не более 16 символов.",
        4 => "недопустимое имя. Проверьте разрешённые символы и ограничения сервера.",
        5 => "создание персонажей в этом мире запрещено. Уточните правила сервера.",
        6 => "ограничено создание в новом мире. Проверьте, разрешён ли аккаунту выбор другого мира.",
        _ => "неизвестный код отказа. Сохраните журнал и уточните значение кода у администратора сервера.",
    };
    format!("ERR-IG-022: сервер отказал в создании персонажа, reason={reason}. Возможная причина — {hint}")
}

fn check_creation_slots(entries: &[Character], required: &str) -> Result<(), String> {
    if entries.len() >= LS_SLOT_LIMIT {
        return Err(format!(
            "ERR-IG-022: невозможно создать персонажа. Заняты все слоты профиля LS ({} из {LS_SLOT_LIMIT}). Выберите существующего персонажа.",
            entries.len()
        ));
    }
    if required.is_empty() {
        return Ok(());
    }
    if entries.is_empty() {
        return Err(format!(
            "ERR-IG-022: список пуст. Сценарий 302 требует аккаунт с персонажем {required}."
        ));
    }
    if !entries
        .iter()
        .any(|entry| entry.name.eq_ignore_ascii_case(required))
    {
        return Err(format!(
            "ERR-IG-022: в списке нет обязательного персонажа {required}. Проверьте аккаунт и мир."
        ));
    }
    Ok(())
}

#[test]
fn refusal_keeps_the_original_reason_even_for_unknown_codes() {
    for (reason, hint) in [
        (0, "общая ошибка"),
        (1, "лимит"),
        (2, "уже занято"),
        (3, "16 символов"),
        (4, "недопустимое имя"),
        (5, "запрещено"),
        (6, "новом мире"),
        (7, "неизвестный"),
        (u32::MAX, "неизвестный"),
    ] {
        let message = creation_error(reason);
        assert!(message.contains(&format!("reason={reason}.")));
        assert!(message.contains(hint));
    }
    for status in 1..=7 {
        assert!(status_hint(status).starts_with(&format!("ERR-GL-10{status}")));
    }
    assert!(status_hint(8).contains("Неизвестный"));
}

#[test]
fn creation_checks_the_profile_before_sending() {
    let mut entries = Vec::new();
    check_creation_slots(&entries, "").unwrap();
    assert!(check_creation_slots(&entries, "Pawn")
        .unwrap_err()
        .contains("пуст"));
    for slot in 0..7 {
        entries.push(Character {
            slot,
            id: slot + 1,
            name: format!("Hero{slot}"),
        });
        if slot == 0 {
            assert!(check_creation_slots(&entries, "Pawn")
                .unwrap_err()
                .contains("нет обязательного"));
            entries[0].name = "Pawn".into();
        }
        if slot < 6 {
            check_creation_slots(&entries, "Pawn").unwrap();
        }
    }
    assert!(check_creation_slots(&entries, "").is_err());
    assert!(check_creation_slots(&entries, "Pawn")
        .unwrap_err()
        .contains("7 из 7"));
}

#[test]
fn session_error_and_creation_refusal_with_the_same_number_are_distinct() {
    let mut choice = Choice {
        panel: None,
        session: &Session { id: 7, pid: 42 },
        cancelled: &AtomicBool::new(false),
        server: 1,
        name: "Hero",
        seq: 1,
        selecting: false,
        last_list_revision: None,
        list_returned: false,
        selected_id: None,
        in_game: false,
    };
    let mut event = 7u32.to_le_bytes().to_vec();
    event.extend(1u32.to_le_bytes());
    event.extend(5u16.to_le_bytes());
    event.push(0);
    event.extend(4u32.to_le_bytes());
    let refusal = choice.observe(SESSION_EVENT, &event).unwrap_err();
    assert_eq!(refusal, creation_error(4));
    event.push(0);
    assert_eq!(
        choice.observe(SESSION_EVENT, &event).unwrap_err(),
        INVALID_FRAME
    );

    let mut error = 7u32.to_le_bytes().to_vec();
    error.extend(2u32.to_le_bytes());
    error.extend(3u16.to_le_bytes());
    error.extend(4u32.to_le_bytes());
    put_string(&mut error, "ERR-GL-104").unwrap();
    let failure = choice.observe(SESSION_EVENT, &error).unwrap_err();
    assert!(failure.contains("ERR-GL-104"));
    assert!(!failure.contains("недопустимое имя"));
}

struct Choice<'a> {
    pub panel: Option<&'a crate::sessions::Watch>,
    session: &'a Session,
    cancelled: &'a AtomicBool,
    server: u8,
    name: &'a str,
    seq: u32,
    selecting: bool,
    last_list_revision: Option<u32>,
    list_returned: bool,
    selected_id: Option<u32>,
    in_game: bool,
}

impl Choice<'_> {
    fn observe(&mut self, kind: u16, mut bytes: &[u8]) -> Result<(), String> {
        if kind != SESSION_EVENT || u32::from_le_bytes(take(&mut bytes)?) != self.session.id {
            return Ok(());
        }
        let revision = u32::from_le_bytes(take(&mut bytes)?);
        match u16::from_le_bytes(take(&mut bytes)?) {
            1 => {
                let [phase] = take(&mut bytes)?;
                let reason = u32::from_le_bytes(take(&mut bytes)?);
                if phase == 4 || phase == 0 && reason != 0 || phase < 2 && self.selecting {
                    return Err(format!("ERR-IG-023: сессия завершена, причина {reason}"));
                }
                self.in_game |= phase == 3;
            }
            2 if u16::from_le_bytes(take(&mut bytes)?) == 24 => {
                let name = take_string(&mut bytes)?;
                let id = u32::from_le_bytes(take(&mut bytes)?);
                if !bytes.is_empty()
                    || !self.selecting
                    || id == 0
                    || self.selected_id.is_some_and(|previous| previous != id)
                    || !name.eq_ignore_ascii_case(self.name)
                {
                    return Err("ERR-IG-022: подтверждён другой персонаж".into());
                }
                self.selected_id = Some(id);
            }
            3 => {
                let status = u32::from_le_bytes(take(&mut bytes)?);
                return Err(format!(
                    "ERR-IG-022: ошибка входа IG, status={status}. {}",
                    status_hint(status)
                ));
            }
            4 => {
                // Событие разрешает пересмотреть выбор. Слот берём только из QueryCharacters.
                let count = usize::from(u16::from_le_bytes(take(&mut bytes)?));
                if count > LS_SLOT_LIMIT {
                    return Err(INVALID_FRAME.into());
                }
                for _ in 0..count {
                    take::<4>(&mut bytes)?;
                    take_string(&mut bytes)?;
                    take::<4>(&mut bytes)?;
                }
                if !bytes.is_empty() {
                    return Err(INVALID_FRAME.into());
                }
                if self.last_list_revision != Some(revision) {
                    self.last_list_revision = Some(revision);
                    self.list_returned =
                        self.selecting && self.selected_id.is_none() && !self.in_game;
                }
            }
            5 => {
                let [ok] = take(&mut bytes)?;
                let reason = u32::from_le_bytes(take(&mut bytes)?);
                if ok > 1 || !bytes.is_empty() {
                    return Err(INVALID_FRAME.into());
                }
                if ok == 0 {
                    return Err(creation_error(reason));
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
        self.check_cancelled()?;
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
        if let Some(panel) = self.panel {
            panel.login_phase(phase);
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
                let expected_present = find(&state, self.name).is_some();
                // Сохраняем и промежуточный ответ, и отказ до выхода из проверки.
                let result = match state.creation {
                    Some((ok, reason)) => {
                        format!("has_creation=true creation_ok={ok} creation_reason={reason}")
                    }
                    None => "has_creation=false".to_owned(),
                };
                record(&format!(
                    "event=roster_state session_id={} seq={} after_create={after_create} count={} found={expected_present} list_ready={} creation_pending={} {result}",
                    self.session.id, self.seq, state.entries.len(), state.ready, state.pending
                ))?;
                if let Some((false, reason)) = state.creation {
                    return Err(creation_error(reason));
                }
                if state.ready && !state.pending {
                    validate(&state.entries, record)?;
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
            let action = match kind {
                16 => "создать персонажа",
                17 => "выбрать персонажа",
                8 => "войти в мир",
                _ => "выполнить команду",
            };
            return Err(format!(
                "ERR-IG-022: не удалось {action}, команда {kind}, status={status}. {}",
                status_hint(status)
            ));
        }
        Ok(())
    }

    fn wait(&self, delay: Duration, deadline: Instant) -> Result<(), String> {
        let until = (Instant::now() + delay).min(deadline);
        while Instant::now() < until {
            self.check_cancelled()?;
            thread::sleep(
                until
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(50)),
            );
        }
        self.check_cancelled()
    }

    fn check_cancelled(&self) -> Result<(), String> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err("ERR-IG-025: выбор персонажа отменён оператором".into());
        }
        Ok(())
    }

    fn refresh_slot(
        &mut self,
        io: &mut (impl Read + Write),
        created: bool,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Option<(u32, u32)>, String> {
        let reply = self.request(io, 0x54, &self.session.id.to_le_bytes())?;
        if self.in_game || self.selected_id.is_some() {
            return Ok(None);
        }
        let state = character_state(&reply, self.session.id)?;
        if let Some((false, reason)) = state.creation {
            return Err(creation_error(reason));
        }
        if !state.ready || state.pending || created && state.creation.is_none() {
            return Err("ERR-IG-022: актуальный список перед выбором не подтверждён".into());
        }
        validate(&state.entries, record)?;
        let character =
            find(&state, self.name).ok_or("ERR-IG-022: персонаж исчез из списка перед выбором")?;
        Ok(Some((character.slot, character.id)))
    }

    fn select(
        &mut self,
        io: &mut (impl Read + Write),
        created: bool,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<bool, String> {
        let deadline = Instant::now() + SELECTION_TIMEOUT;
        let mut attempts = 0;
        let mut roster_id = None;
        let mut enter_sent = false;
        let mut next_delay = Some(SELECT_DELAYS_MS[0]);
        while Instant::now() < deadline {
            let scheduled = next_delay.take();
            if let Some(delay) = scheduled {
                record(&format!(
                    "event=character_select_wait attempt={} delay_ms={delay}",
                    attempts + 1
                ))?;
                self.wait(Duration::from_millis(delay), deadline)?;
            }
            // Вместе с ответами могут прийти запоздалые CharacterSelected и InGame.
            if Instant::now() >= deadline {
                break;
            }
            let phase = self.phase(io)?;
            if let (3, Some(id)) = (phase, self.selected_id) {
                return Ok(roster_id == Some(id));
            }
            if !matches!(phase, 2 | 3) {
                return Err("ERR-IG-023: стадия выбора изменилась во время входа".into());
            }
            self.in_game |= phase == 3;
            if scheduled.is_some() && !self.in_game && self.selected_id.is_none() {
                if let Some((slot, id)) = self.refresh_slot(io, created, record)? {
                    if Instant::now() >= deadline {
                        break;
                    }
                    self.list_returned = false;
                    self.selecting = true;
                    attempts += 1;
                    roster_id = Some(id);
                    record(&format!(
                        "event=character_select_requested attempt={attempts} slot={slot}"
                    ))?;
                    self.command(io, 17, &slot.to_le_bytes())?;
                    continue;
                }
            }
            if Instant::now() >= deadline {
                break;
            }
            if self.selected_id.is_some() && !self.in_game && !enter_sent {
                record("event=enter_world_requested")?;
                self.command(io, 8, &[])?;
                enter_sent = true;
                continue;
            }
            if self.list_returned && self.selected_id.is_none() && !self.in_game {
                record(&format!("event=character_list_returned attempt={attempts}"))?;
                next_delay = SELECT_DELAYS_MS.get(attempts).copied();
                if next_delay.is_none() {
                    return Err(
                        "ERR-IG-025: после пяти попыток выбора снова получен список персонажей"
                            .into(),
                    );
                }
                continue;
            }
            self.list_returned = false;
            self.wait(POLL, deadline)?;
        }
        Err("ERR-IG-025: выбор персонажа и вход в мир не подтверждены за 45 секунд".into())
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
    pub name: String,
    pub created: bool,
    pub recovered: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SlotPolicy {
    Existing,
    Recover,
    CreateNew,
    CreateIfMissing { required: &'static str },
}

pub(super) struct EntryRequest<'a> {
    pub panel: Option<&'a crate::sessions::Watch>,
    pub session: &'a Session,
    pub server: u8,
    pub name: &'a str,
    pub policy: SlotPolicy,
}

pub(super) fn enter<S: Read + Write>(
    mut io: S,
    request: EntryRequest<'_>,
    cancelled: &AtomicBool,
    reconnect: impl FnOnce() -> Result<S, String>,
    mut record: impl FnMut(&str) -> Result<(), String>,
) -> Result<(S, Selection), String> {
    let EntryRequest {
        panel,
        session,
        server,
        name,
        policy,
    } = request;
    let mut choice = Choice {
        panel,
        cancelled,
        session,
        server,
        name,
        seq: 100_000,
        selecting: false,
        last_list_revision: None,
        list_returned: false,
        selected_id: None,
        in_game: false,
    };
    let initial = choice.roster(&mut io, false, &mut record)?;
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
        if policy == SlotPolicy::CreateNew {
            return Err(
                "ERR-IG-022: имя уже есть в списке. Создание отменено. Выберите «Войти».".into(),
            );
        }
        if policy == SlotPolicy::Recover {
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
        let required = match policy {
            SlotPolicy::CreateIfMissing { required } => required,
            SlotPolicy::CreateNew => "",
            _ => {
                return Err(
                    "ERR-IG-022: персонажа профиля нет, создание в этом сценарии запрещено".into(),
                )
            }
        };
        check_creation_slots(&initial.entries, required)?;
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
    let matches_roster_id = choice.select(&mut io, existing.is_none(), &mut record)?;
    record(&format!(
        "event=character_entered session={} name_confirmed=true selection_matches_roster_id={}",
        session.id, matches_roster_id
    ))?;
    Ok((
        io,
        Selection {
            name: name.to_owned(),
            created: existing.is_none(),
            recovered,
        },
    ))
}
