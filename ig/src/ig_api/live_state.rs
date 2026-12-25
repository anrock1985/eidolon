use super::protocol::{
    error_status, read_frame, take, take_string, write_frame, Session, ERROR, INVALID_FRAME,
    SESSION_EVENT,
};
use crate::sessions::Vitals;
use std::io::{Read, Write};

const AGENT_CAP_SUMMON_KIND: u32 = 0x1000;
const AGENT_CAP_TARGETED_ACTIONS: u32 = 0x40000;
const CLIENT_FLAG_TARGETED_ACTIONS: u32 = 0x0080;
pub(super) const CLIENT_FLAG_SUMMON_KIND: u32 = 0x0004;

#[derive(Clone, Copy, Default)]
pub(super) struct WorldFormat {
    pub doors_revision: bool,
    pub summon_kind: bool,
    pub cp_class: bool,
    pub position: bool,
    pub targeted_actions: bool,
}

impl WorldFormat {
    // Расширения панели включаем только после входа и повторного Hello.
    pub(super) fn panel(mut self, caps: u32) -> Self {
        self.cp_class = caps & 0x4000 != 0;
        self.position = caps & 0x8000 != 0;
        // Без incarnation приложение не может отличить новый объект с тем же ID.
        self.targeted_actions = self.position && caps & AGENT_CAP_TARGETED_ACTIONS != 0;
        self
    }

    pub(super) fn flags(self) -> u32 {
        let mut flags = if self.doors_revision { 3 } else { 0 };
        if self.summon_kind {
            flags |= CLIENT_FLAG_SUMMON_KIND;
        }
        if self.cp_class {
            flags |= 0x10;
        }
        if self.position {
            flags |= 0x20;
        }
        if self.targeted_actions {
            flags |= CLIENT_FLAG_TARGETED_ACTIONS;
        }
        flags
    }

    pub(super) fn negotiated(doors_revision: bool, capabilities: u32) -> Self {
        Self {
            doors_revision,
            summon_kind: capabilities & AGENT_CAP_SUMMON_KIND != 0,
            ..Self::default()
        }
    }
}

pub(super) fn negotiate_world(
    stream: &mut (impl Read + Write),
    door_flags: u32,
    mut record: impl FnMut(&str) -> Result<(), String>,
) -> Result<super::protocol::HelloAck, String> {
    use super::protocol::handshake;

    let first = handshake(stream, door_flags, &mut record)?;
    if first.capabilities & AGENT_CAP_SUMMON_KIND == 0 {
        return Ok(first);
    }
    // Повторный Hello заменяет все флаги, включая подписку на двери.
    let flags = door_flags | CLIENT_FLAG_SUMMON_KIND;
    let confirmed = handshake(stream, flags, record)?;
    if confirmed.capabilities & AGENT_CAP_SUMMON_KIND == 0 {
        return Err("ERR-IG-023: сервис IG изменил формат Actor при согласовании".into());
    }
    Ok(confirmed)
}

pub(super) fn verify_in_game(
    stream: &mut (impl Read + Write),
    session: &Session,
    expected_server: u8,
    expected_character: &str,
    format: WorldFormat,
    mut record: impl FnMut(&str) -> Result<(), String>,
) -> Result<WorldSnapshot, String> {
    let (phase, server) = query_session(stream, session, 3, &mut record)?;
    if phase != 3 {
        return Err("ERR-IG-022: сессия находится вне мира".into());
    }
    record(&format!(
        "event=server_verified session_id={} expected={expected_server} actual={server}",
        session.id
    ))?;
    if server != u32::from(expected_server) {
        return Err(format!(
            "ERR-IG-022: ожидался сервер {expected_server}, получен {server}"
        ));
    }

    let id = session.id.to_le_bytes();
    record("event=query_world_requested seq=4")?;
    let reply = request(stream, 0x0052, 0x0053, 4, &id)?;
    let world = decode_world(&reply, session.id, format)?;
    if !expected_character.is_empty() && !world.own_name.eq_ignore_ascii_case(expected_character) {
        return Err(format!(
            "ERR-IG-022: снимок мира не подтвердил вход персонажем {expected_character}"
        ));
    }
    record(&format!(
        "event=world_snapshot session_id={} generation={} revision={} own_id={} position={:?} doors_revision={:?}",
        session.id, world.generation, world.revision, world.own.id, world.own.position,world.doors_revision
    ))?;

    record("event=query_characters_requested seq=5")?;
    let reply = request(stream, 0x0054, 0x0055, 5, &id)?;
    let characters = character_state(&reply, session.id)?;
    record(&format!(
        "event=character_state session_id={} count={} list_ready={} creation_pending={} creation={:?}",
        session.id, characters.entries.len(), characters.ready, characters.pending, characters.creation
    ))?;
    Ok(world)
}

