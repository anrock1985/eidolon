use crate::world::{distance_squared, Position};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Failure(pub &'static str, pub &'static str);

pub(crate) const INPUT: Failure = Failure("ERR-IG-021", "некорректная или неполная запись");
pub(crate) const ORDER: Failure = Failure("ERR-IG-021", "событие вне ожидаемой стадии");
pub(crate) const REJECTED: Failure = Failure("ERR-IG-022", "операция отклонена источником");
pub(crate) const LOST: Failure = Failure("ERR-IG-023", "связь потеряна, исход операции неизвестен");
pub(crate) const TIMEOUT: Failure = Failure("ERR-IG-025", "истекло ожидание подтверждения");

pub(crate) struct Profile {
    pub server: u32,
    pub character: u32,
    pub allow_create: bool,
    pub radius: u32,
    pub reselections: u8,
}

#[derive(Debug)]
pub(crate) enum Event {
    Unrelated,
    Denied(u32),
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
pub(crate) enum Kind {
    Player,
    Npc,
    Item,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Decision {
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
pub(crate) enum Stage {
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

pub(crate) struct Scenario {
    profile: Profile,
    pub(crate) stage: Stage,
    pub(crate) actor: u32,
    pub(crate) position: Position,
    position_ms: u64,
    objects: BTreeMap<u32, ObservedObject>,
    pub(crate) max_age_ms: Option<u64>,
    progress: Option<MovementProgress>,
    reselections: u8,
}

struct ObservedObject {
    kind: Kind,
    position: Position,
    updated_ms: u64,
}

struct MovementProgress {
    target: u32,
    destination: Position,
    best_distance: u128,
    last_progress_ms: u64,
}

impl Scenario {
    pub(crate) fn new(profile: Profile) -> Self {
        let reselections = profile.reselections;
        Self {
            profile,
            stage: Stage::Login,
            actor: 0,
            position: [0; 3],
            position_ms: 0,
            max_age_ms: None,
            progress: None,
            objects: BTreeMap::new(),
            reselections,
        }
    }

    pub(crate) fn observe(
        &mut self,
        event: Event,
        now_ms: u64,
        evidence: &mut Vec<Evidence>,
    ) -> Result<Option<Decision>, Failure> {
        match event {
            Event::Unrelated => return Ok(None),
            Event::Denied(_) => return Err(REJECTED),
            Event::Rejected => return Err(REJECTED),
            Event::Disconnect => return Err(LOST),
            Event::Timeout => return Err(TIMEOUT),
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
                return Err(Failure("ERR-IG-022", "сервер отсутствует в списке"));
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
                        return Err(Failure(
                            "ERR-IG-022",
                            "список не позволяет выбрать персонажа",
                        ));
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
                self.position_ms = now_ms;
                self.objects.remove(&actor);
                self.stage = Stage::Surroundings;
                None
            }
            (
                Stage::World | Stage::Surroundings | Stage::Target(_) | Stage::Approach { .. },
                Event::Object { id, kind, position },
            ) if self.stage != Stage::World || self.max_age_ms.is_some() => {
                if self.stage == Stage::World
                    && self.objects.len() >= 4096
                    && !self.objects.contains_key(&id)
                {
                    return Err(Failure(
                        "ERR-IG-023",
                        "слишком много объектов до подтверждения входа в мир",
                    ));
                }
                if matches!(kind, Kind::Item)
                    && (self.stage == Stage::Target(id)
                        || matches!(self.stage, Stage::Approach { id: target, .. } if target == id))
                {
                    return Err(Failure(
                        "ERR-IG-022",
                        "выбранный объект больше не является целью",
                    ));
                }
                let previous = self.objects.insert(
                    id,
                    ObservedObject {
                        kind,
                        position,
                        updated_ms: now_ms,
                    },
                );
                match self.stage {
                    Stage::Approach { id: target, origin } if id == target => {
                        let changed =
                            previous.is_some_and(|previous| previous.position != position);
                        if changed && self.positions_fresh(target, now_ms) {
                            self.approach(target, origin, now_ms, evidence)
                        } else {
                            self.check_arrival(now_ms, evidence);
                            None
                        }
                    }
                    _ => None,
                }
            }
            (
                Stage::World | Stage::Surroundings | Stage::Target(_) | Stage::Approach { .. },
                Event::Removed(id),
            ) if self.stage != Stage::World || self.max_age_ms.is_some() => {
                if id == self.actor {
                    return Err(Failure(
                        "ERR-IG-023",
                        "свой персонаж исчез из текущего мира",
                    ));
                }
                self.objects.remove(&id);
                let lost_target = match self.stage {
                    Stage::Target(target) | Stage::Approach { id: target, .. } => target == id,
                    _ => false,
                };
                if lost_target {
                    if self.reselections == 0 {
                        return Err(Failure("ERR-IG-025", "исчерпан предел повторного выбора"));
                    }
                    self.reselections -= 1;
                    if self.max_age_ms.is_none() {
                        // Записи v1/v2 передают новую сцену целиком после явной границы.
                        self.objects.clear();
                    }
                    self.progress = None;
                    self.stage = Stage::Surroundings;
                }
                None
            }
            (Stage::Surroundings, Event::SceneReady) => self.select_target(now_ms, evidence),
            (Stage::Target(expected), Event::Target { actor, id }) => {
                if actor == self.actor && id == expected {
                    if !self.positions_fresh(id, now_ms) {
                        return Err(Failure(
                            "ERR-IG-025",
                            "координаты при подтверждении цели устарели",
                        ));
                    }
                    self.approach(id, self.position, now_ms, evidence)
                } else {
                    None
                }
            }
            (Stage::Approach { id, .. }, Event::Target { actor, id: actual })
                if actor == self.actor && id != actual =>
            {
                return Err(Failure("ERR-IG-022", "подтверждённая цель сменилась"));
            }
            (
                Stage::World | Stage::Surroundings | Stage::Target(_) | Stage::Approach { .. },
                Event::Position { actor, position },
            ) if self.stage != Stage::World || self.max_age_ms.is_some() => {
                if actor == self.actor {
                    self.position = position;
                    self.position_ms = now_ms;
                    if let Some(progress) = &mut self.progress {
                        let distance = distance_squared(position, progress.destination);
                        if distance < progress.best_distance {
                            progress.best_distance = distance;
                            progress.last_progress_ms = now_ms;
                        }
                    }
                    self.check_arrival(now_ms, evidence);
                } else if let Some(object) = self.objects.get_mut(&actor) {
                    let moved = object.position != position;
                    object.position = position;
                    object.updated_ms = now_ms;
                    if let Stage::Approach { id, origin } = self.stage {
                        if moved && actor == id && self.positions_fresh(id, now_ms) {
                            return Ok(self.approach(id, origin, now_ms, evidence));
                        }
                        if actor == id {
                            self.check_arrival(now_ms, evidence);
                        }
                    }
                }
                None
            }
            (Stage::Surroundings | Stage::Approach { .. }, Event::Target { .. }) => None,
            _ => return Err(ORDER),
        };
        Ok(decision)
    }

    fn positions_fresh(&self, id: u32, now_ms: u64) -> bool {
        self.objects
            .get(&id)
            .is_some_and(|object| self.fresh_at(object, now_ms))
    }

    fn fresh_at(&self, object: &ObservedObject, now_ms: u64) -> bool {
        self.max_age_ms.is_none_or(|limit| {
            now_ms - self.position_ms <= limit && now_ms - object.updated_ms <= limit
        })
    }

    pub fn check_progress(&self, now_ms: u64, limit_ms: u64) -> Result<(), Failure> {
        if let (Stage::Approach { id, .. }, Some(progress)) = (self.stage, &self.progress) {
            if self.positions_fresh(id, now_ms)
                && self.position_ms.saturating_sub(progress.last_progress_ms) >= limit_ms
            {
                return Err(Failure(
                    "ERR-IG-029",
                    "координаты обновляются, но продвижения к цели нет",
                ));
            }
        }
        Ok(())
    }

    fn select_target(&mut self, now_ms: u64, evidence: &mut Vec<Evidence>) -> Option<Decision> {
        let mut best = None;
        for (&id, object) in &self.objects {
            let kind = object.kind;
            let squared = distance_squared(self.position, object.position);
            let eligible =
                id != self.actor && !matches!(kind, Kind::Item) && self.fresh_at(object, now_ms);
            evidence.push(Evidence::Candidate {
                id,
                kind,
                squared,
                eligible,
            });
            if eligible {
                let candidate = (squared, id);
                best = Some(best.map_or(candidate, |current| candidate.min(current)));
            }
        }
        best.map(|(_, id)| {
            self.stage = Stage::Target(id);
            Decision::SelectTarget(id)
        })
    }

    fn approach(
        &mut self,
        id: u32,
        origin: Position,
        now_ms: u64,
        evidence: &mut Vec<Evidence>,
    ) -> Option<Decision> {
        let destination = self.objects[&id].position;
        let squared = distance_squared(self.position, destination);
        let radius = self.profile.radius;
        evidence.push(Evidence::Approach {
            id,
            position: self.position,
            destination,
            squared,
            radius,
        });
        if matches!(self.stage, Stage::Target(_)) && squared <= u128::from(radius).pow(2) {
            self.stage = Stage::Complete;
            evidence.push(Evidence::Arrived { id, moved: false });
            return None;
        }
        self.stage = Stage::Approach { id, origin };
        self.check_arrival(now_ms, evidence);
        // Перемещение цели меняет ориентир, но не продлевает срок без движения персонажа.
        let last_progress_ms = self
            .progress
            .as_ref()
            .filter(|p| p.target == id)
            .map_or(now_ms, |p| p.last_progress_ms);
        self.progress = Some(MovementProgress {
            target: id,
            destination,
            best_distance: squared,
            last_progress_ms,
        });
        (self.stage != Stage::Complete).then_some(Decision::Move {
            target: id,
            destination,
        })
    }

    fn check_arrival(&mut self, now_ms: u64, evidence: &mut Vec<Evidence>) {
        if let Stage::Approach { id, origin } = self.stage {
            if !self.positions_fresh(id, now_ms) {
                return;
            }
            let squared = distance_squared(self.position, self.objects[&id].position);
            evidence.push(Evidence::ArrivalCheck {
                id,
                position: self.position,
                squared,
            });
            if self.position != origin && squared <= u128::from(self.profile.radius).pow(2) {
                self.stage = Stage::Complete;
                evidence.push(Evidence::Arrived { id, moved: true });
            }
        }
    }
}

pub(crate) enum Evidence {
    Candidate {
        id: u32,
        kind: Kind,
        squared: u128,
        eligible: bool,
    },
    Approach {
        id: u32,
        position: Position,
        destination: Position,
        squared: u128,
        radius: u32,
    },
    ArrivalCheck {
        id: u32,
        position: Position,
        squared: u128,
    },
    Arrived {
        id: u32,
        moved: bool,
    },
}
