mod interlude;
#[cfg(all(test, not(feature = "standalone")))]
pub(crate) mod menu_checks;
mod preflight;
mod scenario;
mod session;

use self::interlude::{hex_frame, Interlude, Output, Stream, FORMAT, PROFILE};
use self::preflight::{ClientIdentity, Incompatibility, BINDING};
use self::scenario::{Decision, Event, Evidence, Failure, Kind, Profile, Stage, INPUT};
use self::session::{Action, Delivery, Input, Session, SessionKey};
use crate::world::position;
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub(crate) enum RunError {
    Recorded,
    Log(io::Error),
}

type ReplayFailure = (usize, Option<Stage>, Failure);

impl Decision {
    fn log(self, log: &mut Journal<impl Write>) -> io::Result<()> {
        match self {
            Self::Login => log.write(format_args!("decision=login")),
            Self::SelectServer(id) => log.write(format_args!("decision=select_server id={id}")),
            Self::CreateCharacter(id) => {
                log.write(format_args!("decision=create_character id={id}"))
            }
            Self::RefreshRoster => log.write(format_args!("decision=refresh_roster")),
            Self::SelectCharacter(id) => {
                log.write(format_args!("decision=select_character id={id}"))
            }
            Self::EnterWorld => log.write(format_args!("decision=enter_world")),
            Self::SelectTarget(id) => log.write(format_args!("decision=select_target id={id}")),
            Self::Move {
                target,
                destination,
            } => log.write(format_args!(
                "decision=move target={target} destination={destination:?}"
            )),
        }
    }
}

impl Evidence {
    fn log(self, log: &mut Journal<impl Write>) -> io::Result<()> {
        match self {
            Self::Candidate { id, kind, squared, eligible } => log.write(format_args!(
                "candidate id={id} kind={kind:?} distance_squared={squared} eligible={eligible}"
            )),
            Self::Approach { id, position, destination, squared, radius } => log.write(format_args!(
                "approach target={id} position={position:?} destination={destination:?} distance_squared={squared} radius={radius}"
            )),
            Self::ArrivalCheck { id, position, squared } => log.write(format_args!(
                "arrival_check target={id} position={position:?} distance_squared={squared}"
            )),
            Self::Arrived { id, moved } => {
                let reason = if moved { "movement_confirmed" } else { "already_near" };
                log.write(format_args!("arrival={reason} target={id}"))
            }
        }
    }
}

struct Journal<W> {
    output: W,
    start: Instant,
}

impl<W: Write> Journal<W> {
    fn write(&mut self, message: std::fmt::Arguments<'_>) -> io::Result<()> {
        writeln!(
            self.output,
            "elapsed_us={} {message}",
            self.start.elapsed().as_micros()
        )
    }
}

pub(crate) fn replay(recording: &Path, log: &Path) -> Result<(), RunError> {
    let output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(log)
        .map_err(RunError::Log)?;
    replay_to(
        File::open(recording).map(BufReader::new),
        BufWriter::new(output),
    )
}

pub(crate) fn replay_to(
    input: io::Result<impl BufRead>,
    output: impl Write,
) -> Result<(), RunError> {
    let mut journal = Journal {
        output,
        start: Instant::now(),
    };
    let utc_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    journal
        .write(format_args!(
            "mode=stage1_replay source=fixture version={} utc_unix_ms={utc_ms}",
            env!("CARGO_PKG_VERSION")
        ))
        .map_err(RunError::Log)?;
    let result = match input {
        Ok(reader) => play(reader, &mut journal).map_err(RunError::Log)?,
        Err(_) => Err((1, None, Failure("ERR-IG-021", "не удалось открыть запись"))),
    };
    match result {
        Ok(()) => journal.write(format_args!("result=success stage=Complete")),
        Err((line, stage, Failure(code, reason))) => journal.write(format_args!(
            "result=failed line={line} stage={stage:?} code={code} reason={reason}"
        )),
    }
    .map_err(RunError::Log)?;
    journal.output.flush().map_err(RunError::Log)?;
    result.map_err(|_| RunError::Recorded)
}

struct ReplayConfig {
    profile: Profile,
    key: SessionKey,
    timeout_ms: Option<u64>,
    wire: Option<Interlude>,
    scene_policy: Option<(u64, u64, u64)>,
}