// Коды IG относятся к выполнению операции. Игровой reason имеет другую шкалу.
pub(super) fn status_hint(status: u32) -> &'static str {
    match status {
        1 => "ERR-GL-101 — сессия не найдена. Проверьте, что клиент ещё открыт.",
        2 => "ERR-GL-102 — сессия не готова или поток завершился. При создании возможна задержка таблицы классов или ответа сервера. Проверьте список персонажей до повтора.",
        3 => "ERR-GL-103 — неверный запрос. Проверьте версию API и параметры. При создании проверьте доступность класса для выбранной расы.",
        4 => "ERR-GL-104 — клиент или игра отклонили действие. Сверьте стадию входа и выбранный мир.",
        5 => "ERR-GL-105 — ошибка связи. До нового создания проверьте список персонажей.",
        6 => "ERR-GL-106 — клиент не запустился или не подключился. Проверьте путь и журнал запуска.",
        7 => "ERR-GL-107 — операция уже выполняется или очередь заполнена. Дождитесь результата.",
        _ => "Неизвестный статус ошибки IG. Сохраните журнал запуска.",
    }
}

fn request(
    stream: &mut (impl Read + Write),
    kind: u16,
    response: u16,
    seq: u32,
    payload: &[u8],
) -> Result<Vec<u8>, String> {
    request_with_events(stream, kind, response, seq, payload, |_, _| Ok(()))
}

pub(super) fn request_with_events(
    stream: &mut (impl Read + Write),
    kind: u16,
    response: u16,
    seq: u32,
    payload: &[u8],
    mut observe: impl FnMut(u16, &[u8]) -> Result<(), String>,
) -> Result<Vec<u8>, String> {
    write_frame(stream, kind, seq, payload)?;
    loop {
        let (reply, reply_seq, payload) = read_frame(stream)?;
        if reply_seq == seq && reply == response {
            return Ok(payload);
        }
        match (reply, reply_seq) {
            (SESSION_EVENT | 0x005C..=0x005E, 0)
            | (super::protocol::DOOR_EVENT, _)
            | (super::party::EVENT, _) => observe(reply, &payload)?,
            (ERROR, _) if reply_seq == 0 || reply_seq == seq => {
                let status = error_status(&payload)?;
                return Err(format!(
                    "ERR-IG-022: сервис IG отклонил запрос 0x{kind:04x}, status={status}. {}",
                    status_hint(status)
                ));
            }
            _ => return Err(INVALID_FRAME.into()),
        }
    }
}

