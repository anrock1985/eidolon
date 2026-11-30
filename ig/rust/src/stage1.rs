use crate::world::{distance_squared, position, Position};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub(crate) enum RunError {
    Recorded,
    Log(io::Error),
}

#[derive(Clone, Copy)]
struct Failure(&'static str, &'static str);

const INPUT: Failure = Failure("ERR-IG-021", "некорректная или неполная запись");
const ORDER: Failure = Failure("ERR-IG-021", "событие вне ожидаемой стадии");
const REJECTED: Failure = Failure("ERR-IG-022", "операция отклонена источником");
const LOST: Failure = Failure("ERR-IG-023", "связь потеряна, исход операции неизвестен");
const TIMEOUT: Failure = Failure("ERR-IG-025", "истекло ожидание подтверждения");
type ReplayFailure = (usize, Option<Stage>, Failure);

struct Profile {
    server: u32,
    character: u32,
    allow_create: bool,
    radius: u32,
    reselections: u8,
}

#[derive(Debug)]
enum Event {
    LoginOk,
    Servers(Vec<u32>),
    ServerReady(u32),
    Roster {
        free: bool,
        characters: Vec<u32>,
    },
    Created,
    CharacterSelected(u32),
    World {
        character: u32,
        actor: u32,
        position: Position,
    },
    Object {
        id: u32,
        kind: Kind,
        position: Position,
    },
    Removed(u32),
    SceneReady,
    Target {
        actor: u32,
        id: u32,
    },
    Position {
        actor: u32,
        position: Position,
    },
    Rejected,
    Disconnect,
    Timeout,
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Player,
    Npc,
    Item,
}

#[derive(Debug)]
enum Decision {
    Login,
    SelectServer(u32),
    CreateCharacter(u32),
    RefreshRoster,
    SelectCharacter(u32),
    EnterWorld,
    SelectTarget(u32),
    Move { target: u32, destination: Position },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Login,
    Servers,
    Server,
    Roster,
    Create,
    Refresh,
    Character,
    World,
    Surroundings,
    Target(u32),
    Approach { id: u32, origin: Position },
    Complete,
}

struct Scenario {
    profile: Profile,
    stage: Stage,
    actor: u32,
    position: Position,
    objects: BTreeMap<u32, (Kind, Position)>,
    reselections: u8,
}

impl Scenario {
    fn new(profile: Profile) -> Self {
        let reselections = profile.reselections;
        Self {
            profile,
            stage: Stage::Login,
            actor: 0,
            position: [0; 3],
            objects: BTreeMap::new(),
            reselections,
        }
    }

