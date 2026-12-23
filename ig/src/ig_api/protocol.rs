use super::Backend;
use std::io::{Read, Write};

const MAGIC: u16 = 0x2502;
const VERSION: u16 = 2;
const ABI: u16 = 1;
pub(super) const AGENT_CAP_DOORS: u32 = 0x0400;
pub(super) const DOOR_EVENT: u16 = 0x0058;
const CLIENT_FLAG_DOOR_EVENTS: u32 = 1;
const REVISION_FLAGS: u32 = CLIENT_FLAG_DOOR_EVENTS | 2;
fn supports_revision(caps: u32) -> bool {
    const REQUIRED: u32 = AGENT_CAP_DOORS | 0x0800;
    caps & REQUIRED == REQUIRED
}
const HELLO: u16 = 0x0001;
const HELLO_ACK: u16 = 0x0002;
pub(super) const ERROR: u16 = 0x000f;
const LAUNCH_CLIENT: u16 = 0x0010;
const LAUNCH_ACK: u16 = 0x0011;
const CLOSE_CLIENT: u16 = 0x0012;
const CLOSE_ACK: u16 = 0x0013;
pub(super) const SESSION_EVENT: u16 = 0x0040;
const HELLO_SEQ: u32 = 1;
const LAUNCH_SEQ: u32 = 2;
const HEADER_SIZE: usize = 16;
const MAX_PAYLOAD: usize = 4 * 1024 * 1024;
const AUTO_ENTER_WORLD: u32 = 0x0001;
const REQUEST_SERVER_LIST: u32 = 0x0002;
const CLIENT_SERVER_LOGIN: u32 = 0x0004;
const ENTER_WORLD_FALLBACK: u32 = 0x0010;

const REQUIRED_CAPABILITIES: [(u32, &str); 7] = [
    (0x0001, "AGENT_CAP_LAUNCH"),
    (0x0002, "AGENT_CAP_LOGIN"),
    (0x0004, "AGENT_CAP_COMMANDS"),
    (0x0008, "AGENT_CAP_WORLD_EVENTS"),
    (0x0010, "AGENT_CAP_SNAPSHOT"),
    (0x0080, "AGENT_CAP_CHARACTER_STATE"),
    (0x0100, "AGENT_CAP_SERVER_LIST"),
];
pub(super) const INVALID_FRAME: &str = "ERR-IG-026: некорректный кадр управляющего протокола IG";

#[derive(Debug, PartialEq, Eq)]
pub(super) struct HelloAck {
    pub version: String,
    pub capabilities: u32,
    pub session_count: u16,
}

pub(super) fn write_frame(
    stream: &mut impl Write,
    kind: u16,
    seq: u32,
    payload: &[u8],
) -> Result<(), String> {
    let mut request = Vec::with_capacity(HEADER_SIZE + payload.len());
    request.resize(HEADER_SIZE, 0);
    request[0..2].copy_from_slice(&MAGIC.to_le_bytes());
    request[2..4].copy_from_slice(&VERSION.to_le_bytes());
    request[4..6].copy_from_slice(&kind.to_le_bytes());
    request[8..12].copy_from_slice(&seq.to_le_bytes());
    request[12..16].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    request.extend(payload);
    stream
        .write_all(&request)
        .map_err(|error| format!("ERR-IG-023: не удалось передать запрос агенту: {error}"))
}

// Возможности узнаём до запроса расширения. Флаги действуют на всё соединение.
pub(super) fn negotiate_doors<T>(
    mapped: bool,
    legacy: bool,
    mut open: impl FnMut(u32) -> Result<(T, HelloAck), String>,
) -> Result<(T, HelloAck, bool), String> {
    let (connection, agent) = open(if mapped { CLIENT_FLAG_DOOR_EVENTS } else { 0 })?;
    if !mapped || legacy || !supports_revision(agent.capabilities) {
        return Ok((connection, agent, false));
    }

    drop(connection);
    let (connection, agent) = open(REVISION_FLAGS)?;
    if !supports_revision(agent.capabilities) {
        return Err("ERR-IG-023: сервис IG изменил возможности при согласовании дверей".into());
    }
    Ok((connection, agent, true))
}

pub(super) fn handshake(
    stream: &mut (impl Read + Write),
    flags: u32,
    mut record: impl FnMut(&str) -> Result<(), String>,
) -> Result<HelloAck, String> {
    record(&format!(
        "event=hello_started seq=1 protocol={VERSION} abi={ABI} client_flags={flags}"
    ))?;
    let mut payload = [0; 8];
    payload[0..2].copy_from_slice(&VERSION.to_le_bytes());
    payload[2..4].copy_from_slice(&ABI.to_le_bytes());
    payload[4..].copy_from_slice(&flags.to_le_bytes());
    write_frame(stream, HELLO, HELLO_SEQ, &payload)?;
    record("event=hello_sent seq=1")?;

    let agent = loop {
        let (kind, seq, payload) = read_frame(stream)?;
        match (kind, seq) {
            (HELLO_ACK, HELLO_SEQ) => break parse_hello_ack(&payload)?,
            (ERROR, 0 | HELLO_SEQ) => {
                let status = error_status(&payload)?;
                return Err(format!("ERR-IG-022: агент отклонил Hello, status={status}"));
            }
            (SESSION_EVENT, 0) => {}
            (DOOR_EVENT, _) if flags & CLIENT_FLAG_DOOR_EVENTS != 0 => {}
            (super::party::EVENT, _) if flags & super::party::FLAG != 0 => {}
            _ => return Err(INVALID_FRAME.into()),
        }
    };
    record(&format!(
        "event=hello_ack seq=1 agent_version={:?} capabilities=0x{:08x} active_sessions={}",
        agent.version, agent.capabilities, agent.session_count
    ))?;
    Ok(agent)
}

pub(super) fn read_frame(stream: &mut impl Read) -> Result<(u16, u32, Vec<u8>), String> {
    let mut header = [0; HEADER_SIZE];
    read_exact(stream, &mut header)?;
    let (kind, seq, len) = parse_header(&header)?;
    let mut payload = vec![0; len];
    read_exact(stream, &mut payload)?;
    Ok((kind, seq, payload))
}

pub(super) fn parse_header(header: &[u8; HEADER_SIZE]) -> Result<(u16, u32, usize), String> {
    let mut fields = header.as_slice();
    let magic = u16::from_le_bytes(take(&mut fields)?);
    let version = u16::from_le_bytes(take(&mut fields)?);
    let kind = u16::from_le_bytes(take(&mut fields)?);
    let flags = u16::from_le_bytes(take(&mut fields)?);
    let seq = u32::from_le_bytes(take(&mut fields)?);
    let len = u32::from_le_bytes(take(&mut fields)?) as usize;
    if magic != MAGIC || version != VERSION || flags != 0 {
        return Err(format!("ERR-IG-027: ожидался управляющий протокол IG v{VERSION}, получены magic=0x{magic:04x}, version={version}, flags=0x{flags:04x}"));
    }
    if len > MAX_PAYLOAD {
        return Err(INVALID_FRAME.into());
    }
    Ok((kind, seq, len))
}

pub(super) fn error_status(mut fields: &[u8]) -> Result<u32, &'static str> {
    let status = u32::from_le_bytes(take(&mut fields)?);
    take::<4>(&mut fields)?;
    take_string(&mut fields)?;
    if !fields.is_empty() {
        return Err(INVALID_FRAME);
    }
    Ok(status)
}

pub(super) fn launch_payload(
    game_path: &str,
    backend: Backend,
    server_id: u8,
    character: &str,
    credentials: Option<(&str, &str)>,
    log_dir: &str,
    auto_enter: bool,
) -> Result<Vec<u8>, String> {
    let mut payload = Vec::new();
    put_string(&mut payload, game_path)?;
    put_string(&mut payload, "l2.exe")?;
    payload.extend((backend as u32).to_le_bytes());
    put_string(&mut payload, log_dir)?;
    payload.extend(120_000u32.to_le_bytes());
    payload.push(0); // Права клиента наследуются от агента.
    let (user, password) = credentials.unwrap_or_default();
    put_string(&mut payload, user)?;
    put_string(&mut payload, password)?;
    payload.extend(0u32.to_le_bytes()); // Обычный вход.
    payload.push(if credentials.is_some() { server_id } else { 0 });
    payload.extend(0u32.to_le_bytes()); // Первый слот при пустом имени.
    put_string(
        &mut payload,
        if credentials.is_some() { character } else { "" },
    )?;
    let flags = if credentials.is_some() && !auto_enter {
        REQUEST_SERVER_LIST | CLIENT_SERVER_LOGIN
    } else if credentials.is_some() {
        AUTO_ENTER_WORLD | REQUEST_SERVER_LIST | CLIENT_SERVER_LOGIN | ENTER_WORLD_FALLBACK
    } else {
        0
    };
    payload.extend(flags.to_le_bytes());
    Ok(payload)
}

pub(super) fn put_string(payload: &mut Vec<u8>, value: &str) -> Result<(), String> {
    let len = u16::try_from(value.len())
        .map_err(|_| "ERR-IG-001: строка профиля превышает лимит управляющего протокола")?;
    payload.extend(len.to_le_bytes());
    payload.extend(value.as_bytes());
    Ok(())
}

#[derive(Debug)]
pub(super) struct Session {
    pub id: u32,
    pub pid: u32,
}

enum LoginEvent {
    Phase { phase: u8, reason: u32 },
    Error(u32),
    Servers { selected: u32, available: Vec<u32> },
}

// Отдельное соединение закрытия начинает нумерацию после Hello.
pub(super) fn close_session(
    stream: &mut (impl Read + Write),
    session_id: u32,
) -> Result<u32, String> {
    const CLOSE_SEQ: u32 = 2;
    if session_id == 0 {
        return Err(INVALID_FRAME.into());
    }
    write_frame(stream, CLOSE_CLIENT, CLOSE_SEQ, &session_id.to_le_bytes())?;
    loop {
        let (kind, seq, payload) = read_frame(stream)?;
        match (kind, seq) {
            (SESSION_EVENT, 0) => continue,
            (CLOSE_ACK, CLOSE_SEQ) => {
                let mut fields = payload.as_slice();
                let id = u32::from_le_bytes(take(&mut fields)?);
                let status = u32::from_le_bytes(take(&mut fields)?);
                take_string(&mut fields)?;
                if id != session_id || !fields.is_empty() || status > 7 {
                    return Err(INVALID_FRAME.into());
                }
                return Ok(status);
            }
            (ERROR, 0 | CLOSE_SEQ) => {
                let status = error_status(&payload)?;
                return Err(format!("ERR-IG-022: отказ CloseClient, status={status}"));
            }
            _ => return Err(INVALID_FRAME.into()),
        }
    }
}

pub(super) fn launch_and_login(
    stream: &mut (impl Read + Write),
    agent: HelloAck,
    payload: Vec<u8>,
    automatic_login: bool,
    on_launch: impl FnOnce(u32),
    mut record: impl FnMut(&str) -> Result<(), String>,
) -> Result<(HelloAck, Session), String> {
    record("event=launch_requested seq=2")?;
    write_frame(stream, LAUNCH_CLIENT, LAUNCH_SEQ, &payload)?;
    drop(payload);

    let mut early_events = Vec::new();
    let session = loop {
        let (kind, seq, payload) = read_frame(stream)?;
        match (kind, seq) {
            // Первый QueryDoors заменит все состояния, полученные до входа.
            (DOOR_EVENT, _) if agent.capabilities & AGENT_CAP_DOORS != 0 => {}
            (LAUNCH_ACK, LAUNCH_SEQ) => break parse_launch_ack(&payload)?,
            (ERROR, 0 | LAUNCH_SEQ) => return Err(launch_error(error_status(&payload)?)),
            (SESSION_EVENT, 0) => {
                if let Some((id, revision, event)) = login_event(&payload, None)? {
                    if early_events.len() >= 1024 {
                        return Err("ERR-IG-023: переполнен буфер событий запуска".into());
                    }
                    early_events.push((id, revision, event));
                }
            }
            _ => return Err(INVALID_FRAME.into()),
        }
    };
    // Сессия уже существует, даже если последующий вход завершится ошибкой.
    on_launch(session.id);
    record(&format!(
        "event=launch_ack seq=2 session_id={} pid={}",
        session.id, session.pid
    ))?;
    let mut latest_event = None;
    for (id, revision, event) in early_events {
        if id == session.id {
            record_login_event(&event, id, revision, true, &mut record)?;
            if !matches!(latest_event, Some(LoginEvent::Error(_)))
                && !matches!(event, LoginEvent::Servers { .. })
            {
                latest_event = Some(event);
            }
        }
    }
    if !automatic_login {
        if let Some(LoginEvent::Error(status)) = latest_event {
            return Err(format!(
                "ERR-IG-022: ошибка сессии после запуска, status={status}"
            ));
        }
        return Ok((agent, session));
    }
    if let Some(event) = latest_event {
        if entered_world(event)? {
            return Ok((agent, session));
        }
    }
    loop {
        let (kind, seq, payload) = read_frame(stream)?;
        match (kind, seq) {
            (SESSION_EVENT, 0) => {
                if let Some((id, revision, event)) = login_event(&payload, Some(session.id))? {
                    record_login_event(&event, id, revision, false, &mut record)?;
                    if entered_world(event)? {
                        return Ok((agent, session));
                    }
                }
            }
            (DOOR_EVENT, _) if agent.capabilities & AGENT_CAP_DOORS != 0 => {}
            (ERROR, 0 | LAUNCH_SEQ) => return Err(launch_error(error_status(&payload)?)),
            _ => return Err(INVALID_FRAME.into()),
        }
    }
}

fn parse_launch_ack(mut payload: &[u8]) -> Result<Session, String> {
    let id = u32::from_le_bytes(take(&mut payload)?);
    let status = u32::from_le_bytes(take(&mut payload)?);
    let pid = u32::from_le_bytes(take(&mut payload)?);
    take_string(&mut payload)?;
    if !payload.is_empty() {
        return Err(INVALID_FRAME.into());
    }
    if status != 0 {
        return Err(launch_error(status));
    }
    if id == 0 || pid == 0 {
        return Err(INVALID_FRAME.into());
    }
    Ok(Session { id, pid })
}