pub(super) fn query_session(
    stream: &mut (impl Read + Write),
    session: &Session,
    seq: u32,
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<(u8, u32), String> {
    record(&format!("event=list_sessions_requested seq={seq}"))?;
    let reply = request_with_events(stream, 0x0050, 0x0051, seq, &[], |kind, bytes| {
        super::protocol::observe_login(kind, bytes, session.id, record)
    })?;
    session_state(&reply, session)
}

pub(super) fn session_state(mut payload: &[u8], session: &Session) -> Result<(u8, u32), String> {
    let count = u16::from_le_bytes(take(&mut payload)?);
    let mut current = None;
    for _ in 0..count {
        let id = u32::from_le_bytes(take(&mut payload)?);
        let pid = u32::from_le_bytes(take(&mut payload)?);
        let [phase] = take(&mut payload)?;
        let server = u32::from_le_bytes(take(&mut payload)?);
        take_string(&mut payload)?; // Имя персонажа и аккаунт не пишутся в журнал.
        take_string(&mut payload)?;
        if id == session.id {
            if current.is_some() || pid != session.pid || phase > 4 {
                return Err(
                    "ERR-IG-022: сводка агента не подтверждает сессию, PID или стадию".into(),
                );
            }
            current = Some((phase, server));
        }
    }
    end(payload)?;
    current.ok_or_else(|| "ERR-IG-023: игровая сессия отсутствует в сводке агента".into())
}

#[derive(Clone, Copy)]
pub(super) struct ActorSummary {
    pub id: u32,
    pub kind: u8,
    pub position: [i32; 3],
    pub dead: bool,
    pub attackable: bool,
}

pub(super) struct WorldSnapshot {
    pub run_dir: Option<(std::path::PathBuf, bool)>,
    pub doors_revision: Option<u32>,
    pub generation: u32,
    pub revision: u32,
    pub own: ActorSummary,
    pub own_name: String,
    pub target_id: u32,
    pub actors: Vec<ActorSummary>,
    // None означает старый формат. Спутники и неопределённые NPC остаются
    // препятствиями, но не попадают в общий список целей взаимодействия.
    pub excluded: Option<Vec<(ActorSummary, u8)>>,
}

#[cfg(test)]
pub(super) fn world_snapshot(payload: &[u8], session_id: u32) -> Result<WorldSnapshot, String> {
    decode_world(payload, session_id, WorldFormat::default())
}

pub(super) fn decode_world(
    payload: &[u8],
    session_id: u32,
    format: WorldFormat,
) -> Result<WorldSnapshot, String> {
    decode_scene(payload, session_id, format).map(|(snapshot, ..)| snapshot)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PositionStamp {
    pub incarnation: u32,
    pub revision: u32,
    pub tick_ms: u64,
}

#[derive(Default)]
pub(super) struct Details {
    pub class_id: Option<u32>,
    pub nearby: std::sync::Arc<Vec<crate::sessions::team::Nearby>>,
    pub own_position: Option<PositionStamp>,
    pub target_incarnation: Option<u32>,
    pub positions: std::collections::BTreeMap<u32, PositionStamp>,
    pub companions: std::collections::BTreeMap<u32, Companion>,
}

// Снимок не отличает ноль от отсутствия измерения. Явные Status, Die и Revive
// остаются отдельными событиями. Имя и ресурсы хозяина здесь не используются.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Companion {
    pub kind: u8,
    pub incarnation: Option<u32>,
    pub hp: [Option<u32>; 2],
    pub mp: [Option<u32>; 2],
    pub dead: Option<bool>,
}

impl Companion {
    fn observed(kind: u8, fields: &ActorFields, dead: bool) -> Self {
        let reported = |value| (value != 0).then_some(value);
        Self {
            kind,
            incarnation: fields
                .position
                .and_then(|stamp| reported(stamp.incarnation)),
            hp: fields.vitals.hp.map(reported),
            mp: fields.vitals.mp.map(reported),
            dead: dead.then_some(true),
        }
    }
}

pub(super) fn presence(data: &mut &[u8]) -> Result<u8, String> {
    let [mask] = take(data)?;
    if mask & !7 != 0 {
        return Err(INVALID_FRAME.into());
    }
    Ok(mask)
}

pub(super) fn decode_scene(
    mut payload: &[u8],
    session_id: u32,
    format: WorldFormat,
) -> Result<(WorldSnapshot, u16, Vitals, Details), String> {
    if u32::from_le_bytes(take(&mut payload)?) != session_id {
        return Err(INVALID_FRAME.into());
    }
    take::<8>(&mut payload)?; // Время агента не сравнивается с часами Eidolon.
    let [phase] = take(&mut payload)?;
    let generation = u32::from_le_bytes(take(&mut payload)?);
    let revision = u32::from_le_bytes(take(&mut payload)?);
    if phase != 3 || take::<1>(&mut payload)? != [1] {
        return Err("ERR-IG-022: снимок не подтверждает собственного персонажа в мире".into());
    }
    let mut fields = ActorFields::default();
    let (own, own_name, _) = read_actor_data(&mut payload, format, &mut fields)?;
    let vitals = fields.vitals;
    let mut details = Details {
        class_id: fields.class_id,
        own_position: fields.position,
        ..Details::default()
    };
    if let Some(stamp) = fields.position {
        details.positions.insert(own.id, stamp);
    }
    if own.id == 0 || own.kind != 1 {
        return Err(INVALID_FRAME.into());
    }
    let target_id = u32::from_le_bytes(take(&mut payload)?);
    let actor_count = u16::from_le_bytes(take(&mut payload)?);
    let mut actors = Vec::new();
    let mut excluded = format.summon_kind.then(Vec::new);
    for _ in 0..actor_count {
        let mut fields = ActorFields::default();
        let (actor, name, summon_kind) = read_actor_data(&mut payload, format, &mut fields)?;
        // Выбранный NPC не должен попадать в список игроков для групповых поручений.
        if target_id != 0 && actor.id == target_id && actor.id != own.id {
            details.target_incarnation = fields.position.map(|stamp| stamp.incarnation);
        }
        if let Some(stamp) = fields
            .position
            .filter(|_| actor.kind == 1 && actor.id != own.id)
        {
            details.positions.insert(actor.id, stamp);
        }
        if summon_kind == 0 {
            if actor.kind == 1
                && actor.id != 0
                && actor.id != own.id
                && !actor.dead
                && name.encode_utf16().count() <= 16
                && crate::profiles::validate(name).is_ok()
            {
                let distance =
                    crate::world::distance_squared(own.position, actor.position).isqrt() as u64;
                std::sync::Arc::make_mut(&mut details.nearby).push(crate::sessions::team::Nearby {
                    id: actor.id,
                    name: name.to_owned(),
                    distance,
                });
            }
            actors.push(actor);
        } else if let Some(entries) = &mut excluded {
            if matches!(summon_kind, 1..=3) && actor.id != 0 && actor.id != own.id {
                let observed = Companion::observed(summon_kind, &fields, actor.dead);
                if details.companions.insert(actor.id, observed).is_some() {
                    return Err(INVALID_FRAME.into());
                }
            }
            entries.push((actor, summon_kind));
        }
    }
    let item_count = u16::from_le_bytes(take(&mut payload)?);
    for _ in 0..item_count {
        take::<22>(&mut payload)?; // Item §3.2.
    }
    let doors_revision = format
        .doors_revision
        .then(|| take(&mut payload).map(u32::from_le_bytes))
        .transpose()?;
    end(payload)?;
    Ok((
        WorldSnapshot {
            run_dir: None,
            doors_revision,
            generation,
            revision,
            own,
            own_name: own_name.to_owned(),
            target_id,
            actors,
            excluded,
        },
        item_count,
        vitals,
        details,
    ))
}

pub(super) fn read_actor<'a>(
    payload: &mut &'a [u8],
    extended: bool,
) -> Result<(ActorSummary, &'a str, u8), String> {
    read_actor_event(
        payload,
        WorldFormat {
            summon_kind: extended,
            ..Default::default()
        },
    )
}

