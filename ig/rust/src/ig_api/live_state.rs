use super::protocol::{
    error_status, read_frame, take, take_string, write_frame, Session, ERROR, INVALID_FRAME,
    SESSION_EVENT,
};
use std::io::{Read, Write};

pub(super) fn verify_in_game(
    stream: &mut (impl Read + Write),
    session: &Session,
    expected_server: u8,
    expected_character: &str,
    extended: bool,
    mut record: impl FnMut(&str) -> Result<(), String>,
) -> Result<WorldSnapshot, String> {
    record("event=list_sessions_requested seq=3")?;
    let reply = request(stream, 0x0050, 0x0051, 3, &[])?;
    let server = current_server(&reply, session)?;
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
    let world = decode_world(&reply, session.id, extended)?;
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
        session.id, characters.count, characters.ready, characters.pending, characters.creation
    ))?;
    Ok(world)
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
            (SESSION_EVENT, 0) | (super::protocol::DOOR_EVENT, _) => observe(reply, &payload)?,
            (ERROR, _) if reply_seq == 0 || reply_seq == seq => {
                let status = error_status(&payload)?;
                return Err(format!(
                    "ERR-IG-022: сервис IG отклонил запрос 0x{kind:04x}, status={status}"
                ));
            }
            _ => return Err(INVALID_FRAME.into()),
        }
    }
}

fn current_server(mut payload: &[u8], session: &Session) -> Result<u32, String> {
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
            if current.is_some() || pid != session.pid || phase != 3 {
                return Err("ERR-IG-022: сводка агента не подтверждает ту же сессию в мире".into());
            }
            current = Some(server);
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
}

#[cfg(test)]
pub(super) fn world_snapshot(payload: &[u8], session_id: u32) -> Result<WorldSnapshot, String> {
    decode_world(payload, session_id, false)
}

pub(super) fn decode_world(
    mut payload: &[u8],
    session_id: u32,
    extended: bool,
) -> Result<WorldSnapshot, String> {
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
    let (own, own_name) = read_actor(&mut payload)?;
    if own.id == 0 || own.kind != 1 {
        return Err(INVALID_FRAME.into());
    }
    let target_id = u32::from_le_bytes(take(&mut payload)?);
    let actor_count = u16::from_le_bytes(take(&mut payload)?);
    let mut actors = Vec::new();
    for _ in 0..actor_count {
        actors.push(read_actor(&mut payload)?.0);
    }
    let item_count = u16::from_le_bytes(take(&mut payload)?);
    for _ in 0..item_count {
        take::<22>(&mut payload)?; // Item §3.2.
    }
    let doors_revision = extended
        .then(|| take(&mut payload).map(u32::from_le_bytes))
        .transpose()?;
    end(payload)?;
    Ok(WorldSnapshot {
        run_dir: None,
        doors_revision,
        generation,
        revision,
        own,
        own_name: own_name.to_owned(),
        target_id,
        actors,
    })
}

pub(super) fn read_actor<'a>(payload: &mut &'a [u8]) -> Result<(ActorSummary, &'a str), String> {
    let id = u32::from_le_bytes(take(payload)?);
    let [kind] = take(payload)?;
    let name = take_string(payload)?;
    take_string(payload)?;
    take::<2>(payload)?; // Уровень.
    let mut position = [0; 3];
    for coordinate in &mut position {
        *coordinate = i32::from_le_bytes(take(payload)?);
    }
    take::<25>(payload)?; // Направление, HP/MP, PvP и карма.
    let dead = take::<1>(payload)? != [0];
    take::<1>(payload)?; // Режим бега.
    let attackable = take::<1>(payload)? != [0];
    Ok((
        ActorSummary {
            id,
            kind,
            position,
            dead,
            attackable,
        },
        name,
    ))
}

struct CharacterState {
    count: u16,
    ready: bool,
    creation: Option<(bool, u32)>,
    pending: bool,
}

fn character_state(mut payload: &[u8], session_id: u32) -> Result<CharacterState, String> {
    if u32::from_le_bytes(take(&mut payload)?) != session_id {
        return Err(INVALID_FRAME.into());
    }
    let status = u32::from_le_bytes(take(&mut payload)?);
    if status != 0 {
        return Err(format!(
            "ERR-IG-022: состояние персонажей недоступно, status={status}"
        ));
    }
    let count = u16::from_le_bytes(take(&mut payload)?);
    for _ in 0..count {
        take::<4>(&mut payload)?;
        take_string(&mut payload)?;
        take::<4>(&mut payload)?;
    }
    let ready = take::<1>(&mut payload)? != [0];
    let creation = if take::<1>(&mut payload)? != [0] {
        let ok = take::<1>(&mut payload)? != [0];
        let reason = u32::from_le_bytes(take(&mut payload)?);
        Some((ok, reason))
    } else {
        None
    };
    let pending = take::<1>(&mut payload)? != [0];
    take_string(&mut payload)?;
    end(payload)?;
    Ok(CharacterState {
        count,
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
    use super::character_state;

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