fn login_event(
    mut payload: &[u8],
    session: Option<u32>,
) -> Result<Option<(u32, u32, LoginEvent)>, String> {
    let id = u32::from_le_bytes(take(&mut payload)?);
    if session.is_some_and(|expected| expected != id) {
        return Ok(None);
    }
    let revision = u32::from_le_bytes(take(&mut payload)?);
    let event = match u16::from_le_bytes(take(&mut payload)?) {
        1 => {
            let [phase] = take(&mut payload)?;
            let reason = u32::from_le_bytes(take(&mut payload)?);
            LoginEvent::Phase { phase, reason }
        }
        3 => {
            let status = u32::from_le_bytes(take(&mut payload)?);
            take_string(&mut payload)?;
            LoginEvent::Error(status)
        }
        7 => {
            let selected = u32::from_le_bytes(take(&mut payload)?);
            let count = u16::from_le_bytes(take(&mut payload)?);
            let mut available = Vec::new();
            for _ in 0..count {
                available.push(u32::from_le_bytes(take(&mut payload)?));
                take::<10>(&mut payload)?; // IP, порт и загрузка.
            }
            LoginEvent::Servers {
                selected,
                available,
            }
        }
        _ => return Ok(None),
    };
    if !payload.is_empty() {
        return Err(INVALID_FRAME.into());
    }
    Ok(Some((id, revision, event)))
}