struct ReplayAdapter {
    strict: bool,
    awaiting_check: Option<Action>,
    wire: Option<Interlude>,
    wire_output: Option<Result<Output, Failure>>,
    unobserved: BTreeMap<u64, Output>,
}

impl ReplayAdapter {
    fn submit(
        &mut self,
        action: Action,
        session: &Session,
        log: &mut Journal<impl Write>,
    ) -> io::Result<()> {
        if let Some(profile) = &self.wire {
            self.wire_output = Some(profile.encode(action.decision, session.character().1));
        }
        if self.strict {
            self.awaiting_check = Some(action);
        }
        log.write(format_args!(
            "dispatch session={} generation={} action={}",
            action.key.id, action.key.generation, action.id
        ))?;
        action.decision.log(log)
    }

    fn verify(&mut self, id: u64, decision: Decision) -> Result<(), Failure> {
        match self.awaiting_check.take() {
            Some(action) if action.id == id && action.decision == decision => Ok(()),
            _ => Err(Failure(
                "ERR-IG-021",
                "выданная команда не совпала с ожидаемой",
            )),
        }
    }
}

enum Record {
    Input {
        time_ms: u64,
        input: Input,
    },
    Expect {
        id: u64,
        decision: Decision,
    },
    ExpectWire {
        id: u64,
        output: Output,
    },
    Service(Output),
    Frame {
        time_ms: u64,
        key: SessionKey,
        sequence: u64,
        stream: Stream,
        hex: String,
    },
    Sent {
        time_ms: u64,
        key: SessionKey,
        sequence: u64,
        action: Option<u64>,
        stream: Stream,
        hex: String,
    },
}

fn play(
    input: impl BufRead,
    log: &mut Journal<impl Write>,
) -> io::Result<Result<(), ReplayFailure>> {
    let mut lines = recording_lines(input);
    let Some(header) = lines.next().and_then(Result::ok) else {
        return Ok(Err((1, None, INPUT)));
    };
    let Some(config) = parse_profile(&header) else {
        let failure = if header.starts_with("stage1-wire-") {
            PROFILE
        } else {
            INPUT
        };
        return Ok(Err((1, None, failure)));
    };
    let key = config.key;
    let strict = config.timeout_ms.is_some();
    let mut adapter = ReplayAdapter {
        strict,
        awaiting_check: None,
        wire: config.wire,
        wire_output: None,
        unobserved: BTreeMap::new(),
    };
    let wire_mode = adapter.wire.is_some();
    let mut line_number = 1;
    if wire_mode {
        let Some(launch) = lines.next().and_then(Result::ok) else {
            return Ok(Err((2, None, BINDING)));
        };
        let identity = match ClientIdentity::from_launch(&launch) {
            Ok(identity) => identity,
            Err(reason) => return Ok(Err((2, None, reason))),
        };
        let Some(ready) = lines.next().and_then(Result::ok) else {
            return Ok(Err((3, None, BINDING)));
        };
        match identity.verify(&ready, key) {
            Ok(()) => {}
            Err(Incompatibility::Binding) => return Ok(Err((3, None, BINDING))),
            Err(Incompatibility::MissingCapability(operation)) => {
                log.write(format_args!(
                    "preflight=failed missing_capability={operation}"
                ))?;
                return Ok(Err((
                    3,
                    None,
                    Failure(
                        "ERR-IG-032",
                        "для сценария недоступна обязательная операция",
                    ),
                )));
            }
        }
        line_number = 3;
        log.write(format_args!(
            "preflight=passed pid={} window={} sha256={} session={} generation={}",
            identity.pid, identity.window, identity.sha256, key.id, key.generation
        ))?;
    }
    if let Some((wait, age, progress)) = config.scene_policy {
        log.write(format_args!("wire_profile=acis409-746 scene_wait_ms={wait} max_age_ms={age} no_progress_ms={progress}"))?;
    }
    log.write(format_args!(
        "profile server={} character={} radius={} session={} generation={} strict={strict}",
        config.profile.server,
        config.profile.character,
        config.profile.radius,
        key.id,
        key.generation
    ))?;
    let (mut session, first) = Session::start(config.profile, key, config.timeout_ms);
    if let Some((wait, age, progress)) = config.scene_policy {
        session.configure_scene(wait, age, progress);
    }
    adapter.submit(first, &session, log)?;
    let mut failure = None;
    for line in lines {
        line_number += 1;
        let record = line.map_err(|_| INPUT).and_then(|line| {
            if wire_mode {
                parse_wire_record(&line)
            } else if strict {
                parse_record(&line).ok_or(INPUT)
            } else {
                let sequence = (line_number - 1) as u64;
                let event = parse_event(&line).ok_or(INPUT)?;
                Ok(Record::Input {
                    time_ms: sequence,
                    input: Input::Delivery(key, Delivery::Game { sequence, event }),
                })
            }
        });
        let result = dispatch_record(record, &mut session, &mut adapter, line_number, log)?;
        if let Err(reason) = result {
            failure = Some(reason);
            break;
        }
        // Неподтверждённые записи ограничены даже при многократном изменении пути.
        if adapter.unobserved.len() > 64 {
            failure = Some(Failure(
                "ERR-IG-028",
                "слишком много отправок без наблюдения",
            ));
            break;
        }
    }
    if failure.is_none() && !adapter.unobserved.is_empty() {
        failure = Some(Failure(
            "ERR-IG-028",
            "в записи нет наблюдения исходящего действия",
        ));
    }
    if failure.is_none() && (session.stage() != Stage::Complete || adapter.awaiting_check.is_some())
    {
        failure = Some(INPUT);
    }
    if let Some(reason) = failure {
        if let Some((id, outcome)) = session.stop(reason) {
            log.write(format_args!("action={id} outcome={outcome:?}"))?;
        }
        return Ok(Err((line_number, Some(session.stage()), reason)));
    }
    Ok(Ok(()))
}