    fn observe(
        &mut self,
        event: Event,
        log: &mut Journal<impl Write>,
    ) -> Result<Result<Option<Decision>, Failure>, io::Error> {
        match event {
            Event::Rejected => return Ok(Err(REJECTED)),
            Event::Disconnect => return Ok(Err(LOST)),
            Event::Timeout => return Ok(Err(TIMEOUT)),
            _ => {}
        }
        let decision = match (self.stage, event) {
            (Stage::Login, Event::LoginOk) => {
                self.stage = Stage::Servers;
                None
            }
            (Stage::Servers, Event::Servers(ids)) if ids.contains(&self.profile.server) => {
                self.stage = Stage::Server;
                Some(Decision::SelectServer(self.profile.server))
            }
            (Stage::Servers, Event::Servers(_)) => {
                return Ok(Err(Failure("ERR-IG-022", "сервер отсутствует в списке")));
            }
            (Stage::Server, Event::ServerReady(id)) if id == self.profile.server => {
                self.stage = Stage::Roster;
                None
            }
            (Stage::Roster | Stage::Refresh, Event::Roster { free, characters }) => {
                let matching = characters
                    .iter()
                    .filter(|&&id| id == self.profile.character)
                    .count();
                match matching {
                    1 => {
                        self.stage = Stage::Character;
                        Some(Decision::SelectCharacter(self.profile.character))
                    }
                    0 if self.stage == Stage::Roster && self.profile.allow_create && free => {
                        self.stage = Stage::Create;
                        Some(Decision::CreateCharacter(self.profile.character))
                    }
                    _ => {
                        return Ok(Err(Failure(
                            "ERR-IG-022",
                            "список не позволяет выбрать персонажа",
                        )));
                    }
                }
            }
            (Stage::Create, Event::Created) => {
                self.stage = Stage::Refresh;
                Some(Decision::RefreshRoster)
            }
            (Stage::Character, Event::CharacterSelected(id)) if id == self.profile.character => {
                self.stage = Stage::World;
                Some(Decision::EnterWorld)
            }
            (
                Stage::World,
                Event::World {
                    character,
                    actor,
                    position,
                },
            ) if character == self.profile.character => {
                self.actor = actor;
                self.position = position;
                self.stage = Stage::Surroundings;
                None
            }
            (
                Stage::Surroundings | Stage::Target(_) | Stage::Approach { .. },
                Event::Object { id, kind, position },
            ) => {
                if matches!(kind, Kind::Item)
                    && (self.stage == Stage::Target(id)
                        || matches!(self.stage, Stage::Approach { id: target, .. } if target == id))
                {
                    return Ok(Err(Failure(
                        "ERR-IG-022",
                        "выбранный объект больше не является целью",
                    )));
                }
                let previous = self.objects.insert(id, (kind, position));
                match self.stage {
                    Stage::Approach { id: target, origin } if id == target => {
                        let changed = previous.is_some_and(|(_, previous)| previous != position);
                        if changed {
                            self.approach(target, origin, log)?
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            }
            (
                Stage::Surroundings | Stage::Target(_) | Stage::Approach { .. },
                Event::Removed(id),
            ) => {
                self.objects.remove(&id);
                let lost_target = match self.stage {
                    Stage::Target(target) | Stage::Approach { id: target, .. } => target == id,
                    _ => false,
                };
                if lost_target {
                    if self.reselections == 0 {
                        return Ok(Err(Failure(
                            "ERR-IG-025",
                            "исчерпан предел повторного выбора",
                        )));
                    }
                    self.reselections -= 1;
                    self.objects.clear();
                    self.stage = Stage::Surroundings;
                }
                None
            }
            (Stage::Surroundings, Event::SceneReady) => self.select_target(log)?,
            (Stage::Target(expected), Event::Target { actor, id }) => {
                if actor == self.actor && id == expected {
                    self.approach(id, self.position, log)?
                } else {
                    None
                }
            }
            (Stage::Approach { id, .. }, Event::Target { actor, id: actual })
                if actor == self.actor && id != actual =>
            {
                return Ok(Err(Failure("ERR-IG-022", "подтверждённая цель сменилась")));
            }
            (
                Stage::Surroundings | Stage::Target(_) | Stage::Approach { .. },
                Event::Position { actor, position },
            ) => {
                if actor == self.actor {
                    self.position = position;
                    self.check_arrival(log)?;
                }
                None
            }
            (Stage::Surroundings | Stage::Approach { .. }, Event::Target { .. }) => None,
            _ => return Ok(Err(ORDER)),
        };
        Ok(Ok(decision))
    }

    fn select_target(&mut self, log: &mut Journal<impl Write>) -> io::Result<Option<Decision>> {
        let mut best = None;
        for (&id, &(kind, destination)) in &self.objects {
            let squared = distance_squared(self.position, destination);
            let eligible = id != self.actor && !matches!(kind, Kind::Item);
            log.write(format_args!(
                "candidate id={id} kind={kind:?} distance_squared={squared} eligible={eligible}"
            ))?;
            if eligible {
                let candidate = (squared, id);
                best = Some(best.map_or(candidate, |current| candidate.min(current)));
            }
        }
        Ok(best.map(|(_, id)| {
            self.stage = Stage::Target(id);
            Decision::SelectTarget(id)
        }))
    }

    fn approach(
        &mut self,
        id: u32,
        origin: Position,
        log: &mut Journal<impl Write>,
    ) -> io::Result<Option<Decision>> {
        let destination = self.objects[&id].1;
        let squared = distance_squared(self.position, destination);
        let radius = self.profile.radius;
        log.write(format_args!(
            "approach target={id} position={:?} destination={destination:?} distance_squared={squared} radius={radius}",
            self.position
        ))?;
        if matches!(self.stage, Stage::Target(_)) && squared <= u128::from(radius).pow(2) {
            self.stage = Stage::Complete;
            log.write(format_args!("arrival=already_near target={id}"))?;
            return Ok(None);
        }
        self.stage = Stage::Approach { id, origin };
        self.check_arrival(log)?;
        Ok((self.stage != Stage::Complete).then_some(Decision::Move {
            target: id,
            destination,
        }))
    }

    fn check_arrival(&mut self, log: &mut Journal<impl Write>) -> io::Result<()> {
        if let Stage::Approach { id, origin } = self.stage {
            let squared = distance_squared(self.position, self.objects[&id].1);
            log.write(format_args!(
                "arrival_check target={id} position={:?} distance_squared={squared}",
                self.position
            ))?;
            if self.position != origin && squared <= u128::from(self.profile.radius).pow(2) {
                self.stage = Stage::Complete;
                log.write(format_args!("arrival=movement_confirmed target={id}"))?;
            }
        }
        Ok(())
    }
}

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
    let mut journal = Journal {
        output: BufWriter::new(output),
        start: Instant::now(),
    };
    let utc_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    journal
        .write(format_args!(
            "mode=stage1_replay source=fixture version=1 utc_unix_ms={utc_ms}"
        ))
        .map_err(RunError::Log)?;
    let result = match File::open(recording) {
        Ok(file) => play(BufReader::new(file), &mut journal).map_err(RunError::Log)?,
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

fn play(
    input: impl BufRead,
    log: &mut Journal<impl Write>,
) -> io::Result<Result<(), ReplayFailure>> {
    let mut lines = input.lines();
    let profile = match lines
        .next()
        .and_then(Result::ok)
        .and_then(|line| parse_profile(&line))
    {
        Some(profile) => profile,
        None => return Ok(Err((1, None, INPUT))),
    };
    log.write(format_args!(
        "profile server={} character={} radius={}",
        profile.server, profile.character, profile.radius
    ))?;
    let mut scenario = Scenario::new(profile);
    Decision::Login.log(log)?;
    let mut line_number = 1;
    for line in lines {
        line_number += 1;
        let event = match line.ok().and_then(|line| parse_event(&line)) {
            Some(event) => event,
            None => return Ok(Err((line_number, Some(scenario.stage), INPUT))),
        };
        if scenario.stage == Stage::Complete {
            return Ok(Err((line_number, Some(scenario.stage), ORDER)));
        }
        let previous = scenario.stage;
        log.write(format_args!(
            "line={line_number} stage={previous:?} observation={event:?}"
        ))?;
        match scenario.observe(event, log)? {
            Ok(decision) => {
                if let Some(decision) = decision {
                    decision.log(log)?;
                }
            }
            Err(failure) => return Ok(Err((line_number, Some(previous), failure))),
        }
        if scenario.stage != previous {
            log.write(format_args!(
                "transition={previous:?}->{:?}",
                scenario.stage
            ))?;
        }
    }
    if scenario.stage == Stage::Complete {
        Ok(Ok(()))
    } else {
        Ok(Err((line_number, Some(scenario.stage), INPUT)))
    }
}

fn parse_profile(line: &str) -> Option<Profile> {
    let fields: Vec<_> = line.split(',').collect();
    let ["stage1-v1", server, character, allow_create, radius, reselections] = fields.as_slice()
    else {
        return None;
    };
    Some(Profile {
        server: positive(server)?,
        character: positive(character)?,
        allow_create: allow_create.parse().ok()?,
        radius: positive(radius)?,
        reselections: reselections.parse().ok()?,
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
    Some(match fields.as_slice() {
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
mod tests {
    use super::*;

    const EXISTING: &str = include_str!("../../fixtures/stage1-existing.csv");
    const CREATE: &str = include_str!("../../fixtures/stage1-create.csv");

    fn run(fixture: &str) -> (Result<(), ReplayFailure>, String) {
        let mut log = Journal {
            output: Vec::new(),
            start: Instant::now(),
        };
        let result = play(fixture.as_bytes(), &mut log).unwrap();
        (result, String::from_utf8(log.output).unwrap())
    }

    #[test]
    fn confirms_nearest_npc_and_ignores_items_self_and_foreign_confirmation() {
        let (result, log) = run(EXISTING);
        assert!(result.is_ok());
        assert!(!log.contains("decision=create_character"));
        assert!(log.contains("decision=select_target id=20"));
        assert!(!log.contains("decision=select_target id=11"));
        assert!(!log.contains("decision=select_target id=100"));
        assert_eq!(log.matches("decision=move").count(), 1);
        let confirmation = log.find("observation=Target { actor: 100").unwrap();
        assert!(log.find("decision=move").unwrap() > confirmation);
        assert!(log.contains("arrival=movement_confirmed target=20"));
    }

    #[test]
    fn creates_once_and_adjusts_destination_when_player_moves() {
        let (result, log) = run(CREATE);
        assert!(result.is_ok());
        assert_eq!(log.matches("decision=create_character id=7").count(), 1);
        assert!(
            log.find("decision=refresh_roster").unwrap()
                < log.find("decision=select_character").unwrap()
        );
        assert!(log.contains("decision=select_target id=21"));
        assert!(log.contains("decision=move target=21 destination=[45, 0, 0]"));
    }

    #[test]
    fn does_not_repeat_creation_when_response_is_lost() {
        let (prefix, _) = CREATE.split_once("created\n").unwrap();
        let (result, log) = run(&format!("{prefix}disconnect\n"));
        assert!(matches!(
            result,
            Err((_, Some(Stage::Create), Failure("ERR-IG-023", _)))
        ));
        assert_eq!(log.matches("decision=create_character").count(), 1);
        assert!(!log.contains("decision=select_character"));
    }

    #[test]
    fn distance_ties_select_smaller_id_and_lost_target_requires_fresh_scene() {
        let fixture = EXISTING.replace(
            "object,21,player,60,0,0\nobject,20,npc,40,0,0\nscene_ready\ntarget,999,20\ntarget,100,20\nposition,100,35,0,0",
            "object,21,player,40,0,0\nobject,20,npc,40,0,0\nscene_ready\nremoved,20\nscene_ready\nobject,21,player,40,0,0\nscene_ready\ntarget,100,21\nposition,100,35,0,0",
        );
        let (result, log) = run(&fixture);
        assert!(result.is_ok());
        let first = log.find("decision=select_target id=20").unwrap();
        let second = log.find("decision=select_target id=21").unwrap();
        let fresh = log.rfind("observation=SceneReady").unwrap();
        assert!(first < fresh && fresh < second);
    }

    #[test]
    fn target_moving_into_radius_does_not_prove_own_movement() {
        let fixture = EXISTING.replace(
            "position,100,35,0,0",
            "object,20,npc,5,0,0\nposition,100,0,0,0\ntimeout",
        );
        let (result, log) = run(&fixture);
        assert!(matches!(
            result,
            Err((_, Some(Stage::Approach { .. }), Failure("ERR-IG-025", _)))
        ));
        assert!(!log.contains("arrival=movement_confirmed"));
    }

    #[test]
    fn does_not_echo_unrecognized_input_into_log() {
        let (result, log) = run("stage1-v1,2,7,true,10,1\npassword=synthetic_secret\n");
        assert!(matches!(
            result,
            Err((2, Some(Stage::Login), Failure("ERR-IG-021", _)))
        ));
        assert!(!log.contains("synthetic_secret"));
    }
}
