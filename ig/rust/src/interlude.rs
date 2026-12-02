use crate::scenario::{Decision, Event, Failure, Kind, Stage};
use crate::world::Position;
use std::collections::BTreeSet;

pub(crate) const FORMAT: Failure =
    Failure("ERR-IG-026", "повреждён кадр или запись профиля Interlude");
pub(crate) const PROFILE: Failure = Failure(
    "ERR-IG-027",
    "профиль или стадия обмена не соответствует записи",
);
pub(crate) const IDENTITY: Failure =
    Failure("ERR-IG-022", "персонаж не совпадает с актуальным списком");

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Stream {
    Login,
    Game,
}

impl Stream {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "login" => Some(Self::Login),
            "game" => Some(Self::Game),
            _ => None,
        }
    }
}

#[derive(PartialEq, Eq)]
pub(crate) enum Output {
    BeginLogin,
    AwaitRoster,
    Packet(Stream, Vec<u8>),
}

pub(crate) struct Interlude {
    server: u8,
    alias: u32,
    name: String,
    account: String,
    slots: usize,
    template: [u32; 12],
    login_ticket: Option<[u8; 8]>,
    play_ticket: Option<[u8; 8]>,
    selected: Option<(u32, u32)>,
    pub(crate) service: Option<Output>,
    game_ready: bool,
}

impl Interlude {
    pub fn changes_scenario(stream: Stream, opcode: u8) -> bool {
        match stream {
            Stream::Login => matches!(opcode, 0x00 | 0x02),
            Stream::Game => matches!(opcode, 0x01 | 0x03 | 0x04 | 0x08 | 0x0b | 0x0d | 0x37),
        }
    }

    pub fn new(
        server: u8,
        alias: u32,
        name: &str,
        account: &str,
        slots: usize,
        template: [u32; 12],
    ) -> Result<Self, Failure> {
        if name.is_empty()
            || name.encode_utf16().count() > 16
            || name.chars().any(char::is_control)
            || account.is_empty()
            || account.len() > 14
            || !account.bytes().all(|c| c.is_ascii_alphanumeric())
            || !(1..=127).contains(&slots)
            || server == 0
            || alias == 0
            || template[1] > 1
        {
            return Err(PROFILE);
        }
        Ok(Self {
            server,
            alias,
            name: name.to_owned(),
            account: account.to_owned(),
            slots,
            template,
            login_ticket: None,
            play_ticket: None,
            selected: None,
            service: None,
            game_ready: false,
        })
    }