fn dispatch_record(
    record: Result<Record, Failure>,
    session: &mut Session,
    adapter: &mut ReplayAdapter,
    line_number: usize,
    log: &mut Journal<impl Write>,
) -> io::Result<Result<(), Failure>> {
    let service_pending = adapter
        .wire
        .as_ref()
        .is_some_and(|wire| wire.service.is_some());
    let result = match record {
        Ok(Record::Service(expected)) if service_pending => {
            if adapter.wire.as_mut().and_then(|wire| wire.service.take()) == Some(expected) {
                log.write(format_args!("service_verified line={line_number}"))?;
                Ok(())
            } else {
                Err(Failure(
                    "ERR-IG-028",
                    "служебная операция отличается от эталона",
                ))
            }
        }
        _ if service_pending => Err(Failure(
            "ERR-IG-028",
            "пропущена проверка служебной операции",
        )),
        Ok(Record::Expect { id, decision }) => {
            let checked = adapter.verify(id, decision);
            if checked.is_ok() {
                log.write(format_args!("adapter_verified action={id}"))?;
            }
            checked
        }
        Ok(Record::ExpectWire { id, output }) => {
            let pending = adapter.awaiting_check.take();
            match (pending, adapter.wire_output.take()) {
                (Some(action), Some(Ok(encoded))) if action.id == id && encoded == output => {
                    if matches!(encoded, Output::Packet(_, _)) {
                        adapter.unobserved.insert(id, encoded);
                    }
                    log.write(format_args!("wire_verified action={id}"))?;
                    Ok(())
                }
                (_, Some(Err(reason))) => Err(reason),
                _ => Err(Failure(
                    "ERR-IG-028",
                    "исходящая команда или её байты отличаются от эталона",
                )),
            }
        }
        Ok(Record::Sent {
            time_ms,
            key,
            sequence,
            action,
            stream,
            hex,
        }) if adapter.awaiting_check.is_none() => {
            let expected_sequence = session.expects_sequence(key, sequence);
            let checked = if expected_sequence {
                hex_frame(&hex).and_then(|bytes| match action {
                    None if Interlude::changes_scenario(stream, bytes[2]) => Err(Failure(
                        "ERR-IG-030",
                        "в приёмочном сценарии обнаружена конкурирующая команда клиента",
                    )),
                    None => Ok(()),
                    Some(id)
                        if adapter.unobserved.remove(&id)
                            == Some(Output::Packet(stream, bytes)) =>
                    {
                        Ok(())
                    }
                    Some(_) => Err(Failure(
                        "ERR-IG-028",
                        "наблюдаемый исходящий пакет не соответствует действию",
                    )),
                })
            } else {
                Ok(())
            };
            match checked {
                Ok(()) => {
                    log.write(format_args!(
                        "outgoing_observation action={action:?} stream={stream:?}"
                    ))?;
                    deliver(
                        session,
                        adapter,
                        time_ms,
                        Input::Delivery(key, Delivery::Outgoing { sequence }),
                        line_number,
                        log,
                    )?
                }
                Err(reason) => Err(reason),
            }
        }
        Ok(Record::Frame {
            time_ms,
            key,
            sequence,
            stream,
            hex,
        }) if adapter.awaiting_check.is_none() => {
            let event = if session.expects_sequence(key, sequence) {
                match (adapter.wire.as_mut(), hex_frame(&hex)) {
                    (Some(profile), Ok(bytes)) => {
                        log.write(format_args!(
                            "wire_in stream={stream:?} opcode={:02x} bytes={} sequence={sequence}",
                            bytes[2],
                            bytes.len()
                        ))?;
                        profile.decode(stream, session.stage(), session.character().0, &bytes)
                    }
                    _ => Err(FORMAT),
                }
            } else {
                Ok(Event::Unrelated)
            };
            match event {
                Ok(event) => deliver(
                    session,
                    adapter,
                    time_ms,
                    Input::Delivery(key, Delivery::Game { sequence, event }),
                    line_number,
                    log,
                )?,
                Err(reason) => Err(reason),
            }
        }
        Ok(Record::Input { time_ms, input }) if adapter.awaiting_check.is_none() => {
            deliver(session, adapter, time_ms, input, line_number, log)?
        }
        Err(reason) => Err(reason),
        _ => Err(INPUT),
    };
    Ok(result)
}