pub(super) fn observe_login(
    kind: u16,
    payload: &[u8],
    session_id: u32,
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    if kind == SESSION_EVENT {
        if let Some((id, revision, event)) = login_event(payload, Some(session_id))? {
            record_login_event(&event, id, revision, false, record)?;
            if let LoginEvent::Error(status) = event {
                return Err(format!(
                    "ERR-IG-022: ошибка сессии при сверке стадии, status={status}"
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn phase_name(phase: u8) -> &'static str {
    match phase {
        0 => "Disconnected",
        1 => "Login",
        2 => "CharSelect",
        3 => "InGame",
        4 => "Closing",
        _ => "Unknown",
    }
}

fn record_login_event(
    event: &LoginEvent,
    id: u32,
    revision: u32,
    buffered: bool,
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    match event {
        LoginEvent::Phase { phase, reason } => {
            let name = phase_name(*phase);
            record(&format!(
                "event=session_phase session_id={id} revision={revision} phase={name} phase_code={phase} reason={reason} buffered={buffered}"
            ))
        }
        LoginEvent::Error(status) => record(&format!(
            "event=session_error session_id={id} revision={revision} status={status} buffered={buffered}"
        )),
        LoginEvent::Servers { selected, available } => record(&format!(
            "event=servers session_id={id} revision={revision} selected_id={selected} available_ids={available:?} buffered={buffered}"
        )),
    }
}

fn entered_world(event: LoginEvent) -> Result<bool, String> {
    match event {
        LoginEvent::Phase { phase: 3, .. } => Ok(true),
        LoginEvent::Phase { phase: 1 | 2, .. } => Ok(false),
        LoginEvent::Phase { phase: 0 | 4, .. } => {
            Err("ERR-IG-023: клиент завершил сессию до входа в мир".into())
        }
        LoginEvent::Phase { .. } => Err(INVALID_FRAME.into()),
        LoginEvent::Servers { .. } => Ok(false),
        LoginEvent::Error(status) => Err(match status {
            2 => "ERR-IG-022: вход не завершён, status=2, agent_code=ERR-GL-102; проверьте журнал агента и окно клиента".into(),
            4 => "ERR-IG-022: вход отклонён, status=4, agent_code=ERR-GL-104; причина в журнале агента".into(),
            _ => format!("ERR-IG-022: ошибка входа персонажем, status={status}"),
        }),
    }
}

fn launch_error(status: u32) -> String {
    if (1..=7).contains(&status) {
        let code = 100 + status;
        format!(
            "ERR-IG-022: запуск клиента не подтверждён, status={status}, agent_code=ERR-GL-{code}"
        )
    } else {
        format!("ERR-IG-022: запуск клиента не подтверждён, неизвестный status={status}")
    }
}

fn read_exact(stream: &mut impl Read, bytes: &mut [u8]) -> Result<(), String> {
    stream
        .read_exact(bytes)
        .map_err(|error| format!("ERR-IG-023: чтение ответа сервиса IG прервано: {error}"))
}

fn parse_hello_ack(mut payload: &[u8]) -> Result<HelloAck, String> {
    let protocol = u16::from_le_bytes(take(&mut payload)?);
    let abi = u16::from_le_bytes(take(&mut payload)?);
    if protocol != VERSION || abi != ABI {
        return Err(format!(
            "ERR-IG-027: несовместимый агент IG: protocol={protocol} abi={abi}"
        ));
    }
    let version = take_string(&mut payload)?;
    let capabilities = u32::from_le_bytes(take(&mut payload)?);
    let session_count = u16::from_le_bytes(take(&mut payload)?);
    if !payload.is_empty() {
        return Err(INVALID_FRAME.into());
    }
    let missing = REQUIRED_CAPABILITIES
        .iter()
        .filter_map(|(bit, name)| (capabilities & bit == 0).then_some(*name))
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(format!(
            "ERR-IG-032: агент не поддерживает {}",
            missing.join(", ")
        ));
    }
    Ok(HelloAck {
        version: version.to_owned(),
        capabilities,
        session_count,
    })
}

pub(super) fn take<const N: usize>(payload: &mut &[u8]) -> Result<[u8; N], &'static str> {
    let (field, remaining) = payload.split_first_chunk().ok_or(INVALID_FRAME)?;
    *payload = remaining;
    Ok(*field)
}

pub(super) fn take_string<'a>(payload: &mut &'a [u8]) -> Result<&'a str, &'static str> {
    let len = usize::from(u16::from_le_bytes(take(payload)?));
    let (value, remaining) = payload.split_at_checked(len).ok_or(INVALID_FRAME)?;
    *payload = remaining;
    std::str::from_utf8(value).map_err(|_| INVALID_FRAME)
}

#[cfg(test)]
mod tests {
    use super::super::acceptance_login::slot_policy;
    use super::super::characters::SlotPolicy;
    use super::super::live_actions::{approach_nearest, route_then_chat};
    use super::super::live_state::{verify_in_game, world_snapshot, WorldFormat};
    use super::super::login::{Control, Login};
    use super::{
        close_session, handshake, launch_payload, put_string, Backend, HelloAck, Session,
        HEADER_SIZE, MAX_PAYLOAD,
    };
    use std::io::{self, Cursor, Read, Write};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::time::Duration;

    fn hello(stream: &mut (impl Read + Write)) -> Result<HelloAck, String> {
        handshake(stream, 0, |_| Ok(()))
    }

    fn launch_and_login(
        stream: &mut (impl Read + Write),
        payload: Vec<u8>,
        mut record: impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(HelloAck, Session), String> {
        let agent = handshake(stream, 0, &mut record)?;
        super::launch_and_login(stream, agent, payload, true, |_| {}, record)
    }

    struct FragmentedStream {
        incoming: Cursor<Vec<u8>>,
        outgoing: Vec<u8>,
    }

    impl Read for FragmentedStream {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            let chunk_size = output.len().min(3);
            self.incoming.read(&mut output[..chunk_size])
        }
    }

    impl Write for FragmentedStream {
        fn write(&mut self, input: &[u8]) -> io::Result<usize> {
            self.outgoing.write(&input[..input.len().min(3)])
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl FragmentedStream {
        fn new(incoming: Vec<u8>) -> Self {
            Self {
                incoming: Cursor::new(incoming),
                outgoing: Vec::new(),
            }
        }
    }

    fn frame(kind: u16, seq: u32, payload: &[u8]) -> Vec<u8> {
        let mut frame = vec![2, 0x25, 2, 0];
        frame.extend(kind.to_le_bytes());
        frame.extend([0, 0]);
        frame.extend(seq.to_le_bytes());
        frame.extend((payload.len() as u32).to_le_bytes());
        frame.extend(payload);
        frame
    }

    fn ack(abi: u16, capabilities: u32, seq: u32) -> Vec<u8> {
        let mut payload = vec![2, 0];
        payload.extend(abi.to_le_bytes());
        payload.extend(b"\x07\x000.1.230");
        payload.extend(capabilities.to_le_bytes());
        payload.extend([2, 0]);
        frame(2, seq, &payload)
    }

    #[test]
    fn hello_accepts_fragmentation_and_an_event_before_reply() {
        let mut input = phase(1, 3);
        input.extend(ack(1, 0x1ff, 1));
        let mut stream = FragmentedStream::new(input);

        assert_eq!(
            hello(&mut stream).unwrap(),
            HelloAck {
                version: "0.1.230".into(),
                capabilities: 0x1ff,
                session_count: 2,
            }
        );
        assert_eq!(
            stream.outgoing,
            [2, 0x25, 2, 0, 1, 0, 0, 0, 1, 0, 0, 0, 8, 0, 0, 0, 2, 0, 1, 0, 0, 0, 0, 0,]
        );
    }

    #[test]
    fn documented_v2_hello() {
        let reply = frame(2, 1, b"\x02\0\x01\0\x07\x000.1.232\xff\x01\0\0\x02\0");
        let mut stream = FragmentedStream::new(reply);
        assert_eq!(hello(&mut stream).unwrap().version, "0.1.232");
        assert_eq!(stream.outgoing, frame(1, 1, &[2, 0, 1, 0, 0, 0, 0, 0]));
    }

    #[test]
    fn door_revision_is_negotiated_from_the_first_ack() {
        for (version, caps, mapped, legacy, expected) in [
            ("0.1.273", 0x07ff_u32, true, false, &[1_u32][..]),
            ("0.1.274", 0x0fff, true, false, &[1, 3]),
            ("0.1.274", 0x0fff, true, true, &[1]),
            ("0.1.274", 0x0fff, false, false, &[0]),
            ("0.1.274", 0x0bff, true, false, &[1]),
            ("0.1.274", 0x1fff, true, false, &[1, 3]),
        ] {
            let mut sent = Vec::new();
            let (_, agent, extended) = super::negotiate_doors(mapped, legacy, |flags| {
                let mut payload = vec![2, 0, 1, 0, 7, 0];
                payload.extend(version.as_bytes());
                payload.extend(caps.to_le_bytes());
                payload.extend([0, 0]);
                let mut stream = FragmentedStream::new(frame(2, 1, &payload));
                let reply = handshake(&mut stream, flags, |_| Ok(()))?;
                let mut hello = vec![2, 0, 1, 0];
                hello.extend(flags.to_le_bytes());
                assert_eq!(stream.outgoing, frame(1, 1, &hello));
                sent.push(flags);
                Ok((stream, reply))
            })
            .unwrap();
            assert_eq!(sent, expected);
            assert_eq!(agent.version, version);
            assert_eq!(extended, expected.len() == 2);
        }
    }

    #[test]
    fn inconsistent_second_ack_stops_before_launch() {
        let result = super::negotiate_doors(true, false, |flags| {
            let caps = if flags == 1 { 0x0fff } else { 0x07ff };
            let mut stream = FragmentedStream::new(ack(1, caps, 1));
            let reply = handshake(&mut stream, flags, |_| Ok(()))?;
            Ok(((), reply))
        });
        assert!(result.unwrap_err().starts_with("ERR-IG-023"));
    }

    #[test]
    fn door_subscription_precedes_early_events() {
        let mut input = ack(1, 0x7ff, 1);
        input.extend(frame(0x58, 0, &[0; 21]));
        input.extend(launch_ack());
        input.extend(frame(0x58, 2, &[0; 21]));
        input.extend(phase(7, 3));
        let mut stream = FragmentedStream::new(input);
        let agent = handshake(&mut stream, 1, |_| Ok(())).unwrap();
        assert_eq!(stream.outgoing, frame(1, 1, &[2, 0, 1, 0, 1, 0, 0, 0]));
        super::launch_and_login(&mut stream, agent, Vec::new(), true, |_| {}, |_| Ok(())).unwrap();
    }

    #[test]
    fn hello_rejects_wrong_abi_and_missing_snapshot() {
        let error = hello(&mut FragmentedStream::new(ack(2, 0x1ff, 1))).unwrap_err();
        assert!(error.contains("abi=2"));

        let error = hello(&mut FragmentedStream::new(ack(1, 0x0f, 1))).unwrap_err();
        assert!(error.contains("AGENT_CAP_SNAPSHOT"));
    }

    #[test]
    fn hello_rejects_old_magic_wrong_seq_and_oversized_payload() {
        let mut old_magic = ack(1, 0x1ff, 1);
        old_magic[0] = 1;
        let error = hello(&mut FragmentedStream::new(old_magic)).unwrap_err();
        assert!(error.starts_with("ERR-IG-027"));

        let mut old_version = ack(1, 0x1ff, 1);
        old_version[2] = 1;
        assert!(hello(&mut FragmentedStream::new(old_version))
            .unwrap_err()
            .contains("version=1"));

        let error = hello(&mut FragmentedStream::new(ack(1, 0x1ff, 99))).unwrap_err();
        assert!(error.starts_with("ERR-IG-026"));

        let mut oversized = frame(2, 1, &[]);
        oversized[12..HEADER_SIZE].copy_from_slice(&((MAX_PAYLOAD + 1) as u32).to_le_bytes());
        let error = hello(&mut FragmentedStream::new(oversized)).unwrap_err();
        assert!(error.starts_with("ERR-IG-026"));
    }

    #[test]
    fn hello_reports_disconnection_between_header_and_payload() {
        let mut input = ack(1, 0x1ff, 1);
        input.pop();
        let error = hello(&mut FragmentedStream::new(input)).unwrap_err();
        assert!(error.starts_with("ERR-IG-023"));
    }

    #[test]
    fn missing_hello_ack_leaves_launch_unsent() {
        let mut stream = FragmentedStream::new(Vec::new());
        let mut log = Vec::new();
        let result = launch_and_login(&mut stream, vec![1, 2, 3], |event| {
            log.push(event.to_owned());
            Ok(())
        });

        assert!(result.is_err());
        assert_eq!(stream.outgoing, frame(1, 1, &[2, 0, 1, 0, 0, 0, 0, 0]));
        assert_eq!(
            log,
            [
                "event=hello_started seq=1 protocol=2 abi=1 client_flags=0",
                "event=hello_sent seq=1",
            ]
        );
    }

    #[test]
    fn hello_reports_agent_status_without_copying_agent_message() {
        let payload = b"\x03\x00\x00\x00\x01\x00\x00\x00\x07\x00private";
        let input = frame(0x0f, 0, payload);

        let error = hello(&mut FragmentedStream::new(input)).unwrap_err();
        assert!(error.contains("status=3"));
        assert!(!error.contains("private"));
    }

    fn phase(session: u32, stage: u8) -> Vec<u8> {
        let mut payload = session.to_le_bytes().to_vec();
        payload.extend(u32::from(stage).to_le_bytes());
        payload.extend([1, 0, stage, 0, 0, 0, 0]);
        frame(0x40, 0, &payload)
    }

    fn launch_ack() -> Vec<u8> {
        frame(0x11, 2, &[7, 0, 0, 0, 0, 0, 0, 0, 42, 0, 0, 0, 0, 0])
    }

    #[test]
    fn launch_failure_keeps_the_agent_code_without_forwarding_its_text() {
        let mut input = ack(1, 0x1ff, 1);
        input.extend(frame(0x11, 2, b"\0\0\0\0\x06\0\0\0\0\0\0\0\x07\0private"));
        let mut stream = FragmentedStream::new(input);
        let error = launch_and_login(&mut stream, Vec::new(), |_| Ok(())).unwrap_err();

        assert!(error.contains("ERR-GL-106"));
        assert!(!error.contains("private"));
    }

    #[test]
    fn v2_login_checks_server_world_and_character_state_on_one_connection() {
        let mut input = ack(1, 0x1ff, 1);
        let mut servers = vec![7, 0, 0, 0, 1, 0, 0, 0, 7, 0, 1, 0, 0, 0, 1, 0];
        servers.extend(1u32.to_le_bytes());
        servers.extend([0; 10]);
        input.extend(frame(0x40, 0, &servers));
        input.extend(launch_ack());
        input.extend(phase(7, 3));
        input.extend(frame(
            0x51,
            3,
            b"\x01\0\x07\0\0\0\x2a\0\0\0\x03\x01\0\0\0\x04\0hero\x04\0user",
        ));
        let mut world = vec![7, 0, 0, 0];
        world.extend([0; 8]); // Время агента.
        world.extend([3, 1, 0, 0, 0, 42, 0, 0, 0, 1]); // Стадия, поколение, ревизия, свой игрок.
        world.extend(b"\x14\0\0\0\x01\x04\0hero\0\0\x01\0");
        world.extend(50i32.to_le_bytes());
        world.extend([0; 8 + 28 + 4 + 2 + 2]);
        input.extend(frame(0x53, 4, &world));
        let extended = [world.clone(), 17u32.to_le_bytes().to_vec()].concat();
        let decode = super::super::live_state::decode_world;
        let doors = WorldFormat::negotiated(true, 0x0fff);
        assert_eq!(
            decode(&extended, 7, doors).unwrap().doors_revision,
            Some(17)
        );
        assert!(decode(&extended, 7, WorldFormat::default()).is_err());
        assert!(decode(&world, 7, doors).is_err());
        input.extend(frame(
            0x55,
            5,
            b"\x07\0\0\0\0\0\0\0\x01\0\0\0\0\0\x04\0hero\x14\0\0\0\x01\0\0\0\0",
        ));
        let mut stream = FragmentedStream::new(input);
        let mut log = Vec::new();
        let agent = hello(&mut stream).unwrap();
        let login = Login::prepare(
            "l2.exe",
            Backend::EnginePacket,
            1,
            "hero",
            Some(("user", "pw")),
            "logs",
            None,
        )
        .unwrap();
        assert_eq!(login.server(), Some(1));
        let launched_session = AtomicU32::new(0);
        let outcome = login
            .run(
                &mut stream,
                agent,
                WorldFormat::default(),
                Control {
                    panel: None,
                    cancelled: &AtomicBool::new(false),
                    launched_session: &launched_session,
                },
                || panic!("обычный вход не требует восстановления"),
                |event| {
                    log.push(event.to_owned());
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(launched_session.load(Ordering::Acquire), 7);
        assert_eq!(outcome.session.id, 7);
        assert_eq!(outcome.agent.version, "0.1.230");
        assert!(outcome.selection.is_none());
        assert_eq!(outcome.snapshot.unwrap().own.id, 20);
        let mut sent = Cursor::new(&outcome.stream.outgoing);
        super::read_frame(&mut sent).unwrap();
        let (_, _, payload) = super::read_frame(&mut sent).unwrap();
        assert!(payload.ends_with(&0x17u32.to_le_bytes()));

        assert!(log
            .iter()
            .any(|line| line.contains("selected_id=1 available_ids=[1]")));
        assert!(log.iter().any(|line| line.contains("expected=1 actual=1")));
        assert!(log
            .iter()
            .any(|line| line.contains("revision=42 own_id=20 position=[50, 0, 0]")));
        assert!(log
            .iter()
            .any(|line| line.contains("list_ready=true creation_pending=false creation=None")));
        assert!(log
            .iter()
            .all(|line| !line.contains("hero") && !line.contains("user")));
        let mut probes = frame(0x50, 3, &[]);
        probes.extend(frame(0x52, 4, &7u32.to_le_bytes()));
        probes.extend(frame(0x54, 5, &7u32.to_le_bytes()));
        assert!(stream.outgoing.ends_with(&probes));
    }

    #[test]
    fn live_state_rejects_a_different_world_from_the_requested_one() {
        let input = frame(0x51, 3, b"\x01\0\x07\0\0\0\x2a\0\0\0\x03\x02\0\0\0\0\0\0\0");
        let mut stream = FragmentedStream::new(input);
        let session = Session { id: 7, pid: 42 };
        let error = verify_in_game(
            &mut stream,
            &session,
            1,
            "Pawn",
            WorldFormat::default(),
            |_| Ok(()),
        )
        .err()
        .unwrap();
        assert!(error.contains("ожидался сервер 1, получен 2"));
        assert_eq!(stream.outgoing, frame(0x50, 3, &[]));
    }

    #[test]
    fn live_state_requires_the_requested_character_before_actions() {
        let mut input = frame(0x51, 3, b"\x01\0\x07\0\0\0\x2a\0\0\0\x03\x01\0\0\0\0\0\0\0");
        input.extend(frame(0x53, 4, &approach_snapshot("Other", 1, 0, 0)));
        let mut stream = FragmentedStream::new(input);
        let session = Session { id: 7, pid: 42 };
        let error = verify_in_game(
            &mut stream,
            &session,
            1,
            "Pawn",
            WorldFormat::default(),
            |_| Ok(()),
        )
        .err()
        .unwrap();
        assert!(error.contains("не подтвердил вход персонажем Pawn"));
        assert!(stream
            .outgoing
            .ends_with(&frame(0x52, 4, &7u32.to_le_bytes())));
    }

    fn approach_snapshot(name: &str, revision: u32, target: u32, own_x: i32) -> Vec<u8> {
        approach_snapshot_at(name, revision, target, own_x, 200)
    }

    fn approach_snapshot_at(
        name: &str,
        revision: u32,
        target: u32,
        own_x: i32,
        target_x: i32,
    ) -> Vec<u8> {
        let mut payload = 7u32.to_le_bytes().to_vec();
        payload.extend([0; 8]); // tick_ms.
        payload.push(3);
        payload.extend(1u32.to_le_bytes());
        payload.extend(revision.to_le_bytes());
        payload.push(1);
        payload.extend(actor(20, 1, name, own_x));
        payload.extend(target.to_le_bytes());
        payload.extend(3u16.to_le_bytes());
        payload.extend(actor(90, 3, "", 1)); // Ближайший предмет не выбирается.
        payload.extend(actor(40, 1, "", 300));
        payload.extend(actor(30, 2, "", target_x));
        payload.extend(0u16.to_le_bytes());
        payload
    }

    fn actor(id: u32, kind: u8, name: &str, x: i32) -> Vec<u8> {
        let mut payload = id.to_le_bytes().to_vec();
        payload.push(kind);
        payload.extend((name.len() as u16).to_le_bytes());
        payload.extend(name.as_bytes());
        payload.extend([0; 4]); // Титул и уровень.
        payload.extend(x.to_le_bytes());
        payload.extend([0; 8 + 28]); // Y, Z и остальные поля.
        payload
    }

    fn action_ack(seq: u32) -> Vec<u8> {
        let mut payload = 7u32.to_le_bytes().to_vec();
        payload.extend(seq.to_le_bytes());
        payload.extend([0; 6]);
        frame(0x31, seq, &payload)
    }

    fn character_phase(seq: u32, phase: u8) -> Vec<u8> {
        session_list(seq, 12, phase)
    }

    #[test]
    fn panel_negotiates_party_only_when_announced_and_validates_the_live_session() {
        use super::{read_frame, HELLO};
        use crate::ig_api::{login::Outcome, party};
        use crate::sessions::{Party, Watch};
        for supported in [false, true] {
            let caps = if supported { 0x21ff } else { 0x1ff };
            let mut input = if supported {
                ack(1, caps, 1)
            } else {
                Vec::new()
            };
            let world = approach_snapshot("Test", 1, 0, 20);
            input.extend(session_list(1001, 42, 3));
            input.extend(frame(0x53, 1002, &world));
            if supported {
                let mut payload = Vec::new();
                for n in [7u32, 0, 1, 1, 9] {
                    payload.extend(n.to_le_bytes());
                }
                payload.push(1);
                payload.extend([0; 13]);
                input.extend(frame(0x5a, 1003, &payload));
            }
            let outcome = Outcome {
                stream: FragmentedStream::new(input),
                agent: HelloAck {
                    version: "0.1.230".into(),
                    capabilities: caps,
                    session_count: 0,
                },
                session: Session { id: 7, pid: 42 },
                snapshot: Some(world_snapshot(&world, 7).unwrap()),
                selection: None,
            };
            let watch = Watch::default();
            let outcome = party::supervise(
                outcome,
                WorldFormat::default(),
                1,
                &watch,
                || panic!("лишнее подключение"),
                |event| {
                    if event == "event=panel_first_refresh" {
                        watch.stop();
                    }
                    Ok(())
                },
            )
            .unwrap();
            let last = watch.latest().unwrap();
            assert_eq!(last.pid, 42);
            assert_eq!(
                last.party,
                if supported {
                    Party::Solo
                } else {
                    Party::Unknown
                }
            );
            let mut sent = outcome.stream.outgoing.as_slice();
            if supported {
                let (kind, _, hello) = read_frame(&mut sent).unwrap();
                assert_eq!(kind, HELLO);
                assert_eq!(hello[4..], 8u32.to_le_bytes());
            }
            assert_eq!(read_frame(&mut sent).unwrap().0, 0x50);
            assert_eq!(read_frame(&mut sent).unwrap().0, 0x52);
            if supported {
                assert_eq!(
                    read_frame(&mut sent).unwrap(),
                    (0x59, 1003, 7u32.to_le_bytes().to_vec())
                );
            }
            assert!(sent.is_empty());
        }
    }

    #[test]
    fn panel_negotiates_actor_extensions_without_a_party_and_on_the_same_channel() {
        use super::{read_frame, HELLO};
        use crate::ig_api::{login::Outcome, party};
        use crate::sessions::Watch;

        let initial = approach_snapshot("Test", 1, 0, 20);
        for party_supported in [false, true] {
            let caps = 0x1c1ff | if party_supported { 0x2000 } else { 0 };
            let mut input = ack(1, caps, 1);
            let mut world = initial[..22 + actor(20, 1, "Test", 20).len()].to_vec();
            world.push(7);
            for value in [15u32, 90, 0, 3, 5] {
                world.extend(value.to_le_bytes());
            }
            world.extend(1234u64.to_le_bytes());
            world.extend([0; 8]);
            input.extend(session_list(1001, 42, 3));
            input.extend(frame(0x53, 1002, &world));
            if party_supported {
                let mut payload = Vec::new();
                for n in [7u32, 0, 1, 1, 9] {
                    payload.extend(n.to_le_bytes());
                }
                payload.push(1);
                payload.extend([0; 13]);
                input.extend(frame(0x5a, 1003, &payload));
            }
            let outcome = Outcome {
                stream: FragmentedStream::new(input),
                agent: HelloAck {
                    version: "0.1.230".into(),
                    capabilities: caps,
                    session_count: 0,
                },
                session: Session { id: 7, pid: 42 },
                snapshot: Some(world_snapshot(&initial, 7).unwrap()),
                selection: None,
            };
            let watch = Watch::default();
            let mut position_logged = false;
            let outcome = party::supervise(
                outcome,
                WorldFormat::default(),
                1,
                &watch,
                || panic!("неожиданное переподключение"),
                |event| {
                    position_logged |=
                        event.contains("incarnation=3 position_revision=5 position_tick_ms=1234");
                    if event == "event=panel_first_refresh" {
                        watch.stop();
                    }
                    Ok(())
                },
            )
            .unwrap();
            let current = watch.latest().unwrap();
            assert_eq!(current.class_id, Some(0));
            assert_eq!(current.vitals.cp, [15, 90]);
            assert!(position_logged);
            let mut sent = outcome.stream.outgoing.as_slice();
            let (kind, _, hello) = read_frame(&mut sent).unwrap();
            assert_eq!(kind, HELLO);
            let expected = if party_supported { 0x38u32 } else { 0x30 };
            assert_eq!(hello[4..], expected.to_le_bytes());
        }
    }

    #[test]
    fn panel_reconnects_to_the_same_identity_without_replaying_commands() {
        use crate::ig_api::{login::Outcome, party};
        use crate::sessions::Watch;
        let world = approach_snapshot("Test", 1, 0, 20);
        for pid in [42, 43] {
            let hello = || HelloAck {
                version: "test".into(),
                capabilities: 0x3ff,
                session_count: 1,
            };
            let watch = Watch::default();
            watch.paused.store(true, Ordering::Release);
            watch.step_busy.store(true, Ordering::Release);
            let outcome = Outcome {
                stream: FragmentedStream::new(Vec::new()),
                agent: hello(),
                session: Session { id: 7, pid: 42 },
                snapshot: Some(world_snapshot(&world, 7).unwrap()),
                selection: None,
            };
            let mut input = session_list(1001, pid, 3);
            input.extend(frame(0x53, 1002, &world));
            let result = party::supervise(
                outcome,
                WorldFormat::default(),
                1,
                &watch,
                || Ok((FragmentedStream::new(input), hello())),
                |event| {
                    if event == "event=panel_first_refresh" {
                        watch.stop();
                    }
                    Ok(())
                },
            );
            assert!(watch.paused.load(Ordering::Acquire));
            assert!(!watch.step_busy.load(Ordering::Acquire));
            if pid == 42 {
                assert!(sent_commands(result.unwrap().stream).is_empty());
                assert_eq!(watch.latest().unwrap().pid, pid);
            } else {
                assert!(result.is_err());
                assert!(!watch.has_sample());
            }
        }
    }

    #[test]
    fn panel_manual_step_sends_exactly_one_move_then_a_single_selection() {
        use crate::ig_api::{login::Outcome, party};
        use crate::sessions::Watch;
        let root =
            crate::run_log::create_run_directory(&std::env::temp_dir(), "panel-test").unwrap();
        let run = root.join("kit/logs/attempt");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(root.join("20_18.l2j"), [0u8, 0, 0].repeat(65536)).unwrap();
        crate::geodata::build(
            &root,
            &root.join("data/interlude.geodata.db"),
            "20_18",
            |_| Ok(()),
        )
        .unwrap();
        let mut input = Vec::new();
        let world = |revision, target, x| approach_snapshot_at("Test", revision, target, x, 600);
        let mut initial = world_snapshot(&world(1, 0, 100), 7).unwrap();
        initial.run_dir = Some((run, false));
        for (seq, revision, target, x) in [
            (1001, 1, 0, 100),
            (1003, 1, 0, 100),
            (1006, 2, 0, 164),
            (1008, 2, 0, 164),
            (1011, 3, 40, 164),
        ] {
            input.extend(session_list(seq, 42, 3));
            input.extend(frame(0x53, seq + 1, &world(revision, target, x)));
            if seq == 1003 {
                input.extend(movement_event(6, 20, 2, 164));
                input.extend(action_ack(1005));
            }
            if seq == 1008 {
                input.extend(action_ack(1010));
            }
        }
        let watch = Watch::default();
        let mut outcome = Outcome {
            stream: FragmentedStream::new(input),
            agent: HelloAck {
                version: "v".into(),
                capabilities: 0x3ff,
                session_count: 1,
            },
            session: Session { id: 7, pid: 42 },
            snapshot: Some(initial),
            selection: None,
        };
        let mut events = Vec::new();
        let result = party::monitor(
            &mut outcome,
            WorldFormat::default(),
            1,
            &watch,
            &mut super::super::step::Trial::new(1, false),
            |event| {
                events.push(event.to_owned());
                if event == "event=panel_first_refresh" {
                    assert!(!watch.step_requested.load(Ordering::Acquire));
                    assert!(watch.request_step());
                }
                if event.starts_with("event=step_finished") {
                    watch.stop();
                }
                Ok(())
            },
        );
        std::fs::remove_dir_all(root).unwrap();
        assert!(result.is_ok(), "{result:?} {events:?}");
        let commands = sent_commands(outcome.stream);
        assert_eq!(commands.len(), 2, "{events:?}");
        assert_eq!(&commands[0][..2], &24u16.to_le_bytes());
        assert_eq!(commands[1], vec![6, 0, 40, 0, 0, 0]);
        assert!(watch.action.lock().unwrap().contains("подтверждены"));
    }

    fn session_list(seq: u32, pid: u32, phase: u8) -> Vec<u8> {
        let mut reply = 1u16.to_le_bytes().to_vec();
        reply.extend(7u32.to_le_bytes());
        reply.extend(pid.to_le_bytes());
        reply.push(phase);
        reply.extend(1u32.to_le_bytes());
        reply.extend([0; 4]);
        frame(0x51, seq, &reply)
    }

    fn characters(seq: u32, slots: &[(u32, &str, u32)], state: &[u8]) -> Vec<u8> {
        let mut reply = 7u32.to_le_bytes().to_vec();
        reply.extend([0; 4]);
        reply.extend((slots.len() as u16).to_le_bytes());
        for (slot, name, id) in slots {
            reply.extend(slot.to_le_bytes());
            put_string(&mut reply, name).unwrap();
            reply.extend(id.to_le_bytes());
        }
        reply.extend(state);
        reply.extend([0; 2]);
        frame(0x55, seq, &reply)
    }

    fn selected_character(name: &str, id: u32) -> Vec<u8> {
        let mut data = 7u32.to_le_bytes().to_vec();
        data.extend(42u32.to_le_bytes());
        data.extend(2u16.to_le_bytes());
        data.extend(24u16.to_le_bytes());
        put_string(&mut data, name).unwrap();
        data.extend(id.to_le_bytes());
        frame(0x40, 0, &data)
    }

    fn roster_event(session: u32, revision: u32) -> Vec<u8> {
        let mut data = session.to_le_bytes().to_vec();
        data.extend(revision.to_le_bytes());
        data.extend(4u16.to_le_bytes());
        data.extend(1u16.to_le_bytes());
        data.extend(1u32.to_le_bytes());
        put_string(&mut data, "Pawn").unwrap();
        data.extend(77u32.to_le_bytes());
        frame(0x40, 0, &data)
    }

    fn selection_input() -> Vec<u8> {
        let mut input = character_phase(100001, 2);
        input.extend(characters(100002, &[(1, "Pawn", 77)], &[1, 0, 0]));
        input.extend(character_phase(100003, 2));
        input.extend(characters(100004, &[(1, "Pawn", 77)], &[1, 0, 0]));
        input
    }

    fn run_selection(
        stream: &mut FragmentedStream,
        cancelled: &std::sync::atomic::AtomicBool,
        record: impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        use super::super::characters::{enter, EntryRequest};
        enter(
            stream,
            EntryRequest {
                panel: None,
                session: &super::Session { id: 7, pid: 12 },
                server: 1,
                name: "Pawn",
                policy: SlotPolicy::Existing,
            },
            cancelled,
            || panic!("неожиданное переподключение при выборе"),
            record,
        )
        .map(|_| ())
    }

    fn sent_commands(stream: FragmentedStream) -> Vec<Vec<u8>> {
        let mut sent = Cursor::new(stream.outgoing);
        let mut commands = Vec::new();
        while sent.position() < sent.get_ref().len() as u64 {
            let (kind, _, bytes) = super::read_frame(&mut sent).unwrap();
            if kind == 0x30 {
                commands.push(bytes[8..].to_vec());
            }
        }
        commands
    }

    #[test]
    fn managed_login_uses_the_requested_name_without_a_menu_profile() {
        let rows = [(0, "Other", 1), (3, "Scout", 1)];
        let mut input = ack(1, 0x1ff, 1);
        input.extend(frame(0x11, 2, &[7, 0, 0, 0, 0, 0, 0, 0, 12, 0, 0, 0, 0, 0]));
        input.extend(character_phase(100001, 2));
        input.extend(characters(100002, &rows, &[1, 0, 0]));
        input.extend(character_phase(100003, 2));
        input.extend(characters(100004, &rows, &[1, 0, 0]));
        input.extend(action_ack(100005));
        input.extend(selected_character("Scout", 20));
        input.extend(character_phase(100006, 2));
        input.extend(action_ack(100007));
        input.extend(character_phase(100008, 3));
        input.extend(character_phase(3, 3));
        input.extend(frame(0x53, 4, &approach_snapshot("Scout", 1, 0, 0)));
        input.extend(characters(5, &rows, &[1, 0, 0]));
        let mut stream = FragmentedStream::new(input);
        let agent = hello(&mut stream).unwrap();
        let login = Login::prepare(
            "l2.exe",
            Backend::EnginePacket,
            1,
            "Scout",
            Some(("user", "pw")),
            "logs",
            Some(SlotPolicy::Existing),
        )
        .unwrap();
        let outcome = login
            .run(
                stream,
                agent,
                WorldFormat::default(),
                Control {
                    panel: None,
                    cancelled: &AtomicBool::new(false),
                    launched_session: &AtomicU32::new(0),
                },
                || panic!("неожиданное восстановление"),
                |_| Ok(()),
            )
            .unwrap();
        assert_eq!(outcome.snapshot.unwrap().own_name, "Scout");
        let choice = outcome.selection.unwrap();
        assert!(!choice.created && !choice.recovered);
        let mut sent = Cursor::new(&outcome.stream.outgoing);
        super::read_frame(&mut sent).unwrap();
        let (_, _, payload) = super::read_frame(&mut sent).unwrap();
        assert!(payload.ends_with(&6u32.to_le_bytes()));
        assert_eq!(
            sent_commands(outcome.stream),
            [vec![17, 0, 3, 0, 0, 0], vec![8, 0]]
        );
    }

    #[test]
    fn reconnect_rejects_a_changed_profile_before_reusing_the_session() {
        let mut input = ack(1, 0x1ff, 1);
        input.extend(frame(0x11, 2, &[7, 0, 0, 0, 0, 0, 0, 0, 12, 0, 0, 0, 0, 0]));
        input.extend(character_phase(100001, 2));
        input.extend(characters(100002, &[(1, "Scout", 1)], &[1, 0, 0]));
        let mut stream = FragmentedStream::new(input);
        let agent = hello(&mut stream).unwrap();
        let mut restored = FragmentedStream::new(ack(1, 0x1bf, 1));
        let launched_session = AtomicU32::new(0);
        let login = Login::prepare(
            "l2.exe",
            Backend::EnginePacket,
            1,
            "Scout",
            Some(("user", "pw")),
            "logs",
            Some(SlotPolicy::Recover),
        )
        .unwrap();
        let error = login
            .run(
                &mut stream,
                agent,
                WorldFormat::default(),
                Control {
                    panel: None,
                    cancelled: &AtomicBool::new(false),
                    launched_session: &launched_session,
                },
                || {
                    let changed = hello(&mut restored)?;
                    Ok((&mut restored, changed))
                },
                |_| Ok(()),
            )
            .err()
            .unwrap();
        assert!(error.starts_with("ERR-IG-027:"));
        assert_eq!(launched_session.load(Ordering::Acquire), 7);
        assert!(sent_commands(stream).is_empty());
        let mut sent = Cursor::new(restored.outgoing);
        assert_eq!(super::read_frame(&mut sent).unwrap().0, 1);
        assert_eq!(sent.position() as usize, sent.get_ref().len());
    }

    #[test]
    fn managed_login_refuses_missing_capability_or_cancellation_before_launch() {
        for cancelled in [false, true] {
            let mut stream = FragmentedStream::new(Vec::new());
            let agent = HelloAck {
                version: "test".into(),
                capabilities: if cancelled { 0x1ff } else { 0x1bf },
                session_count: 0,
            };
            let launched_session = AtomicU32::new(0);
            let login = Login::prepare(
                "l2.exe",
                Backend::EnginePacket,
                1,
                "Scout",
                Some(("user", "pw")),
                "logs",
                Some(SlotPolicy::Existing),
            )
            .unwrap();
            let error = login
                .run(
                    &mut stream,
                    agent,
                    WorldFormat::default(),
                    Control {
                        panel: None,
                        cancelled: &AtomicBool::new(cancelled),
                        launched_session: &launched_session,
                    },
                    || panic!("неожиданное восстановление"),
                    |_| Ok(()),
                )
                .err()
                .unwrap();
            assert!(error.starts_with(if cancelled {
                "ERR-IG-025:"
            } else {
                "ERR-IG-032:"
            }));
            assert!(stream.outgoing.is_empty());
            assert_eq!(launched_session.load(Ordering::Acquire), 0);
        }
    }

    #[test]
    fn repeated_list_retries_selection_after_delay_using_the_updated_slot() {
        let mut input = selection_input();
        input.extend(roster_event(7, 41));
        input.extend(action_ack(100005));
        input.extend(character_phase(100006, 2));
        input.extend(character_phase(100007, 2));
        input.extend(characters(100008, &[(2, "Pawn", 77)], &[1, 0, 0]));
        input.extend(action_ack(100009));
        input.extend(roster_event(7, 41));
        input.extend(character_phase(100010, 2));
        input.extend(selected_character("Pawn", 91));
        input.extend(character_phase(100011, 2));
        input.extend(action_ack(100012));
        input.extend(character_phase(100013, 3));
        let mut stream = FragmentedStream::new(input);
        let mut events = Vec::new();
        let started = std::time::Instant::now();
        run_selection(
            &mut stream,
            &std::sync::atomic::AtomicBool::new(false),
            |event| {
                events.push(event.to_owned());
                Ok(())
            },
        )
        .unwrap();
        assert!(started.elapsed() >= std::time::Duration::from_millis(1500));
        assert!(events.iter().any(|e| e.contains("attempt=1 delay_ms=500")));
        assert!(events.iter().any(|e| e.contains("attempt=2 delay_ms=1000")));
        assert_eq!(
            sent_commands(stream),
            [vec![17, 0, 1, 0, 0, 0], vec![17, 0, 2, 0, 0, 0], vec![8, 0],]
        );
    }

    #[test]
    fn silence_and_another_sessions_list_do_not_trigger_selection() {
        let mut input = selection_input();
        input.extend(action_ack(100005));
        input.extend(character_phase(100006, 2));
        input.extend(roster_event(8, 41));
        input.extend(character_phase(100007, 2));
        input.extend(selected_character("Pawn", 91));
        input.extend(character_phase(100008, 3));
        let mut stream = FragmentedStream::new(input);
        run_selection(
            &mut stream,
            &std::sync::atomic::AtomicBool::new(false),
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(sent_commands(stream), [vec![17, 0, 1, 0, 0, 0]]);
    }

    #[test]
    fn late_confirmation_during_slot_refresh_prevents_duplicate_selection() {
        let mut input = selection_input();
        input.extend(action_ack(100005));
        input.extend(roster_event(7, 41));
        input.extend(character_phase(100006, 2));
        input.extend(character_phase(100007, 2));
        input.extend(selected_character("Pawn", 91));
        input.extend(characters(100008, &[], &[0, 0, 0]));
        input.extend(action_ack(100009));
        input.extend(character_phase(100010, 2));
        input.extend(character_phase(100011, 3));
        let mut stream = FragmentedStream::new(input);
        run_selection(
            &mut stream,
            &std::sync::atomic::AtomicBool::new(false),
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(sent_commands(stream), [vec![17, 0, 1, 0, 0, 0], vec![8, 0]]);
    }

    #[test]
    fn cancelling_the_second_wait_stops_before_another_request() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let mut input = selection_input();
        input.extend(action_ack(100005));
        input.extend(roster_event(7, 41));
        input.extend(character_phase(100006, 2));
        let mut stream = FragmentedStream::new(input);
        let cancelled = AtomicBool::new(false);
        let error = run_selection(&mut stream, &cancelled, |event| {
            if event.contains("attempt=2 delay_ms=1000") {
                cancelled.store(true, Ordering::Release);
            }
            Ok(())
        })
        .unwrap_err();
        assert!(error.contains("отменён оператором"));
        assert_eq!(sent_commands(stream), [vec![17, 0, 1, 0, 0, 0]]);
    }

    #[test]
    fn a_changed_session_or_reassigned_slot_stops_the_retry() {
        for changed_session in [true, false] {
            let mut input = selection_input();
            input.extend(action_ack(100005));
            input.extend(roster_event(7, 41));
            input.extend(character_phase(100006, 2));
            if changed_session {
                input.extend(frame(0x51, 100007, &0u16.to_le_bytes()));
            } else {
                input.extend(character_phase(100007, 2));
                input.extend(characters(100008, &[(1, "Other", 77)], &[1, 0, 0]));
            }
            let mut stream = FragmentedStream::new(input);
            let error = run_selection(
                &mut stream,
                &std::sync::atomic::AtomicBool::new(false),
                |_| Ok(()),
            )
            .unwrap_err();
            assert!(error.contains(if changed_session {
                "сессия отсутствует"
            } else {
                "исчез из списка"
            }));
            assert_eq!(sent_commands(stream), [vec![17, 0, 1, 0, 0, 0]]);
        }
    }

    #[test]
    fn five_returned_lists_exhaust_only_the_slot_selection_budget() {
        let mut input = character_phase(100001, 2);
        let rows = [(1, "Pawn", 77)];
        input.extend(characters(100002, &rows, &[1, 0, 0]));
        for index in 0..5 {
            let seq = 100003 + index * 4;
            input.extend(character_phase(seq, 2));
            input.extend(characters(seq + 1, &rows, &[1, 0, 0]));
            input.extend(action_ack(seq + 2));
            input.extend(roster_event(7, 41 + index));
            input.extend(character_phase(seq + 3, 2));
        }
        let mut stream = FragmentedStream::new(input);
        let mut waits = Vec::new();
        let error = run_selection(
            &mut stream,
            &std::sync::atomic::AtomicBool::new(false),
            |event| {
                if let Some((_, delay)) = event.split_once("delay_ms=") {
                    waits.push(delay.parse::<u64>().unwrap());
                }
                Ok(())
            },
        )
        .unwrap_err();
        assert!(error.contains("после пяти попыток"));
        assert_eq!(waits, [500, 1000, 2000, 4000, 5000]);
        assert_eq!(sent_commands(stream), vec![vec![17, 0, 1, 0, 0, 0]; 5]);
    }

    #[test]
    fn ls_shared_roster_id_selects_only_the_named_slot_and_checks_confirmation() {
        use super::super::characters::{enter, EntryRequest};
        use crate::release_login::Acceptance;

        for confirmed in ["Pawn", "Other"] {
            let rows = [(0, "Other", 77), (1, "pAwN", 77), (2, "Third", 77)];
            let mut input = character_phase(100001, 2);
            input.extend(characters(100002, &rows, &[1, 0, 0]));
            input.extend(character_phase(100003, 2));
            input.extend(characters(100004, &rows, &[1, 0, 0]));
            input.extend(action_ack(100005));
            input.extend(selected_character(confirmed, 91));
            input.extend(character_phase(100006, 3));
            let mut stream = FragmentedStream::new(input);
            let mut events = Vec::new();
            let result = enter(
                &mut stream,
                EntryRequest {
                    panel: None,
                    session: &super::Session { id: 7, pid: 12 },
                    server: 1,
                    name: Acceptance::Existing.character(),
                    policy: slot_policy(Acceptance::Existing),
                },
                &std::sync::atomic::AtomicBool::new(false),
                || panic!("переподключение при обычном входе"),
                |event| {
                    events.push(event.to_owned());
                    Ok(())
                },
            );
            if confirmed == "Pawn" {
                assert!(result.is_ok(), "{:?}", result.err());
            } else {
                assert!(result.err().unwrap().contains("другой персонаж"));
            }
            assert!(events.iter().any(|e| e.contains("distinct_ids=1")));
            assert!(events
                .iter()
                .all(|e| !e.contains("Other") && !e.contains("Third")));
            let mut sent = Cursor::new(stream.outgoing);
            let mut commands = Vec::new();
            while sent.position() < sent.get_ref().len() as u64 {
                let (kind, _, bytes) = super::read_frame(&mut sent).unwrap();
                if kind == 0x30 {
                    commands.push(bytes[8..].to_vec());
                }
            }
            assert_eq!(commands, [vec![17, 0, 1, 0, 0, 0]]);
        }
    }

    #[test]
    fn one_creation_survives_disconnect_and_selects_the_refreshed_slot() {
        use crate::release_login::Acceptance;
        let session = super::Session { id: 7, pid: 12 };
        let request = launch_payload(
            "l2.exe",
            Backend::EnginePacket,
            1,
            "EidolonTest",
            Some(("user", "pw")),
            "logs",
            false,
        )
        .unwrap();
        assert!(request.ends_with(&6u32.to_le_bytes()));
        for ack in [false, true] {
            let mut first = character_phase(100001, 2);
            first.extend(characters(100002, &[(0, "Pawn", 1)], &[1, 0, 0]));
            if ack {
                first.extend(action_ack(100003));
            }
            let mut second = character_phase(100004, 2);
            second.extend(characters(100005, &[(0, "Pawn", 1)], &[1, 0, 1]));
            second.extend(character_phase(100006, 2));
            second.extend(characters(
                100007,
                &[(0, "Pawn", 1), (4, "EidolonTest", 1)],
                &[1, 1, 1, 0, 0, 0, 0, 0],
            ));
            second.extend(character_phase(100008, 2));
            second.extend(characters(
                100009,
                &[(0, "Pawn", 1), (4, "EidolonTest", 1)],
                &[1, 1, 1, 0, 0, 0, 0, 0],
            ));
            second.extend(selected_character("EidolonTest", 19));
            second.extend(action_ack(100010));
            second.extend(character_phase(100011, 2));
            second.extend(action_ack(100012));
            second.extend(character_phase(100013, 3));
            let mut creates = 0;
            let mut states = Vec::new();
            let (stream, choice) = super::super::characters::enter(
                FragmentedStream::new(first),
                super::super::characters::EntryRequest {
                    panel: None,
                    session: &session,
                    server: 1,
                    name: Acceptance::Create.character(),
                    policy: slot_policy(Acceptance::Create),
                },
                &std::sync::atomic::AtomicBool::new(false),
                || Ok(FragmentedStream::new(second)),
                |line| {
                    creates += usize::from(line.contains("event=create_requested"));
                    if line.starts_with("event=roster_state ") {
                        states.push(line.to_owned());
                    }
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(creates, 1);
            assert_eq!(states.len(), 3);
            assert!(states[0].contains("seq=100002 after_create=false count=1 found=false list_ready=true creation_pending=false has_creation=false"));
            assert!(states[1].contains("seq=100005 after_create=true count=1 found=false list_ready=true creation_pending=true has_creation=false"));
            assert!(states[2].contains("seq=100007 after_create=true count=2 found=true list_ready=true creation_pending=false has_creation=true creation_ok=true creation_reason=0"));
            assert!(states
                .iter()
                .all(|line| !line.contains("Pawn") && !line.contains("EidolonTest")));
            assert!(choice.created && choice.recovered);
            let mut sent = Cursor::new(stream.outgoing);
            let mut commands = Vec::new();
            while sent.position() < sent.get_ref().len() as u64 {
                let (kind, _, bytes) = super::read_frame(&mut sent).unwrap();
                if kind == 0x30 {
                    commands.push(bytes[8..].to_vec());
                }
            }
            assert_eq!(commands, [vec![17, 0, 4, 0, 0, 0], vec![8, 0]]);
        }
    }

    #[test]
    fn panel_creation_handles_empty_roster_and_refuses_existing_name() {
        use super::super::characters::{enter, EntryRequest};
        let session = Session { id: 7, pid: 12 };
        for exists in [true, false] {
            let mut first = character_phase(100001, 2);
            let rows = [(0, "Hero", 6)];
            first.extend(characters(
                100002,
                if exists { &rows } else { &[] },
                &[1, 0, 0],
            ));
            // После единственного создания теряем ответ. Единственное продолжение — сверка.
            let mut second = character_phase(100004, 2);
            let created = [1, 1, 1, 0, 0, 0, 0, 0];
            second.extend(characters(100005, &rows, &created));
            second.extend(character_phase(100006, 2));
            second.extend(characters(100007, &rows, &created));
            second.extend(selected_character("Hero", 6));
            second.extend(action_ack(100008));
            second.extend(character_phase(100009, 3));
            let mut first = FragmentedStream::new(first);
            let mut second = FragmentedStream::new(second);
            let result = enter(
                &mut first,
                EntryRequest {
                    panel: None,
                    session: &session,
                    server: 1,
                    name: "Hero",
                    policy: SlotPolicy::CreateNew,
                },
                &AtomicBool::new(false),
                || Ok(&mut second),
                |_| Ok(()),
            );
            if exists {
                assert!(result.err().unwrap().contains("имя уже"));
                assert!(sent_commands(first).is_empty());
            } else {
                let choice = result.unwrap().1;
                assert!(choice.created && choice.recovered);
                let commands = sent_commands(first);
                assert_eq!(commands.len(), 1);
                assert_eq!(commands[0][..2], 16u16.to_le_bytes());
                assert_eq!(sent_commands(second), [vec![17, 0, 0, 0, 0, 0]]);
            }
        }
    }

    #[test]
    fn restored_creation_refusal_is_logged_before_stopping_without_selection() {
        use crate::release_login::Acceptance;
        let mut first = character_phase(100001, 2);
        first.extend(characters(100002, &[(0, "Pawn", 1)], &[1, 0, 0]));
        first.extend(action_ack(100003));
        let mut second = character_phase(100004, 2);
        second.extend(characters(
            100005,
            &[(0, "Pawn", 1)],
            &[1, 1, 0, 7, 0, 0, 0, 0],
        ));
        let mut log = Vec::new();
        let error = super::super::characters::enter(
            FragmentedStream::new(first),
            super::super::characters::EntryRequest {
                panel: None,
                session: &Session { id: 7, pid: 12 },
                server: 1,
                name: Acceptance::Create.character(),
                policy: slot_policy(Acceptance::Create),
            },
            &AtomicBool::new(false),
            || Ok(FragmentedStream::new(second)),
            |line| {
                log.push(line.to_owned());
                Ok(())
            },
        )
        .err()
        .unwrap();
        assert!(error.contains("reason=7"));
        assert!(log
            .last()
            .unwrap()
            .ends_with("has_creation=true creation_ok=false creation_reason=7"));
        assert_eq!(
            log.iter()
                .filter(|line| line.starts_with("event=create_requested "))
                .count(),
            1
        );
    }

    #[test]
    fn missing_character_full_or_ambiguous_list_cannot_create() {
        use crate::release_login::Acceptance;
        let session = super::Session { id: 7, pid: 12 };
        for (case, rows) in [
            (Acceptance::Create, vec![]),
            (
                Acceptance::Create,
                vec![
                    (0, "Pawn", 1),
                    (1, "a", 2),
                    (2, "b", 3),
                    (3, "c", 4),
                    (4, "d", 5),
                    (5, "e", 6),
                    (6, "f", 7),
                ],
            ),
            (Acceptance::Create, vec![(0, "Pawn", 1), (0, "Other", 2)]),
            (Acceptance::Create, vec![(0, "Pawn", 1), (1, "PAWN", 2)]),
            (Acceptance::Create, vec![(0, "Pawn", 1), (1, " ", 1)]),
            (Acceptance::Create, vec![(0, "Pawn", 0)]),
            (Acceptance::Repeat, vec![(0, "Pawn", 1), (4, "Other", 1)]),
            (Acceptance::Recover, vec![(0, "Pawn", 1)]),
        ] {
            let mut input = character_phase(100001, 2);
            input.extend(characters(100002, &rows, &[1, 0, 0]));
            let error = super::super::characters::enter(
                FragmentedStream::new(input),
                super::super::characters::EntryRequest {
                    panel: None,
                    session: &session,
                    server: 1,
                    name: case.character(),
                    policy: slot_policy(case),
                },
                &std::sync::atomic::AtomicBool::new(false),
                || panic!("неожиданный повтор"),
                |line| {
                    assert!(!line.contains("event=create_requested"));
                    Ok(())
                },
            )
            .err()
            .unwrap();
            assert!(error.starts_with("ERR-IG-022:"), "{error}");
        }
    }

    #[test]
    fn operator_stop_after_roster_prevents_creation_before_channel_shutdown() {
        use super::super::characters::{enter, EntryRequest};
        use crate::release_login::Acceptance;
        use std::sync::atomic::{AtomicBool, Ordering};

        let cancelled = AtomicBool::new(false);
        let mut input = character_phase(100001, 2);
        input.extend(characters(100002, &[(0, "Pawn", 1)], &[1, 0, 0]));
        let mut stream = FragmentedStream::new(input);
        let request = EntryRequest {
            panel: None,
            session: &super::Session { id: 7, pid: 12 },
            server: 1,
            name: Acceptance::Create.character(),
            policy: slot_policy(Acceptance::Create),
        };
        let result = enter(
            &mut stream,
            request,
            &cancelled,
            || panic!("после отмены переподключение запрещено"),
            |line| {
                if line.starts_with("event=initial_roster ") {
                    cancelled.store(true, Ordering::Release);
                }
                Ok(())
            },
        );
        assert!(result.err().unwrap().starts_with("ERR-IG-025:"));
        let mut expected = frame(0x50, 100001, &[]);
        expected.extend(frame(0x54, 100002, &7u32.to_le_bytes()));
        assert_eq!(stream.outgoing, expected);
    }

    #[test]
    fn existing_slot_is_never_created_again_and_reconnect_uses_the_same_session() {
        use crate::release_login::Acceptance;
        let session = super::Session { id: 7, pid: 12 };
        for case in [Acceptance::Create, Acceptance::Recover, Acceptance::Repeat] {
            let roster = [(0, "Pawn", 1), (4, "EidolonTest", 1)];
            let mut first = character_phase(100001, 2);
            first.extend(characters(100002, &roster, &[1, 0, 0]));
            let mut second = character_phase(100003, 2);
            second.extend(characters(
                100004,
                &[(0, "Pawn", 22), (2, "EidolonTest", 22)],
                &[1, 0, 0],
            ));
            let restored = case == Acceptance::Recover;
            let seq = if restored { 100005 } else { 100003 };
            let source = if restored { &mut second } else { &mut first };
            source.extend(character_phase(seq, 2));
            let current = if restored {
                [(0, "Pawn", 22), (2, "EidolonTest", 22)]
            } else {
                roster
            };
            source.extend(characters(seq + 1, &current, &[1, 0, 0]));
            source.extend(action_ack(seq + 2));
            source.extend(selected_character("EidolonTest", 19));
            source.extend(character_phase(seq + 3, 3));
            let (stream, choice) = super::super::characters::enter(
                FragmentedStream::new(first),
                super::super::characters::EntryRequest {
                    panel: None,
                    session: &session,
                    server: 1,
                    name: case.character(),
                    policy: slot_policy(case),
                },
                &std::sync::atomic::AtomicBool::new(false),
                || {
                    assert!(restored);
                    Ok(FragmentedStream::new(second))
                },
                |line| {
                    assert!(!line.contains("event=create_requested"));
                    Ok(())
                },
            )
            .unwrap();
            assert!(!choice.created);
            assert_eq!(choice.recovered, restored);
            let mut sent = Cursor::new(stream.outgoing);
            let mut commands = Vec::new();
            while sent.position() < sent.get_ref().len() as u64 {
                let (kind, _, bytes) = super::read_frame(&mut sent).unwrap();
                if kind == 0x30 {
                    commands.push(bytes[8..].to_vec());
                }
            }
            let expected_slot = if restored { 2 } else { 4 };
            assert_eq!(commands, [vec![17, 0, expected_slot, 0, 0, 0]]);
        }
    }

    fn movement_reports(
        seq: u32,
        revision: u32,
        origin: [i32; 3],
        destination: [i32; 3],
        actual: [i32; 3],
    ) -> Vec<u8> {
        let tick = u64::from(seq) * 10;
        let mut requested = movement_header(revision, 8);
        requested.extend(seq.to_le_bytes());
        requested.extend(movement_epoch(tick));
        let mut observed = movement_header(revision, 9);
        observed.extend(movement_epoch(tick + 1));
        observed.push(1);
        for v in destination.into_iter().chain(origin) {
            observed.extend(v.to_le_bytes());
        }
        let mut report = movement_header(revision, 10);
        report.extend(movement_epoch(tick + 2));
        for v in actual.into_iter().chain([0]) {
            report.extend(v.to_le_bytes());
        }
        [requested, observed, report]
            .into_iter()
            .flat_map(|data| frame(0x40, 0, &data))
            .collect()
    }

    fn approach_input(position_event: u16) -> Vec<u8> {
        let mut input = frame(0x53, 6, &approach_snapshot("Pawn", 2, 0, 0));
        input.extend(action_ack(7)); // TargetSelect.
        input.extend(frame(0x53, 8, &approach_snapshot("Pawn", 3, 30, 0)));
        input.extend(movement_event(position_event, 20, 4, 190));
        if position_event == 6 {
            input.extend(movement_reports(9, 4, [0; 3], [200, 0, 0], [190, 0, 0]));
        }
        input.extend(action_ack(9)); // MoveTo.
        input.extend(frame(0x53, 10, &approach_snapshot("Pawn", 4, 30, 190)));
        input
    }

    fn movement_event(kind: u16, object_id: u32, revision: u32, x: i32) -> Vec<u8> {
        let mut position = 7u32.to_le_bytes().to_vec();
        position.extend(revision.to_le_bytes());
        position.extend(2u16.to_le_bytes()); // SessionEvent::World.
        position.extend(kind.to_le_bytes());
        position.extend(object_id.to_le_bytes());
        position.extend(x.to_le_bytes());
        position.extend([0; 8]); // Y и Z.
        if matches!(kind, 6 | 25) {
            position.extend([0; 4]); // Направление.
        }
        frame(0x40, 0, &position)
    }

    fn npc_approach_event(revision: u32, actor: u32) -> Vec<u8> {
        let mut event = movement_header(revision, 2);
        event.extend(26u16.to_le_bytes()); // MovedToPawn.
        event.extend(actor.to_le_bytes());
        event.extend(30u32.to_le_bytes());
        event.extend(3000u32.to_le_bytes());
        event.extend([0; 12]);
        frame(0x40, 0, &event)
    }

    fn npc_dialog_event(id: u32) -> Vec<u8> {
        let mut event = movement_header(111, 2);
        event.extend(32u16.to_le_bytes()); // NpcDialog.
        event.extend(id.to_le_bytes());
        event.extend(0u32.to_le_bytes()); // Длины HTML и действий передаются как u32.
        event.extend(1u16.to_le_bytes());
        event.extend(4u32.to_le_bytes());
        event.extend(b"test");
        frame(0x40, 0, &event)
    }

    fn direct_selection_log(scene: &[u8], replies: Vec<u8>) -> Vec<String> {
        let mut input = frame(0x53, 6, scene);
        input.extend(action_ack(7));
        input.extend(replies);
        let mut stream = FragmentedStream::new(input);
        let session = Session { id: 7, pid: 42 };
        let initial = world_snapshot(scene, 7).unwrap();
        let mut log = Vec::new();
        approach_nearest(&mut stream, &session, initial, 80, None, |event| {
            log.push(event.to_owned());
            Ok(())
        })
        .unwrap();
        assert_eq!(
            stream.incoming.position(),
            stream.incoming.get_ref().len() as u64
        );
        // Ровно один TargetSelect. Ни второй выбор, ни Action, ни движение не нужны.
        assert_eq!(sent_commands(stream), [vec![6, 0, 30, 0, 0, 0]]);
        log
    }

    #[test]
    fn direct_selection_accepts_nearby_npc_dialog_without_target_change() {
        // 301 в 0.2.102. Ответ на выбор пришёл между двумя снимками с target_id=0.
        for distance in [11, 80] {
            let scene = |revision| approach_snapshot_at("Pawn", revision, 0, 0, distance);
            let mut replies = frame(0x53, 8, &scene(109));
            replies.extend(npc_approach_event(110, 20));
            replies.extend(npc_dialog_event(30));
            replies.extend(frame(0x53, 9, &scene(112)));
            let log = direct_selection_log(&scene(106), replies);
            assert!(log.iter().any(|line| line.contains(
                "event=npc_interaction_confirmed id=30 revision=111 correlation=object_id"
            )));
            assert!(!log
                .iter()
                .any(|line| line.starts_with("event=target_confirmed ")));
            assert!(log.last().unwrap().ends_with("radius=80 moved=false"));
        }
    }

    #[test]
    fn direct_selection_waits_for_real_selection_when_dialog_is_not_proof() {
        let own = npc_approach_event(110, 20);
        let page = npc_dialog_event(30);
        let pair = [own.clone(), page.clone()].concat();
        let scene = approach_snapshot_at("Pawn", 106, 0, 0, 11);
        let nearby = approach_snapshot_at("Pawn", 112, 0, 0, 11);
        let mut attackable = scene.clone();
        // Последнее поле NPC перед количеством предметов в снимке.
        let flag = attackable.len() - 3;
        attackable[flag] = 1;
        let far = approach_snapshot_at("Pawn", 106, 0, 0, 81);
        let mut became_attackable = nearby.clone();
        became_attackable[flag] = 1;
        for (start, events, snapshot) in [
            (&scene, page.clone(), nearby.clone()),
            (&scene, own.clone(), nearby.clone()),
            (
                &scene,
                [npc_approach_event(106, 20), page.clone()].concat(),
                nearby.clone(),
            ),
            (
                &scene,
                [npc_approach_event(110, 40), page].concat(),
                nearby.clone(),
            ),
            (&scene, [own, npc_dialog_event(40)].concat(), nearby.clone()),
            (&attackable, pair.clone(), nearby.clone()),
            (&scene, pair.clone(), became_attackable),
            (&far, pair.clone(), nearby),
            (
                &scene,
                pair.clone(),
                approach_snapshot_at("Pawn", 112, 40, 0, 11),
            ),
            (
                &scene,
                pair.clone(),
                approach_snapshot_at("Pawn", 110, 0, 0, 11),
            ),
            (&scene, pair, approach_snapshot_at("Pawn", 112, 0, 0, 81)),
        ] {
            let mut replies = events;
            replies.extend(frame(0x53, 8, &snapshot));
            replies.extend(frame(
                0x53,
                9,
                &approach_snapshot_at("Pawn", 113, 30, 0, 11),
            ));
            let log = direct_selection_log(start, replies);
            assert!(log
                .iter()
                .any(|line| line == "event=target_confirmed id=30"));
            assert!(!log
                .iter()
                .any(|line| line.starts_with("event=npc_interaction_confirmed ")));
        }
    }

    #[test]
    fn pawn_targets_the_nearest_actor_and_confirms_arrival_by_client_report() {
        let initial_frame = approach_snapshot("Pawn", 1, 0, 0);
        let initial = world_snapshot(&initial_frame, 7).unwrap();
        let mut stream = FragmentedStream::new(approach_input(6));
        let mut log = Vec::new();
        let session = Session { id: 7, pid: 42 };
        approach_nearest(&mut stream, &session, initial, 80, None, |event| {
            log.push(event.to_owned());
            Ok(())
        })
        .unwrap();
        assert!(log
            .iter()
            .any(|line| line.contains("event=target_confirmed id=30")));
        assert!(log.last().unwrap().contains("position=[190, 0, 0]"));

        let mut expected = frame(0x52, 6, &7u32.to_le_bytes());
        expected.extend(frame(0x30, 7, b"\x07\0\0\0\x07\0\0\0\x06\0\x1e\0\0\0"));
        expected.extend(frame(0x52, 8, &7u32.to_le_bytes()));
        expected.extend(frame(
            0x30,
            9,
            b"\x07\0\0\0\x09\0\0\0\x18\0\0\0\0\0\0\0\0\0\0\0\0\0\xc8\0\0\0\0\0\0\0\0\0\0\0",
        ));
        expected.extend(frame(0x52, 10, &7u32.to_le_bytes()));
        assert_eq!(stream.outgoing, expected);
    }

    #[test]
    fn mapped_approach_rejects_missing_or_corrupt_geodata_before_sending_commands() {
        let root =
            crate::run_log::create_run_directory(&std::env::temp_dir(), "eidolon-missing").unwrap();
        let release = root.join("eidolon-test");
        let local = release.join("geodata");
        let shared = root.join("geodata");
        std::fs::create_dir_all(&local).unwrap();
        std::fs::create_dir(&shared).unwrap();
        for corrupt in [false, true] {
            if corrupt {
                std::fs::write(local.join("20_18.l2j"), [255]).unwrap();
                std::fs::write(shared.join("20_18.l2j"), vec![0; 256 * 256 * 3]).unwrap();
            }
            let mut stream = FragmentedStream::new(approach_input(6));
            let error = approach_nearest(
                &mut stream,
                &Session { id: 7, pid: 42 },
                world_snapshot(&approach_snapshot("Pawn", 1, 0, 0), 7).unwrap(),
                80,
                Some(release.clone()),
                |_| Ok(()),
            )
            .unwrap_err();
            assert!(error.starts_with("ERR-IG-034"), "{error}");
            assert!(stream.outgoing.is_empty());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mapped_approach_replans_from_the_reported_position_when_the_target_moves() {
        let mut input = frame(0x53, 6, &approach_snapshot("Pawn", 2, 30, 0));
        input.extend(frame(0x53, 7, &approach_snapshot("Pawn", 3, 30, 0)));
        input.extend(action_ack(8));
        input.extend(movement_event(25, 20, 4, 90));
        input.extend(movement_reports(8, 4, [0; 3], [152, 8, 0], [90, 0, 0]));
        input.extend(frame(0x53, 9, &approach_snapshot_at("Pawn", 4, 30, 0, 280)));
        input.extend(action_ack(10));
        input.extend(movement_event(6, 20, 5, 245));
        input.extend(movement_reports(
            10,
            5,
            [90, 0, 0],
            [232, 8, 0],
            [245, 0, 0],
        ));
        input.extend(frame(
            0x53,
            11,
            &approach_snapshot_at("Pawn", 5, 30, 0, 280),
        ));
        let (result, log) = approach_on_flat_map(input);
        result.unwrap();
        assert!(log
            .iter()
            .any(|entry| entry.contains("reason=target_moved")));
        assert!(log
            .iter()
            .any(|entry| entry.contains("attempt=2 origin=[90, 0, 0] target=[280, 0, 0]")));
        assert!(log.last().unwrap().contains("distance_squared=1225"));
    }

    #[test]
    fn moving_target_does_not_trigger_unbounded_retries() {
        let mut input = frame(0x53, 6, &approach_snapshot("Pawn", 2, 30, 0));
        input.extend(frame(0x53, 7, &approach_snapshot("Pawn", 3, 30, 0)));
        for attempt in 0..4 {
            let seq = 8 + 2 * attempt;
            let revision = 4 + attempt;
            let position = 10 + attempt as i32 * 10;
            input.extend(action_ack(seq));
            input.extend(movement_event(25, 20, revision, position));
            input.extend(movement_reports(
                seq,
                revision,
                [position - 10, 0, 0],
                [[152, 152, 168, 168][attempt as usize], 8, 0],
                [position, 0, 0],
            ));
            let snapshot = approach_snapshot_at("Pawn", revision, 30, position, position + 200);
            input.extend(frame(0x53, seq + 1, &snapshot));
        }
        let (result, log) = approach_on_flat_map(input);
        assert!(result.unwrap_err().starts_with("ERR-IG-036"));
        assert_eq!(
            log.iter()
                .filter(|line| line.starts_with("event=route_replan "))
                .count(),
            3
        );
        assert_eq!(
            log.iter()
                .filter(|line| line.starts_with("event=move_requested "))
                .count(),
            4
        );
        assert!(!log.iter().any(|line| line.contains("approach_confirmed")));
    }

    #[test]
    fn server_stop_alone_cannot_trigger_retry() {
        for confirmed in [true, false] {
            let mut input = frame(0x53, 6, &approach_snapshot("Pawn", 2, 30, 0));
            input.extend(frame(0x53, 7, &approach_snapshot("Pawn", 3, 30, 0)));
            input.extend(action_ack(8));
            input.extend(movement_event(5, 20, 4, 0));
            if confirmed {
                input.extend(movement_event(6, 20, 5, 0));
            }
            input.extend(frame(0x53, 9, &approach_snapshot("Pawn", 5, 30, 0)));
            // Обрыв канала до следующего ответа нельзя выдавать за прибытие.
            let (result, log) = approach_on_flat_map(input);
            assert!(result.unwrap_err().starts_with("ERR-IG-023"));
            let commands: Vec<_> = log
                .iter()
                .filter(|line| line.starts_with("event=move_requested"))
                .collect();
            assert_eq!(commands.len(), 1);
            assert!(!log.iter().any(|line| line.contains("route_replan")));
        }
    }

    fn approach_on_flat_map(input: Vec<u8>) -> (Result<(), String>, Vec<String>) {
        let root =
            crate::run_log::create_run_directory(&std::env::temp_dir(), "eidolon-follow").unwrap();
        let map = root.join("geodata");
        std::fs::create_dir(&map).unwrap();
        let region = vec![0; 256 * 256 * 3];
        for name in ["19_17.l2j", "19_18.l2j", "20_17.l2j", "20_18.l2j"] {
            std::fs::write(map.join(name), &region).unwrap();
        }
        let mut log = Vec::new();
        let result = approach_nearest(
            &mut FragmentedStream::new(input),
            &Session { id: 7, pid: 42 },
            world_snapshot(&approach_snapshot("Pawn", 1, 0, 0), 7).unwrap(),
            80,
            Some(root.clone()),
            |event| {
                log.push(event.to_owned());
                Ok(())
            },
        );
        std::fs::remove_dir_all(root).unwrap();
        (result, log)
    }

    #[test]
    fn mapped_approach_follows_shared_geodata_using_only_client_positions() {
        use crate::navigation::{Navigator, Route};
        use std::fs;

        let root =
            crate::run_log::create_run_directory(&std::env::temp_dir(), "eidolon-map").unwrap();
        let release = root.join("eidolon-test");
        let shared = root.join("geodata");
        fs::create_dir_all(release.join("geodata")).unwrap();
        fs::create_dir(&shared).unwrap();
        // Начало (0, 0) на стыке четырёх регионов. Стена продолжается по
        // обе стороны от границы, чтобы с края клетки нельзя было срезать путь.
        let mut region = vec![0u8; 256 * 256 * 3];
        for name in ["19_17.l2j", "19_18.l2j"] {
            fs::write(shared.join(name), &region).unwrap();
        }
        let mut block = vec![1];
        for x in 0..8 {
            let directions = if x == 3 { 0x0eu16 } else { 0x0f };
            for _ in 0..8 {
                block.extend(directions.to_le_bytes());
            }
        }
        let mut north = region.clone();
        let last_y = 255 * 3;
        north.splice(last_y..last_y + 3, block.iter().copied());
        fs::write(shared.join("20_17.l2j"), north).unwrap();
        region.splice(..3, block);
        fs::write(shared.join("20_18.l2j"), region).unwrap();
        let Route::Found(points) = Navigator::new(&shared)
            .route([0; 3], [200, 0, 0], 80)
            .unwrap()
        else {
            panic!("ожидался обход стены");
        };
        assert!(points.len() > 1);
        let mut input = frame(0x53, 6, &approach_snapshot("Pawn", 2, 30, 0));
        input.extend(frame(0x53, 7, &approach_snapshot("Pawn", 3, 30, 0)));
        let mut expected = frame(0x52, 6, &7u32.to_le_bytes());
        expected.extend(frame(0x52, 7, &7u32.to_le_bytes()));
        for (index, point) in points.iter().enumerate() {
            let seq = 8 + 2 * index as u32;
            let mut command = 7u32.to_le_bytes().to_vec();
            command.extend(seq.to_le_bytes());
            command.extend(24u16.to_le_bytes());
            let origin = if index == 0 {
                [0; 3]
            } else {
                points[index - 1]
            };
            for coordinate in origin {
                command.extend(coordinate.to_le_bytes());
            }
            for coordinate in point {
                command.extend(coordinate.to_le_bytes());
            }

            expected.extend(frame(0x30, seq, &command));
            expected.extend(frame(0x52, seq + 1, &7u32.to_le_bytes()));
            input.extend(action_ack(seq));
            input.extend(movement_reports(seq, seq, origin, *point, *point));
            input.extend(frame(
                0x53,
                seq + 1,
                &approach_snapshot("Pawn", seq, 30, point[0]),
            ));
        }
        let mut stream = FragmentedStream::new(input);
        let mut log = Vec::new();
        let result = approach_nearest(
            &mut stream,
            &Session { id: 7, pid: 42 },
            world_snapshot(&approach_snapshot("Pawn", 1, 0, 0), 7).unwrap(),
            80,
            Some(release),
            |event| {
                log.push(event.to_owned());
                Ok(())
            },
        );
        fs::remove_dir_all(root).unwrap();
        result.unwrap();
        assert_eq!(stream.outgoing, expected);
        assert!(log.contains(&format!("event=geodata_ready directory={shared:?}")));
        assert!(log
            .last()
            .unwrap()
            .contains("source=ClientPositionReported"));
    }

    #[test]
    fn server_destination_at_origin_is_logged_without_confirming_arrival() {
        let initial = world_snapshot(&approach_snapshot("Pawn", 1, 0, 0), 7).unwrap();
        let mut input = frame(0x53, 6, &approach_snapshot("Pawn", 2, 30, 0));
        input.extend(frame(0x53, 7, &approach_snapshot("Pawn", 3, 30, 0)));
        input.extend(action_ack(8));
        input.extend(movement_event(5, 20, 4, 0));
        for seq in 9..=10 {
            input.extend(frame(0x53, seq, &approach_snapshot("Pawn", 4, 30, 0)));
        }
        let mut log = Vec::new();
        let result = approach_nearest(
            &mut FragmentedStream::new(input),
            &Session { id: 7, pid: 42 },
            initial,
            80,
            None,
            |event| {
                log.push(event.to_owned());
                Ok(())
            },
        );
        let error = result.unwrap_err();
        assert!(error.starts_with("ERR-IG-023"), "{error}");
        assert!(log
            .iter()
            .any(|line| line.starts_with("event=route_server_observed ")));
        assert!(!log.iter().any(|line| line.contains("approach_confirmed")));
    }

    #[test]
    fn pawn_does_not_report_arrival_using_movement_destination() {
        let initial = world_snapshot(&approach_snapshot("Pawn", 1, 0, 0), 7).unwrap();
        let mut stream = FragmentedStream::new(approach_input(5));
        let mut log = Vec::new();
        let result = approach_nearest(
            &mut stream,
            &Session { id: 7, pid: 42 },
            initial,
            80,
            None,
            |event| {
                log.push(event.to_owned());
                Ok(())
            },
        );
        assert!(result.is_err());
        assert!(!log.iter().any(|entry| entry.contains("approach_confirmed")));
        assert!(log.iter().any(|entry| entry.contains("event=move_ack")));
        assert!(log.iter().any(|entry| {
            entry.contains("event=movement_observation")
                && entry.contains("navigation_position=[0, 0, 0]")
                && entry.contains("actual=None")
        }));
    }

    #[test]
    fn late_server_stop_cannot_confirm_movement() {
        let initial = world_snapshot(&approach_snapshot("Pawn", 1, 0, 0), 7).unwrap();
        let mut input = approach_input(5);
        let mut stopped = vec![7, 0, 0, 0, 4, 0, 0, 0, 2, 0, 6, 0];
        stopped.extend(20u32.to_le_bytes());
        stopped.extend(190i32.to_le_bytes());
        stopped.extend([0; 12]);
        input.extend(frame(0x40, 0, &stopped));
        input.extend(frame(0x53, 11, &approach_snapshot("Pawn", 4, 30, 190)));
        let mut stream = FragmentedStream::new(input);
        let mut log = Vec::new();
        let result = approach_nearest(
            &mut stream,
            &Session { id: 7, pid: 42 },
            initial,
            80,
            None,
            |event| {
                log.push(event.to_owned());
                Ok(())
            },
        )
        .unwrap_err();
        assert!(result.starts_with("ERR-IG-023"));
    }

    #[test]
    fn server_validation_alone_cannot_confirm_approach() {
        let initial = world_snapshot(&approach_snapshot("Pawn", 1, 0, 0), 7).unwrap();
        let mut stream = FragmentedStream::new(approach_input(25));
        let mut log = Vec::new();
        let result = approach_nearest(
            &mut stream,
            &Session { id: 7, pid: 42 },
            initial,
            80,
            None,
            |event| {
                log.push(event.to_owned());
                Ok(())
            },
        )
        .unwrap_err();
        assert!(result.starts_with("ERR-IG-023"));
    }

    #[test]
    fn position_validated_requires_fresh_own_position_within_radius() {
        for (object_id, revision, x) in [(30, 5, 190), (20, 3, 190), (20, 5, 100)] {
            let initial = world_snapshot(&approach_snapshot("Pawn", 1, 0, 0), 7).unwrap();
            let mut input = approach_input(5);
            input.extend(movement_event(25, object_id, revision, x));
            input.extend(frame(0x53, 11, &approach_snapshot("Pawn", 5, 30, x)));
            let mut stream = FragmentedStream::new(input);
            let result = approach_nearest(
                &mut stream,
                &Session { id: 7, pid: 42 },
                initial,
                80,
                None,
                |_| Ok(()),
            );
            assert!(
                result.is_err(),
                "object_id={object_id}, revision={revision}, x={x}"
            );
        }
    }

    fn route_snapshot(revision: u32, target_id: u32, own_x: i32) -> Vec<u8> {
        let mut payload = 7u32.to_le_bytes().to_vec();
        payload.extend([0; 8]); // tick_ms.
        payload.push(3);
        payload.extend(1u32.to_le_bytes());
        payload.extend(revision.to_le_bytes());
        payload.push(1);
        payload.extend(actor(20, 1, "Pawn", own_x));
        payload.extend(target_id.to_le_bytes());
        payload.extend(3u16.to_le_bytes());
        for (id, x) in [(30, 200), (31, 400), (32, 590)] {
            payload.extend(actor(id, 2, "", x));
        }
        payload.extend(0u16.to_le_bytes());
        payload
    }

    fn route_leg(
        seq: u32,
        revision: u32,
        target: u32,
        previous: u32,
        origin: i32,
        arrival: i32,
    ) -> Vec<u8> {
        let mut input = frame(0x53, seq, &route_snapshot(revision, previous, 0));
        input.extend(action_ack(seq + 1));
        input.extend(frame(
            0x53,
            seq + 2,
            &route_snapshot(revision + 1, target, 0),
        ));
        let destination = match target {
            30 => 200i32,
            31 => 400,
            32 => 590,
            _ => unreachable!(),
        };
        let event_revision = revision + 1;
        let tick = u64::from(seq) * 10;
        let mut requested = movement_header(event_revision, 8);
        requested.extend((seq + 3).to_le_bytes());
        requested.extend(movement_epoch(tick));
        input.extend(frame(0x40, 0, &requested));

        let mut observed = movement_header(event_revision, 9);
        observed.extend(movement_epoch(tick + 1));
        observed.push(1); // Синтетический исходящий MoveToFrom.
        for x in [destination, origin] {
            observed.extend(x.to_le_bytes());
            observed.extend([0; 8]);
        }
        input.extend(frame(0x40, 0, &observed));
        input.extend(action_ack(seq + 3));
        input.extend(client_report(event_revision, tick + 1, destination));
        input.extend(client_report(event_revision, tick + 2, arrival));
        input.extend(frame(
            0x53,
            seq + 4,
            &route_snapshot(revision + 2, target, 0),
        ));
        input
    }

    fn movement_header(revision: u32, event: u16) -> Vec<u8> {
        let mut payload = 7u32.to_le_bytes().to_vec();
        payload.extend(revision.to_le_bytes());
        payload.extend(event.to_le_bytes());
        payload
    }

    fn movement_epoch(tick: u64) -> Vec<u8> {
        let mut payload = 1u32.to_le_bytes().to_vec();
        payload.extend(20u32.to_le_bytes());
        payload.extend(tick.to_le_bytes());
        payload
    }

    fn client_report(revision: u32, tick: u64, position: i32) -> Vec<u8> {
        let mut payload = movement_header(revision, 10);
        payload.extend(movement_epoch(tick));
        payload.extend(position.to_le_bytes());
        payload.extend([0; 12]); // Y, Z и направление.
        frame(0x40, 0, &payload)
    }

    fn general_chat(actor: u32) -> Vec<u8> {
        let mut payload = vec![7, 0, 0, 0, 11, 0, 0, 0, 2, 0, 18, 0];
        payload.extend(actor.to_le_bytes());
        payload.extend(0i32.to_le_bytes());
        super::put_string(&mut payload, "Pawn").unwrap();
        super::put_string(&mut payload, "Eidolon: route check complete.").unwrap();
        frame(0x40, 0, &payload)
    }

    #[test]
    fn route_confirms_three_distinct_moves_and_waits_for_own_general_chat() {
        let initial = world_snapshot(&route_snapshot(1, 0, 0), 7).unwrap();
        let mut input = route_leg(6, 2, 30, 0, 0, 190);
        input.extend(route_leg(11, 5, 31, 30, 190, 390));
        input.extend(route_leg(16, 8, 32, 31, 390, 580));
        input.extend(frame(0x53, 21, &route_snapshot(10, 32, 580)));
        input.extend(general_chat(40)); // Такое же сообщение другого игрока.
        input.extend(action_ack(22));
        input.extend(general_chat(20));
        input.extend(frame(0x53, 23, &route_snapshot(11, 32, 580)));

        let mut stream = FragmentedStream::new(input);
        let mut log = Vec::new();
        route_then_chat(
            &mut stream,
            &Session { id: 7, pid: 42 },
            initial,
            80,
            Duration::ZERO,
            None,
            |event| {
                log.push(event.to_owned());
                Ok(())
            },
        )
        .unwrap();

        let visited: Vec<_> = log
            .iter()
            .filter(|entry| entry.starts_with("event=route_step_confirmed"))
            .map(String::as_str)
            .collect();
        assert_eq!(
            visited,
            [
                "event=route_step_confirmed step=1 target_id=30 radius=80",
                "event=route_step_confirmed step=2 target_id=31 radius=80",
                "event=route_step_confirmed step=3 target_id=32 radius=80",
            ]
        );
        assert_eq!(
            log.iter()
                .filter(|entry| entry.starts_with("event=route_step_hold"))
                .count(),
            3
        );
        assert_eq!(log.last().unwrap(), "event=chat_confirmed channel=general");
        for (command_id, origin, destination) in
            [(9u32, 0i32, 200i32), (14, 190, 400), (19, 390, 590)]
        {
            let mut movement = 7u32.to_le_bytes().to_vec();
            movement.extend(command_id.to_le_bytes());
            movement.extend(24u16.to_le_bytes());
            for x in [origin, destination] {
                movement.extend(x.to_le_bytes());
                movement.extend([0; 8]);
            }
            let request = frame(0x30, command_id, &movement);
            assert!(stream
                .outgoing
                .windows(request.len())
                .any(|bytes| bytes == request));
        }
        assert!(stream
            .outgoing
            .ends_with(&frame(0x52, 23, &7u32.to_le_bytes())));
        let mut chat = vec![7, 0, 0, 0, 22, 0, 0, 0, 4, 0];
        chat.extend(0i32.to_le_bytes());
        super::put_string(&mut chat, "Eidolon: route check complete.").unwrap();
        super::put_string(&mut chat, "").unwrap();
        chat = frame(0x30, 22, &chat);
        assert_eq!(
            stream
                .outgoing
                .windows(chat.len())
                .filter(|bytes| *bytes == chat)
                .count(),
            1
        );
    }

    #[test]
    fn incomplete_route_never_requests_chat() {
        let initial = world_snapshot(&route_snapshot(1, 0, 0), 7).unwrap();
        // В радиусе есть только отчёт с тиком исходящего движения.
        // Более новый отчёт ещё не достигает цели.
        let mut stream = FragmentedStream::new(route_leg(6, 2, 30, 0, 0, 100));
        let mut log = Vec::new();
        let result = route_then_chat(
            &mut stream,
            &Session { id: 7, pid: 42 },
            initial,
            80,
            Duration::ZERO,
            None,
            |event| {
                log.push(event.to_owned());
                Ok(())
            },
        );
        assert!(result.is_err());
        assert!(!log
            .iter()
            .any(|entry| entry.contains("route_step_confirmed")));
        assert!(!log.iter().any(|entry| entry.contains("chat_requested")));
    }

    #[test]
    fn route_without_geodata_stops_before_any_command() {
        let initial = world_snapshot(&route_snapshot(1, 0, 0), 7).unwrap();
        let directory =
            std::env::temp_dir().join(format!("eidolon-route-geodata-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let mut stream = FragmentedStream::new(Vec::new());
        let result = route_then_chat(
            &mut stream,
            &Session { id: 7, pid: 42 },
            initial,
            80,
            Duration::ZERO,
            Some(directory.join("eidolon-test")),
            |_| Ok(()),
        );
        let error = result.unwrap_err();
        std::fs::remove_dir_all(&directory).unwrap();

        assert!(error.starts_with("ERR-IG-034"), "получено: {error}");
        assert!(error.contains(directory.to_str().unwrap()));
        // Без геодаты маршрут не начинается: прямому движению нет запасного пути.
        assert!(stream.outgoing.is_empty());
    }

    #[test]
    fn launch_requires_in_game_for_its_own_session() {
        let mut input = ack(1, 0x1ff, 1);
        input.extend(phase(9, 3));
        input.extend(launch_ack());
        input.extend(phase(7, 2));
        input.extend(phase(7, 3));
        let mut stream = FragmentedStream::new(input);
        let request = launch_payload(
            "l2.exe",
            Backend::EnginePacket,
            5,
            "hero",
            Some(("user", "pw")),
            "logs",
            true,
        )
        .unwrap();
        let mut expected = frame(1, 1, &[2, 0, 1, 0, 0, 0, 0, 0]);
        expected.extend(frame(
            0x10,
            2,
            b"\x06\x00l2.exe\x06\x00l2.exe\x01\0\0\0\x04\0logs\xc0\xd4\x01\0\0\
              \x04\x00user\x02\x00pw\0\0\0\0\x05\0\0\0\0\x04\x00hero\x17\0\0\0",
        ));

        let mut log = Vec::new();
        let (_, session) = launch_and_login(&mut stream, request, |event| {
            log.push(event.to_owned());
            Ok(())
        })
        .unwrap();
        assert_eq!((session.id, session.pid), (7, 42));
        assert_eq!(
            log,
            [
                "event=hello_started seq=1 protocol=2 abi=1 client_flags=0",
                "event=hello_sent seq=1",
                "event=hello_ack seq=1 agent_version=\"0.1.230\" capabilities=0x000001ff active_sessions=2",
                "event=launch_requested seq=2",
                "event=launch_ack seq=2 session_id=7 pid=42",
                "event=session_phase session_id=7 revision=2 phase=CharSelect phase_code=2 reason=0 buffered=false",
                "event=session_phase session_id=7 revision=3 phase=InGame phase_code=3 reason=0 buffered=false",
            ],
        );
        assert_eq!(
            stream.incoming.position(),
            stream.incoming.get_ref().len() as u64
        );
        assert_eq!(stream.outgoing, expected);
    }

    #[test]
    fn launch_accepts_in_game_before_ack_but_ack_alone_is_not_success() {
        let mut input = ack(1, 0x1ff, 1);
        input.extend(phase(7, 0));
        input.extend(phase(7, 1));
        input.extend(phase(7, 2));
        input.extend(phase(7, 3));
        input.extend(launch_ack());
        let mut log = Vec::new();
        launch_and_login(&mut FragmentedStream::new(input), Vec::new(), |event| {
            log.push(event.to_owned());
            Ok(())
        })
        .unwrap();
        assert_eq!(
            &log[5..],
            [
                "event=session_phase session_id=7 revision=0 phase=Disconnected phase_code=0 reason=0 buffered=true",
                "event=session_phase session_id=7 revision=1 phase=Login phase_code=1 reason=0 buffered=true",
                "event=session_phase session_id=7 revision=2 phase=CharSelect phase_code=2 reason=0 buffered=true",
                "event=session_phase session_id=7 revision=3 phase=InGame phase_code=3 reason=0 buffered=true",
            ]
        );

        let mut input = ack(1, 0x1ff, 1);
        input.extend(launch_ack());
        input.extend(phase(9, 3));
        assert!(
            launch_and_login(&mut FragmentedStream::new(input), Vec::new(), |_| Ok(())).is_err()
        );
    }

    #[test]
    fn launch_does_not_send_credentials_if_hello_is_incompatible() {
        let mut stream = FragmentedStream::new(ack(2, 0x1ff, 1));
        let request = launch_payload(
            "l2.exe",
            Backend::EnginePacket,
            5,
            "hero",
            Some(("user", "pw")),
            "",
            true,
        )
        .unwrap();

        assert!(launch_and_login(&mut stream, request, |_| Ok(())).is_err());
        assert_eq!(stream.outgoing, frame(1, 1, &[2, 0, 1, 0, 0, 0, 0, 0]));
    }

    #[test]
    fn launch_payload_supports_the_first_slot_without_a_character_name() {
        let request = launch_payload(
            "l2.exe",
            Backend::AgentDefault,
            1,
            "",
            Some(("user", "pw")),
            "logs",
            true,
        )
        .unwrap();

        assert!(request.starts_with(b"\x06\0l2.exe\x06\0l2.exe\0\0\0\0"));
        // ID сервера, номер слота, длина имени и флаги входа.
        assert!(request.ends_with(&[1, 0, 0, 0, 0, 0, 0, 0x17, 0, 0, 0]));
    }

    #[test]
    fn launch_without_login_checks_the_same_session_without_entering_the_world() {
        for (pid, phase, expected) in [(42, 1, "Login"), (42, 0, "Disconnected"), (12, 1, "")] {
            check_launch_without_login(pid, phase, expected);
        }
    }

    fn check_launch_without_login(pid: u32, phase: u8, expected: &str) {
        let mut input = ack(1, 0x1ff, 1);
        input.extend(self::phase(7, 1));
        input.extend(launch_ack());
        input.extend(session_list(3, pid, phase));
        let mut stream = FragmentedStream::new(input);
        let agent = handshake(&mut stream, 0, |_| Ok(())).unwrap();
        let request = launch_payload(
            "l2.exe",
            Backend::EnginePacket,
            1,
            "not used",
            None,
            "logs",
            true,
        )
        .unwrap();

        assert!(request.ends_with(&[0; 19]));
        let login = Login::prepare(
            "l2.exe",
            Backend::EnginePacket,
            1,
            "not used",
            None,
            "logs",
            None,
        )
        .unwrap();
        assert_eq!(login.server(), None);
        let mut log = Vec::new();
        let result = login.run(
            &mut stream,
            agent,
            WorldFormat::default(),
            Control {
                panel: None,
                cancelled: &AtomicBool::new(false),
                launched_session: &AtomicU32::new(0),
            },
            || panic!("неожиданное восстановление"),
            |line| {
                log.push(line.to_owned());
                Ok(())
            },
        );
        if pid != 42 {
            assert!(result.err().unwrap().starts_with("ERR-IG-022"));
            assert!(!log
                .iter()
                .any(|line| line.starts_with("event=launch_phase ")));
            return;
        }
        assert!(log
            .iter()
            .any(|entry| entry.contains("phase=Login phase_code=1 reason=0 buffered=true")));
        assert!(log.contains(&format!(
            "event=launch_phase session_id=7 pid=42 phase={expected} phase_code={phase} source=ListSessionsAck"
        )));
        if phase != 1 {
            assert!(result.err().unwrap().starts_with("ERR-IG-022"));
            return;
        }
        let mut outcome = result.unwrap();
        assert_eq!((outcome.session.id, outcome.session.pid), (7, 42));
        assert!(outcome.selection.is_none() && outcome.snapshot.is_none());
        let mut expected_frames = frame(0x10, 2, &request);
        expected_frames.extend(frame(0x50, 3, &[]));
        assert!(outcome.stream.outgoing.ends_with(&expected_frames));
        let started = std::time::Instant::now() - Duration::from_secs(121);
        let cancelled = AtomicBool::new(true);
        assert!(outcome
            .recheck_login_phase(started, &cancelled, |_| Ok(()))
            .is_err());
        assert!(outcome.stream.outgoing.ends_with(&expected_frames));

        let mut second = self::phase(99, 3);
        second.extend(self::phase(7, 1));
        second.extend(session_list(4, 42, 1));
        outcome.stream.incoming = Cursor::new(second);
        outcome
            .recheck_login_phase(started, &AtomicBool::new(false), |line| {
                log.push(line.to_owned());
                Ok(())
            })
            .unwrap();
        expected_frames.extend(frame(0x50, 4, &[]));
        assert!(outcome.stream.outgoing.ends_with(&expected_frames));
        assert!(log
            .last()
            .unwrap()
            .starts_with("event=login_phase_retained session_id=7 pid=42 "));
    }

    #[test]
    fn manual_login_recheck_rejects_another_pid_changed_phase_or_session_error() {
        let mut failure = movement_header(3, 3);
        failure.extend(5u32.to_le_bytes());
        put_string(&mut failure, "private").unwrap();
        let mut error_then_login = frame(0x40, 0, &failure);
        error_then_login.extend(session_list(4, 42, 1));
        for reply in [
            session_list(4, 43, 1),
            session_list(4, 42, 2),
            error_then_login,
        ] {
            let mut outcome = super::super::login::Outcome {
                stream: FragmentedStream::new(reply),
                session: Session { id: 7, pid: 42 },
                agent: HelloAck {
                    version: "test".into(),
                    capabilities: 0,
                    session_count: 1,
                },
                selection: None,
                snapshot: None,
            };
            let error = outcome
                .recheck_login_phase(
                    std::time::Instant::now() - Duration::from_secs(121),
                    &AtomicBool::new(false),
                    |line| {
                        assert!(
                            !line.contains("private") && !line.contains("login_phase_retained")
                        );
                        Ok(())
                    },
                )
                .unwrap_err();
            assert!(error.starts_with("ERR-IG-022"), "{error}");
            assert!(!error.contains("private"));
            assert_eq!(outcome.stream.outgoing, frame(0x50, 4, &[]));
        }
    }

    #[test]
    fn close_waits_for_matching_ack_and_sends_only_one_request() {
        for status in [0u32, 1, 2, 5] {
            let mut input = phase(7, 1);
            let mut payload = 7u32.to_le_bytes().to_vec();
            payload.extend(status.to_le_bytes());
            put_string(&mut payload, "private").unwrap();
            input.extend(frame(0x13, 2, &payload));
            let mut stream = FragmentedStream::new(input);
            assert_eq!(close_session(&mut stream, 7), Ok(status));
            assert_eq!(stream.outgoing, frame(0x12, 2, &7u32.to_le_bytes()));
        }
    }

    #[test]
    fn close_rejects_unrelated_or_incomplete_replies() {
        let valid = [7, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        for input in [
            Vec::new(),
            frame(0x13, 3, &valid),
            frame(0x13, 2, &[0; 10]),
            frame(0x13, 2, &valid[..9]),
            frame(0x13, 2, &[7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]),
            frame(0x11, 2, &valid),
        ] {
            assert!(close_session(&mut FragmentedStream::new(input), 7).is_err());
        }
        let mut stream = FragmentedStream::new(Vec::new());
        assert!(close_session(&mut stream, 0).is_err());
        assert!(stream.outgoing.is_empty());
    }

    #[test]
    fn launch_reports_early_login_failure_without_forwarding_agent_text() {
        let mut input = ack(1, 0x1ff, 1);
        input.extend(frame(
            0x40,
            0,
            b"\x07\0\0\0\x01\0\0\0\x03\0\x04\0\0\0\x07\0private",
        ));
        input.extend(launch_ack());

        let mut stream = FragmentedStream::new(input);
        let agent = hello(&mut stream).unwrap();
        let mut launched = None;
        let error = super::launch_and_login(
            &mut stream,
            agent,
            Vec::new(),
            true,
            |id| launched = Some(id),
            |_| Ok(()),
        )
        .unwrap_err();
        assert_eq!(launched, Some(7));
        assert!(error.contains("status=4"));
        assert!(!error.contains("private"));
    }
}