pub(super) fn read_actor_event<'a>(
    payload: &mut &'a [u8],
    format: WorldFormat,
) -> Result<(ActorSummary, &'a str, u8), String> {
    read_actor_data(payload, format, &mut ActorFields::default())
}

#[derive(Default)]
struct ActorFields {
    vitals: Vitals,
    class_id: Option<u32>,
    position: Option<PositionStamp>,
}

fn read_actor_data<'a>(
    payload: &mut &'a [u8],
    format: WorldFormat,
    fields: &mut ActorFields,
) -> Result<(ActorSummary, &'a str, u8), String> {
    let id = u32::from_le_bytes(take(payload)?);
    let [kind] = take(payload)?;
    let name = take_string(payload)?;
    take_string(payload)?;
    take::<2>(payload)?; // Уровень.
    let mut position = [0; 3];
    for coordinate in &mut position {
        *coordinate = i32::from_le_bytes(take(payload)?);
    }
    take::<4>(payload)?; // Направление.
    fields.vitals.hp = [
        u32::from_le_bytes(take(payload)?),
        u32::from_le_bytes(take(payload)?),
    ];
    fields.vitals.mp = [
        u32::from_le_bytes(take(payload)?),
        u32::from_le_bytes(take(payload)?),
    ];
    take::<5>(payload)?; // PvP и карма.
    let dead = take::<1>(payload)? != [0];
    take::<1>(payload)?; // Режим бега.
    let attackable = take::<1>(payload)? != [0];
    let summon_kind = if format.summon_kind {
        take::<1>(payload)?[0]
    } else {
        0
    };
    if summon_kind > 4 || (summon_kind != 0 && kind != 2) {
        return Err(INVALID_FRAME.into());
    }
    if format.cp_class {
        let mask = presence(payload)?;
        let mut field = |bit: u8| -> Result<Option<u32>, &'static str> {
            (mask & bit != 0)
                .then(|| take(payload).map(u32::from_le_bytes))
                .transpose()
        };
        let cp = field(1)?;
        let max_cp = field(2)?;
        fields.class_id = field(4)?;
        if let (Some(current), Some(maximum)) = (cp, max_cp) {
            fields.vitals.cp = [current, maximum];
        }
    }
    if format.position {
        fields.position = Some(PositionStamp {
            incarnation: u32::from_le_bytes(take(payload)?),
            revision: u32::from_le_bytes(take(payload)?),
            tick_ms: u64::from_le_bytes(take(payload)?),
        });
    }
    Ok((
        ActorSummary {
            id,
            kind,
            position,
            dead,
            attackable,
        },
        name,
        summon_kind,
    ))
}