fn recording_lines(mut input: impl BufRead) -> impl Iterator<Item = io::Result<String>> {
    // В строке помещается один кадр u16 в hex, его адрес и поля диагностики.
    const LIMIT: u64 = 2 * u16::MAX as u64 + 256;
    std::iter::from_fn(move || {
        let mut line = String::new();
        match input.by_ref().take(LIMIT + 1).read_line(&mut line) {
            Ok(0) => None,
            Ok(n) if n as u64 > LIMIT => Some(Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "слишком длинная запись",
            ))),
            Ok(_) => {
                if line.ends_with('\n') {
                    line.pop();
                    if line.ends_with('\r') {
                        line.pop();
                    }
                }
                Some(Ok(line))
            }
            Err(error) => Some(Err(error)),
        }
    })
}

fn deliver(
    session: &mut Session,
    adapter: &mut ReplayAdapter,
    time_ms: u64,
    input: Input,
    line_number: usize,
    log: &mut Journal<impl Write>,
) -> io::Result<Result<(), Failure>> {
    let previous = session.stage();
    if let Input::Delivery(
        _,
        Delivery::Game {
            event: Event::Denied(reason),
            ..
        },
    ) = &input
    {
        log.write(format_args!("server_reason={reason}"))?;
    }
    match &input {
        Input::Delivery(key, Delivery::Outgoing {sequence}) => log.write(format_args!(
            "line={line_number} time_ms={time_ms} session={} generation={} outgoing_seq={sequence}", key.id, key.generation
        ))?,
        Input::Delivery(key, Delivery::Game { sequence, event }) => log.write(format_args!(
            "line={line_number} time_ms={time_ms} stage={previous:?} session={} generation={} sequence={sequence} observation={event:?}", key.id, key.generation
        ))?,
        Input::Delivery(key, Delivery::Receipt { action, accepted }) => log.write(format_args!(
            "line={line_number} time_ms={time_ms} session={} generation={} receipt={action} accepted={accepted}", key.id, key.generation
        ))?,
        Input::Tick => log.write(format_args!("line={line_number} time_ms={time_ms} timer=tick"))?,
    }
    let update = match session.handle(time_ms, input) {
        Ok(update) => update,
        Err(reason) => return Ok(Err(reason)),
    };
    for fact in update.evidence {
        fact.log(log)?;
    }
    if let Some(disposition) = update.disposition {
        log.write(format_args!("delivery={disposition}"))?;
    }
    if let Some((id, outcome)) = update.retired {
        log.write(format_args!("action={id} outcome={outcome:?}"))?;
    }
    if previous != session.stage() {
        log.write(format_args!(
            "transition={previous:?}->{:?}",
            session.stage()
        ))?;
    }
    if let Some(action) = update.action {
        adapter.submit(action, session, log)?;
    }
    Ok(Ok(()))
}