    pub fn decode(
        &mut self,
        stream: Stream,
        stage: Stage,
        actor: u32,
        frame: &[u8],
    ) -> Result<Event, Failure> {
        let body = checked_body(frame)?;
        let login = matches!(stage, Stage::Login | Stage::Servers | Stage::Server);
        if login != (stream == Stream::Login) {
            return Err(PROFILE);
        }
        if login {
            return self.login(body);
        }
        if !self.game_ready {
            if stage != Stage::Roster || body[0] != 0x00 {
                return Err(PROFILE);
            }
            if *body.get(1).ok_or(FORMAT)? != 1 {
                return Ok(Event::Rejected);
            }
            body.get(2..10).ok_or(FORMAT)?;
            let play = self.play_ticket.ok_or(PROFILE)?;
            let mut auth = vec![0x08];
            for unit in self.account.encode_utf16().chain([0]) {
                auth.extend(unit.to_le_bytes());
            }
            auth.extend_from_slice(&play[4..]);
            auth.extend_from_slice(&play[..4]);
            auth.extend(self.login_ticket.ok_or(PROFILE)?);
            self.service = Some(packet(Stream::Game, auth)?);
            self.game_ready = true;
            return Ok(Event::Unrelated);
        }
        match body[0] {
            0x13 => self.roster(body),
            0x19 => {
                word(body, 1)?;
                Ok(Event::Created)
            }
            0x1a => Ok(Event::Denied(word(body, 1)?)),
            0x25 => Ok(Event::Rejected),
            0x15 => {
                let mut fields = &body[1..];
                let name = wide(&mut fields)?;
                let id = nonzero(fields, 0)?;
                if self.selected.map(|(_, object)| object) != Some(id)
                    || !self.name.eq_ignore_ascii_case(&name)
                {
                    return Err(IDENTITY);
                }
                Ok(Event::CharacterSelected(self.alias))
            }
            0x04 => {
                let id = nonzero(body, 17)?;
                if self.selected.map(|(_, object)| object) != Some(id) {
                    return Err(IDENTITY);
                }
                let position = coordinates(body, 1)?;
                if stage == Stage::World {
                    Ok(Event::World {
                        character: self.alias,
                        actor: id,
                        position,
                    })
                } else {
                    Ok(Event::Position {
                        actor: id,
                        position,
                    })
                }
            }
            0x03 | 0x16 | 0x0b | 0x0c => {
                let (kind, id_offset, xyz) = match body[0] {
                    0x03 => (Kind::Player, 17, 1),
                    0x16 => (Kind::Npc, 1, 13),
                    0x0b => (Kind::Item, 1, 9),
                    _ => (Kind::Item, 5, 13),
                };
                Ok(Event::Object {
                    id: nonzero(body, id_offset)?,
                    kind,
                    position: coordinates(body, xyz)?,
                })
            }
            0x47 | 0x61 => Ok(Event::Position {
                actor: nonzero(body, 1)?,
                position: coordinates(body, 5)?,
            }),
            0x28 => {
                let id = nonzero(body, 1)?;
                let position = coordinates(body, 5)?;
                if id == actor {
                    return Err(Failure(
                        "ERR-IG-023",
                        "телепорт изменил исходную сцену персонажа",
                    ));
                }
                Ok(Event::Position {
                    actor: id,
                    position,
                })
            }
            0x2a => Ok(Event::Target {
                actor: nonzero(body, 1)?,
                id: 0,
            }),
            0x12 => Ok(Event::Removed(nonzero(body, 1)?)),
            0xa6 => {
                body.get(5..7).ok_or(FORMAT)?;
                if actor == 0 {
                    return Err(PROFILE);
                }
                Ok(Event::Target {
                    actor,
                    id: nonzero(body, 1)?,
                })
            }
            // TargetSelected сообщает действующее лицо явно. Для сценария нужны первые два ID.
            0x29 => Ok(Event::Target {
                actor: nonzero(body, 1)?,
                id: nonzero(body, 5)?,
            }),
            _ => Ok(Event::Unrelated),
        }
    }

    fn login(&mut self, body: &[u8]) -> Result<Event, Failure> {
        match body[0] {
            0x03 => {
                let ticket: [u8; 8] = body
                    .get(1..9)
                    .ok_or(FORMAT)?
                    .try_into()
                    .map_err(|_| FORMAT)?;
                self.login_ticket = Some(ticket);
                let mut request = vec![0x05];
                request.extend(ticket);
                self.service = Some(packet(Stream::Login, request)?);
                Ok(Event::LoginOk)
            }
            0x04 => {
                let count = usize::from(*body.get(1).ok_or(FORMAT)?);
                let entries = body.get(3..3 + count * 21).ok_or(FORMAT)?;
                let mut seen = BTreeSet::new();
                let mut available = Vec::new();
                for entry in entries.as_chunks::<21>().0 {
                    if entry[0] == 0 || !seen.insert(entry[0]) {
                        return Err(FORMAT);
                    }
                    if entry[15] != 0 && (1..=65535).contains(&word(entry, 5)?) {
                        available.push(u32::from(entry[0]));
                    }
                }
                Ok(Event::Servers(available))
            }
            0x07 => {
                self.play_ticket = Some(
                    body.get(1..9)
                        .ok_or(FORMAT)?
                        .try_into()
                        .map_err(|_| FORMAT)?,
                );
                let mut version = vec![0x00];
                version.extend(746u32.to_le_bytes());
                self.service = Some(packet(Stream::Game, version)?);
                Ok(Event::ServerReady(u32::from(self.server)))
            }
            0x01 | 0x06 => Ok(Event::Denied(u32::from(*body.get(1).ok_or(FORMAT)?))),
            _ => Ok(Event::Unrelated),
        }
    }

    fn roster(&mut self, body: &[u8]) -> Result<Event, Failure> {
        let count = word(body, 1)? as usize;
        if count > self.slots {
            return Err(FORMAT);
        }
        let mut tail = &body[5..];
        let mut selected = None;
        let mut seen = BTreeSet::new();
        for slot in 0..count {
            let name = wide(&mut tail)?;
            let id = nonzero(tail, 0)?;
            if !seen.insert(id) {
                return Err(FORMAT);
            }
            tail = &tail[4..];
            wide(&mut tail)?;
            tail = tail.get(293..).ok_or(FORMAT)?;
            if self.name.eq_ignore_ascii_case(&name) {
                if selected.is_some() {
                    return Err(IDENTITY);
                }
                selected = Some((slot as u32, id));
            }
        }
        if !tail.is_empty() {
            return Err(FORMAT);
        }
        self.selected = selected;
        Ok(Event::Roster {
            free: count < self.slots,
            characters: selected.map(|_| self.alias).into_iter().collect(),
        })
    }