pub(super) struct CharacterState {
    pub entries: Vec<Character>,
    pub ready: bool,
    pub creation: Option<(bool, u32)>,
    pub pending: bool,
}

pub(super) struct Character {
    pub slot: u32,
    pub name: String,
    pub id: u32,
}

pub(super) fn character_state(
    mut payload: &[u8],
    session_id: u32,
) -> Result<CharacterState, String> {
    if u32::from_le_bytes(take(&mut payload)?) != session_id {
        return Err(INVALID_FRAME.into());
    }
    let status = u32::from_le_bytes(take(&mut payload)?);
    if status != 0 {
        return Err(format!(
            "ERR-IG-022: состояние персонажей недоступно, status={status}. {}",
            status_hint(status)
        ));
    }
    let count = u16::from_le_bytes(take(&mut payload)?);
    let mut entries = Vec::new();
    for _ in 0..count {
        entries.push(Character {
            slot: u32::from_le_bytes(take(&mut payload)?),
            name: take_string(&mut payload)?.to_owned(),
            id: u32::from_le_bytes(take(&mut payload)?),
        });
    }
    let flag = |bytes: &mut &[u8]| match take::<1>(bytes)? {
        [0] => Ok(false),
        [1] => Ok(true),
        _ => Err(INVALID_FRAME),
    };
    let ready = flag(&mut payload)?;
    let creation = if flag(&mut payload)? {
        let ok = flag(&mut payload)?;
        let reason = u32::from_le_bytes(take(&mut payload)?);
        Some((ok, reason))
    } else {
        None
    };
    let pending = flag(&mut payload)?;
    take_string(&mut payload)?;
    end(payload)?;
    Ok(CharacterState {
        entries,
        ready,
        creation,
        pending,
    })
}

fn end(payload: &[u8]) -> Result<(), String> {
    if payload.is_empty() {
        Ok(())
    } else {
        Err(INVALID_FRAME.into())
    }
}

#[cfg(test)]
mod tests {
    use super::{character_state, negotiate_world};
    use crate::ig_api::protocol::write_frame;
    use std::io::Cursor;

    #[test]
    fn target_extension_needs_both_capabilities_and_preserves_existing_flags() {
        let base = super::WorldFormat::negotiated(true, 0x1000);
        assert_eq!(base.panel(0x40000).flags(), 7);
        assert_eq!(base.panel(0x8000).flags(), 0x27);
        let extended = base.panel(0x4c000);
        assert_eq!(extended.flags(), 0xb7);
        assert_eq!(extended.panel(0xc000).flags(), 0x37);
    }