fn parse_profile(line: &str) -> Option<ReplayConfig> {
    let fields: Vec<_> = line.split(',').collect();
    let [version, server, character, allow_create, radius, reselections, options @ ..] =
        fields.as_slice()
    else {
        return None;
    };
    let mut wire = None;
    let mut scene_policy = None;
    let (key, timeout_ms) = match (*version, options) {
        ("stage1-v1", []) => (
            SessionKey {
                id: 1,
                generation: 1,
            },
            None,
        ),
        ("stage1-v2", [session, generation, timeout]) => (
            SessionKey {
                id: positive(session)?,
                generation: positive(generation)?,
            },
            Some(u64::from(positive(timeout)?)),
        ),
        (
            "stage1-wire-v1",
            [session, generation, timeout, "acis409-746", name, slots, wait, age, progress, template, account],
        ) => {
            let timeout = u64::from(positive(timeout)?);
            let wait = u64::from(positive(wait)?);
            let age = u64::from(positive(age)?);
            let progress = u64::from(positive(progress)?);
            if wait >= timeout || age < wait || progress >= timeout {
                return None;
            }
            let fields: Vec<u32> = template
                .split(':')
                .map(str::parse)
                .collect::<Result<_, _>>()
                .ok()?;
            wire = Some(
                Interlude::new(
                    server.parse().ok()?,
                    positive(character)?,
                    name,
                    account,
                    slots.parse().ok()?,
                    fields.try_into().ok()?,
                )
                .ok()?,
            );
            scene_policy = Some((wait, age, progress));
            (
                SessionKey {
                    id: positive(session)?,
                    generation: positive(generation)?,
                },
                Some(timeout),
            )
        }
        _ => return None,
    };
    let profile = Profile {
        server: positive(server)?,
        character: positive(character)?,
        allow_create: allow_create.parse().ok()?,
        radius: positive(radius)?,
        reselections: reselections.parse().ok()?,
    };
    Some(ReplayConfig {
        profile,
        key,
        timeout_ms,
        wire,
        scene_policy,
    })
}

fn parse_wire_record(line: &str) -> Result<Record, Failure> {
    let fields: Vec<_> = line.split(',').collect();
    match fields.as_slice() {
        [time, "sent", session, generation, sequence, action, stream, hex] => Ok(Record::Sent {
            time_ms: time.parse().map_err(|_| INPUT)?,
            key: SessionKey {
                id: positive(session).ok_or(INPUT)?,
                generation: positive(generation).ok_or(INPUT)?,
            },
            sequence: sequence.parse().map_err(|_| INPUT)?,
            action: if *action == "client" {
                None
            } else {
                Some(action.parse().map_err(|_| INPUT)?)
            },
            stream: Stream::parse(stream).ok_or(PROFILE)?,
            hex: (*hex).to_owned(),
        }),
        ["service", stream, hex] => Ok(Record::Service(Output::Packet(
            Stream::parse(stream).ok_or(PROFILE)?,
            hex_frame(hex)?,
        ))),
        ["out", id, value] => {
            let output = match *value {
                "begin_login" => Output::BeginLogin,
                "await_roster" => Output::AwaitRoster,
                _ => return Err(INPUT),
            };
            Ok(Record::ExpectWire {
                id: id.parse().map_err(|_| INPUT)?,
                output,
            })
        }
        ["out", id, stream, hex] => Ok(Record::ExpectWire {
            id: id.parse().map_err(|_| INPUT)?,
            output: Output::Packet(Stream::parse(stream).ok_or(PROFILE)?, hex_frame(hex)?),
        }),
        [time, "in", session, generation, sequence, stream, hex] => Ok(Record::Frame {
            time_ms: time.parse().map_err(|_| INPUT)?,
            key: SessionKey {
                id: positive(session).ok_or(INPUT)?,
                generation: positive(generation).ok_or(INPUT)?,
            },
            sequence: sequence.parse().map_err(|_| INPUT)?,
            stream: Stream::parse(stream).ok_or(PROFILE)?,
            hex: (*hex).to_owned(),
        }),
        [_, "tick"] | [_, "ack", _, _, _, _] | [_, "event", _, _, _, "disconnect"] => {
            parse_record(line).ok_or(INPUT)
        }
        _ => Err(FORMAT),
    }
}