    pub fn encode(&self, decision: Decision, origin: Position) -> Result<Output, Failure> {
        let mut stream = Stream::Game;
        let mut body = Vec::new();
        match decision {
            Decision::Login => return Ok(Output::BeginLogin),
            Decision::RefreshRoster => return Ok(Output::AwaitRoster),
            Decision::SelectServer(id) if id == u32::from(self.server) => {
                stream = Stream::Login;
                body.push(0x02);
                body.extend(self.login_ticket.ok_or(PROFILE)?);
                body.push(self.server);
            }
            Decision::CreateCharacter(alias) if alias == self.alias && self.selected.is_none() => {
                body.push(0x0b);
                for unit in self.name.encode_utf16().chain([0]) {
                    body.extend(unit.to_le_bytes());
                }
                for field in self.template {
                    body.extend(field.to_le_bytes());
                }
            }
            Decision::SelectCharacter(alias) if alias == self.alias => {
                body.push(0x0d);
                body.extend(self.selected.ok_or(IDENTITY)?.0.to_le_bytes());
                body.resize(19, 0);
            }
            Decision::EnterWorld => body.push(0x03),
            Decision::SelectTarget(id) => {
                body.push(0x04);
                body.extend(id.to_le_bytes());
                for coord in origin {
                    body.extend(coord.to_le_bytes());
                }
                body.push(0);
            }
            Decision::Move { destination, .. } => {
                body.push(0x01);
                for coord in destination.into_iter().chain(origin) {
                    body.extend(coord.to_le_bytes());
                }
                body.extend(1u32.to_le_bytes());
            }
            _ => return Err(PROFILE),
        }
        packet(stream, body)
    }
}

fn packet(stream: Stream, body: Vec<u8>) -> Result<Output, Failure> {
    let mut frame = Vec::with_capacity(body.len() + 2);
    frame.extend(
        u16::try_from(body.len() + 2)
            .map_err(|_| FORMAT)?
            .to_le_bytes(),
    );
    frame.extend(body);
    Ok(Output::Packet(stream, frame))
}

pub(crate) fn hex_frame(text: &str) -> Result<Vec<u8>, Failure> {
    if text.len() > usize::from(u16::MAX) * 2 || !text.len().is_multiple_of(2) || !text.is_ascii() {
        return Err(FORMAT);
    }
    let bytes = text
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            let digit = |c: u8| char::from(c).to_digit(16).map(|v| v as u8).ok_or(FORMAT);
            Ok(digit(pair[0])? * 16 + digit(pair[1])?)
        })
        .collect::<Result<Vec<_>, Failure>>()?;
    checked_body(&bytes)?;
    Ok(bytes)
}

fn checked_body(frame: &[u8]) -> Result<&[u8], Failure> {
    if frame.len() < 3 || usize::from(u16::from_le_bytes([frame[0], frame[1]])) != frame.len() {
        return Err(FORMAT);
    }
    Ok(&frame[2..])
}

fn word(body: &[u8], offset: usize) -> Result<u32, Failure> {
    let bytes = body.get(offset..offset + 4).ok_or(FORMAT)?;
    Ok(u32::from_le_bytes(bytes.try_into().map_err(|_| FORMAT)?))
}

fn nonzero(body: &[u8], offset: usize) -> Result<u32, Failure> {
    let id = word(body, offset)?;
    if id == 0 {
        Err(FORMAT)
    } else {
        Ok(id)
    }
}

fn coordinates(body: &[u8], offset: usize) -> Result<Position, Failure> {
    Ok([
        word(body, offset)? as i32,
        word(body, offset + 4)? as i32,
        word(body, offset + 8)? as i32,
    ])
}

fn wide(input: &mut &[u8]) -> Result<String, Failure> {
    let mut units = Vec::new();
    for pair in input.as_chunks::<2>().0 {
        let unit = u16::from_le_bytes([pair[0], pair[1]]);
        if unit == 0 {
            *input = &input[(units.len() + 1) * 2..];
            return String::from_utf16(&units).map_err(|_| FORMAT);
        }
        units.push(unit);
    }
    Err(FORMAT)
}