    #[test]
    fn companion_values_are_per_instance_and_never_come_from_the_owner() {
        let snapshot = |tag: u8, incarnation: u32, health: u32, dead: bool| {
            let mut data = 7u32.to_le_bytes().to_vec();
            data.extend([0; 8]);
            data.push(3);
            data.extend([0; 8]);
            data.push(1);
            for id in [1u32, 2] {
                data.extend(id.to_le_bytes());
                data.push(id as u8);
                data.extend([0; 6 + 12 + 4]);
                let resources = if id == 1 {
                    [90, 100, 30, 40]
                } else {
                    [health, 0, 0, 7]
                };
                for value in resources {
                    data.extend(value.to_le_bytes());
                }
                data.extend([0; 5]);
                data.extend([
                    u8::from(id == 2 && dead),
                    0,
                    0,
                    if id == 1 { 0 } else { tag },
                ]);
                data.extend(incarnation.to_le_bytes());
                data.extend([0; 12]);
                if id == 1 {
                    data.extend(2u32.to_le_bytes());
                    data.extend(1u16.to_le_bytes());
                }
            }
            data.extend(0u16.to_le_bytes());
            let format = super::WorldFormat::negotiated(false, 0x1000).panel(0x8000);
            super::decode_scene(&data, 7, format).unwrap()
        };
        let (world, _, own, details) = snapshot(3, 5, 12, true);
        assert!(world.actors.is_empty());
        assert!(details.nearby.is_empty());
        assert_eq!(details.target_incarnation, Some(5));
        assert!(!details.positions.contains_key(&world.target_id));
        assert_eq!(own.hp, [90, 100]);
        let pet = &details.companions[&2];
        assert_eq!(pet.hp, [Some(12), None]);
        assert_eq!(pet.mp, [None, Some(7)]);
        assert_eq!(pet.dead, Some(true));
        assert_eq!(pet.incarnation, Some(5));
        let next = snapshot(3, 6, 0, false).3;
        assert_eq!(next.companions[&2].incarnation, Some(6));
        assert_eq!(next.companions[&2].hp, [None, None]);
        assert_eq!(next.companions[&2].dead, None);
        assert!(snapshot(4, 6, 0, false).3.companions.is_empty());
        assert!(snapshot(0, 6, 0, false).3.companions.is_empty());
    }

    #[test]
    fn scene_preserves_own_health_and_mana_without_party_data() {
        let mut bytes = 7u32.to_le_bytes().to_vec();
        bytes.extend([0; 8]);
        bytes.push(3);
        bytes.extend([0; 8]);
        bytes.push(1);
        bytes.extend(13u32.to_le_bytes());
        bytes.push(1);
        bytes.extend([0; 6 + 12 + 4]); // Пустые имя и титул, уровень, позиция, направление.
        for value in [321u32, 500, 70, 235] {
            bytes.extend(value.to_le_bytes());
        }
        bytes.extend([0; 8]); // PvP, карма и признаки персонажа.
        bytes.extend([0; 8]); // Нет цели, других объектов и предметов.
        let (_, _, vitals, _) = super::decode_scene(&bytes, 7, Default::default()).unwrap();
        assert_eq!(vitals.hp, [321, 500]);
        assert_eq!(vitals.mp, [70, 235]);
        assert_eq!(vitals.cp, [0, 0]);
    }