fn parse_record(line: &str) -> Option<Record> {
    let fields: Vec<_> = line.split(',').collect();
    match fields.as_slice() {
        ["expect", id, command @ ..] => Some(Record::Expect {
            id: id.parse().ok()?,
            decision: parse_decision(command)?,
        }),
        [time, "tick"] => Some(Record::Input {
            time_ms: time.parse().ok()?,
            input: Input::Tick,
        }),
        [time, kind, session, generation, id, fields @ ..] => {
            let key = SessionKey {
                id: positive(session)?,
                generation: positive(generation)?,
            };
            let id = id.parse().ok()?;
            let delivery = match (*kind, fields) {
                ("event", fields) => Delivery::Game {
                    sequence: id,
                    event: event_from_fields(fields)?,
                },
                ("ack", ["ok"]) => Delivery::Receipt {
                    action: id,
                    accepted: true,
                },
                ("ack", ["reject"]) => Delivery::Receipt {
                    action: id,
                    accepted: false,
                },
                _ => return None,
            };
            Some(Record::Input {
                time_ms: time.parse().ok()?,
                input: Input::Delivery(key, delivery),
            })
        }
        _ => None,
    }
}

fn parse_decision(fields: &[&str]) -> Option<Decision> {
    Some(match fields {
        ["login"] => Decision::Login,
        ["select_server", id] => Decision::SelectServer(positive(id)?),
        ["create_character", id] => Decision::CreateCharacter(positive(id)?),
        ["refresh_roster"] => Decision::RefreshRoster,
        ["select_character", id] => Decision::SelectCharacter(positive(id)?),
        ["enter_world"] => Decision::EnterWorld,
        ["select_target", id] => Decision::SelectTarget(positive(id)?),
        ["move", id, x, y, z] => Decision::Move {
            target: positive(id)?,
            destination: position([x, y, z]).ok()?,
        },
        _ => return None,
    })
}

fn positive(field: &str) -> Option<u32> {
    field
        .parse::<std::num::NonZeroU32>()
        .ok()
        .map(std::num::NonZeroU32::get)
}

fn ids(fields: &[&str]) -> Option<Vec<u32>> {
    fields.iter().map(|field| positive(field)).collect()
}

fn parse_event(line: &str) -> Option<Event> {
    let fields: Vec<_> = line.split(',').collect();
    event_from_fields(&fields)
}

fn event_from_fields(fields: &[&str]) -> Option<Event> {
    Some(match fields {
        ["login_ok"] => Event::LoginOk,
        ["servers", rest @ ..] => Event::Servers(ids(rest)?),
        ["server_ready", id] => Event::ServerReady(positive(id)?),
        ["roster", free, rest @ ..] => Event::Roster {
            free: free.parse().ok()?,
            characters: ids(rest)?,
        },
        ["created"] => Event::Created,
        ["character_selected", id] => Event::CharacterSelected(positive(id)?),
        ["world", character, actor, x, y, z] => Event::World {
            character: positive(character)?,
            actor: positive(actor)?,
            position: position([x, y, z]).ok()?,
        },
        ["object", id, kind, x, y, z] => Event::Object {
            id: positive(id)?,
            kind: match *kind {
                "npc" => Kind::Npc,
                "player" => Kind::Player,
                "item" => Kind::Item,
                _ => return None,
            },
            position: position([x, y, z]).ok()?,
        },
        ["removed", id] => Event::Removed(positive(id)?),
        ["scene_ready"] => Event::SceneReady,
        ["target", actor, id] => Event::Target {
            actor: positive(actor)?,
            id: positive(id)?,
        },
        ["position", actor, x, y, z] => Event::Position {
            actor: positive(actor)?,
            position: position([x, y, z]).ok()?,
        },
        ["rejected"] => Event::Rejected,
        ["disconnect"] => Event::Disconnect,
        ["timeout"] => Event::Timeout,
        _ => return None,
    })
}

#[cfg(test)]
mod tests;