    #[test]
    fn panel_extensions_are_independent_and_preserve_actor_boundaries() {
        for caps in [0u32, 0x4000, 0x8000, 0xc000] {
            let format = super::WorldFormat::negotiated(true, 0x1000).panel(caps);
            assert_eq!(format.flags(), 7 | (caps >> 10));
            for mask in 0u8..8 {
                let mut bytes = 7u32.to_le_bytes().to_vec();
                bytes.extend([0; 8]);
                bytes.push(3);
                bytes.extend([0; 8]);
                bytes.push(1);
                for id in [1u32, 2] {
                    bytes.extend(id.to_le_bytes());
                    bytes.push(1);
                    bytes.extend(4u16.to_le_bytes());
                    bytes.extend(b"Ally");
                    bytes.extend([0; 4]);
                    bytes.extend((3 * i32::try_from(id).unwrap()).to_le_bytes());
                    bytes.extend([0; 8 + 4 + 16 + 8 + 1]);
                    if format.cp_class {
                        let bits = if id == 1 { mask } else { 4 };
                        bytes.push(bits);
                        for (bit, value) in [(1, 0u32), (2, 120), (4, id - 1)] {
                            if bits & bit != 0 {
                                bytes.extend(value.to_le_bytes());
                            }
                        }
                    }
                    if format.position {
                        bytes.extend(id.to_le_bytes());
                        bytes.extend(9u32.to_le_bytes());
                        bytes.extend(1234u64.to_le_bytes());
                    }
                    if id == 1 {
                        bytes.extend(2u32.to_le_bytes());
                        bytes.extend(1u16.to_le_bytes());
                    }
                }
                bytes.extend([0; 2]);
                bytes.extend(55u32.to_le_bytes());
                let (world, _, vitals, details) = super::decode_scene(&bytes, 7, format).unwrap();
                assert_eq!(world.actors[0].id, 2);
                assert_eq!(details.nearby.len(), 1);
                assert_eq!(details.nearby[0].name, "Ally");
                assert_eq!(details.nearby[0].distance, 3);
                assert_eq!(world.doors_revision, Some(55));
                assert_eq!(
                    details.class_id,
                    (format.cp_class && mask & 4 != 0).then_some(0)
                );
                assert_eq!(
                    vitals.cp,
                    if format.cp_class && mask & 3 == 3 {
                        [0, 120]
                    } else {
                        [0, 0]
                    }
                );
                if format.position {
                    assert_eq!(details.target_incarnation, Some(2));
                    assert_eq!(details.own_position.unwrap().incarnation, 1);
                    assert_eq!(details.positions[&2].incarnation, 2);
                    assert_eq!(details.positions[&2].tick_ms, 1234);
                } else {
                    assert_eq!(details.target_incarnation, None);
                    assert!(details.positions.is_empty());
                }
                for n in 0..bytes.len() {
                    assert!(super::decode_scene(&bytes[..n], 7, format).is_err());
                }
            }
        }
        assert!(super::presence(&mut &[8u8][..]).is_err());
    }

    #[test]
    fn summon_negotiation_preserves_doors_and_requires_confirmation() {
        for flags in [0u32, 1, 3] {
            for caps in [&[0x0fffu32][..], &[0x1fff, 0x1fff], &[0x1fff, 0x0fff]] {
                let mut bytes = Vec::new();
                for mask in caps {
                    // Два запроса и два ответа в одном тестовом курсоре.
                    bytes.extend([0; 24]);
                    let mut ack = vec![2, 0, 1, 0, 0, 0];
                    ack.extend(mask.to_le_bytes());
                    ack.extend([0; 2]);
                    write_frame(&mut bytes, 2, 1, &ack).unwrap();
                }
                let mut stream = Cursor::new(bytes);
                let result = negotiate_world(&mut stream, flags, |_| Ok(()));
                assert_eq!(result.is_err(), caps == [0x1fff, 0x0fff]);
                let sent = stream.into_inner();
                assert_eq!(&sent[20..24], &flags.to_le_bytes());
                assert_eq!(sent.len(), 52 * caps.len());
                if caps.len() == 2 {
                    assert_eq!(&sent[72..76], &(flags | 4).to_le_bytes());
                }
            }
        }
    }

    #[test]
    fn character_state_distinguishes_pending_creation_from_refusal() {
        let pending = character_state(b"\x07\0\0\0\0\0\0\0\0\0\x01\0\x01\0\0", 7).unwrap();
        assert!(pending.ready && pending.pending);
        assert_eq!(pending.creation, None);

        let refused =
            character_state(b"\x07\0\0\0\0\0\0\0\0\0\x01\x01\0\x04\0\0\0\0\0\0", 7).unwrap();
        assert!(!refused.pending);
        assert_eq!(refused.creation, Some((false, 4)));
    }
}
