//! Публичный контракт IG v2. Группу нельзя восстановить из списка видимых объектов.
use super::live_state::{self, WorldFormat};
use super::login::Outcome;
use super::protocol::{self, take, take_string, INVALID_FRAME};
use crate::sessions::{GameAction, Heartbeat, Member, Party, Vitals, Watch};
use std::io::{Read, Write};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[path = "party_invites.rs"]
mod invites;
#[path = "party_observations.rs"]
mod observations;

const CAP_PARTY: u32 = 0x2000;
const CAP_STOP_MOVEMENT: u32 = 0x10000;
const CAP_PARTY_ACTIONS: u32 = 0x20000;
pub(super) const FLAG: u32 = 8;
pub(super) const EVENT: u16 = 0x005B;
const QUERY: u16 = 0x0059;

struct Creation {
    generation: u32,
    invited: u32,
    name: String,
    requested: u32,
    sent: Instant,
}

impl Creation {
    fn observed(&self, party: &Party, own: u32) -> Option<u32> {
        match party {
            Party::Active {
                leader,
                members,
                distribution,
            } if *leader == own
                && members
                    .iter()
                    .any(|m| m.id == self.invited && m.name.eq_ignore_ascii_case(&self.name)) =>
            {
                Some(*distribution)
            }
            _ => None,
        }
    }
}

// Перед передачей приглашения сверяется профиль участника, для остальных имён — текущий состав.
fn context_command(action: &GameAction, distribution: u32) -> (u16, Vec<u8>) {
    let mut body = match action {
        GameAction::Town => return (11, 0u32.to_le_bytes().to_vec()),
        GameAction::Invite(..) => vec![0x29],
        GameAction::Leave => vec![0x2b],
        GameAction::Expel(..) => vec![0x2c],
        GameAction::Transfer(..) => vec![0xd0, 4, 0],
    };
    if let GameAction::Expel(_, name)
    | GameAction::Transfer(_, name)
    | GameAction::Invite(_, name) = action
    {
        for unit in name.encode_utf16().chain([0]) {
            body.extend(unit.to_le_bytes());
        }
    }
    if matches!(action, GameAction::Invite(..)) {
        body.extend(distribution.to_le_bytes());
    }
    let size = (body.len() + 2) as u16;
    let mut fields = vec![2];
    fields.extend(u32::from(size).to_le_bytes());
    fields.extend(size.to_le_bytes());
    fields.extend(body);
    (15, fields)
}

fn number(input: &mut &[u8]) -> Result<u32, &'static str> {
    Ok(u32::from_le_bytes(take(input)?))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ExpectedTarget {
    generation: u32,
    object_id: u32,
    incarnation: u32,
}

impl ExpectedTarget {
    fn selected(world: &live_state::WorldSnapshot, details: &live_state::Details) -> Option<Self> {
        let object_id = world.target_id;
        let incarnation = details.target_incarnation?;
        (object_id != 0 && incarnation != 0).then_some(Self {
            generation: world.generation,
            object_id,
            incarnation,
        })
    }
}

// Ожидание принадлежит исходному поручению. Заменять его последней выбранной целью нельзя.
fn append_target(
    command: &mut Vec<u8>,
    kind: u16,
    negotiated: bool,
    expected: Option<ExpectedTarget>,
    selected: Option<ExpectedTarget>,
) -> Result<(), &'static str> {
    if !matches!(kind, 5 | 13) || !negotiated {
        return if expected.is_some() {
            Err("ERR-IG-022: проверка адресата недоступна. Команда не передана.")
        } else {
            Ok(())
        };
    }
    if let Some(target) = expected {
        if target.object_id == 0 || target.incarnation == 0 || selected != Some(target) {
            return Err("ERR-IG-022: адресат изменился. Команда не передана.");
        }
        command.push(1);
        command.extend(target.generation.to_le_bytes());
        command.extend(target.object_id.to_le_bytes());
        command.extend(target.incarnation.to_le_bytes());
    } else {
        command.push(0);
    }
    Ok(())
}

fn command_hint(kind: u16, negotiated: bool, code: u32) -> &'static str {
    if negotiated && matches!(kind, 5 | 13) && code == 8 {
        "ERR-GL-108 — выбранная цель больше не подтверждена. Команда не передана. Сверьте цель заново."
    } else {
        live_state::status_hint(code)
    }
}

#[derive(Debug)]
struct Snapshot {
    generation: u32,
    revision: u32,
    party: Party,
}

fn decode(
    mut bytes: &[u8],
    event: bool,
    session: u32,
    own: u32,
    cp_class: bool,
) -> Result<Option<Snapshot>, String> {
    let source = number(&mut bytes)?;
    if source != session {
        return if event {
            Ok(None)
        } else {
            Err(INVALID_FRAME.into())
        };
    }
    if !event {
        let status = number(&mut bytes)?;
        if status != 0 {
            return Err(format!("ERR-IG-022: QueryParty отклонён, код {status}."));
        }
    }
    let generation = number(&mut bytes)?;
    let _world_revision = number(&mut bytes)?;
    let revision = number(&mut bytes)?;
    if event && take::<1>(&mut bytes)?[0] > 4 {
        return Err(INVALID_FRAME.into());
    }
    let [state] = take(&mut bytes)?;
    let leader = number(&mut bytes)?;
    let distribution = number(&mut bytes)?;
    let [included] = take(&mut bytes)?;
    let count = u16::from_le_bytes(take(&mut bytes)?);
    if included > 1 || (state != 2 && (count != 0 || included != 0)) {
        return Err(INVALID_FRAME.into());
    }
    let mut members = Vec::new();
    let mut previous = 0;
    for _ in 0..count {
        let id = number(&mut bytes)?;
        let name = take_string(&mut bytes)?;
        if id <= previous || name.chars().any(char::is_control) {
            return Err(INVALID_FRAME.into());
        }
        previous = id;
        let mut member = Member {
            id,
            name: name.into(),
            dead: None,
            vitals: Vitals {
                cp: [number(&mut bytes)?, number(&mut bytes)?],
                hp: [number(&mut bytes)?, number(&mut bytes)?],
                mp: [number(&mut bytes)?, number(&mut bytes)?],
            },
            level: number(&mut bytes)?,
            class_id: Some(number(&mut bytes)?),
        };
        if cp_class {
            let mask = live_state::presence(&mut bytes)?;
            if mask & 3 != 3 {
                member.vitals.cp = [0; 2];
            }
            if mask & 4 == 0 {
                member.class_id = None;
            }
        } else if member.class_id == Some(0) {
            member.class_id = None;
        }
        members.push(member);
    }
    if !event {
        take_string(&mut bytes)?;
    }
    if !bytes.is_empty() {
        return Err(INVALID_FRAME.into());
    }
    let contains = |id| members.iter().any(|m| m.id == id);
    let party = match state {
        0 if !event && revision == 0 && leader == 0 => Party::InitialUnknown,
        0 => Party::Unknown,
        1 => Party::Solo,
        2 if included == 1 && contains(own) && (leader == 0 || contains(leader)) => Party::Active {
            leader,
            distribution,
            members,
        },
        2 => Party::Unknown,
        _ => return Err(INVALID_FRAME.into()),
    };
    Ok(Some(Snapshot {
        generation,
        revision,
        party,
    }))
}

#[derive(Default)]
struct Cache(Option<Snapshot>);

impl Cache {
    fn observed_party(&self, actors: &[live_state::ActorSummary]) -> Party {
        let Some(snapshot) = &self.0 else {
            return Party::Unknown;
        };
        let mut party = snapshot.party.clone();
        if let Party::Active { members, .. } = &mut party {
            // Состав отсортирован при декодировании. Видимость относится только к этому снимку.
            for actor in actors.iter().filter(|actor| actor.kind == 1) {
                if let Ok(index) = members.binary_search_by_key(&actor.id, |member| member.id) {
                    members[index].dead = Some(actor.dead);
                }
            }
        }
        party
    }

    fn event(&mut self, update: Snapshot) {
        let Some(old) = &self.0 else { return };
        if update.generation != old.generation {
            self.0 = None;
            return;
        }
        match update.revision.wrapping_sub(old.revision) {
            0 => (),
            1 => self.0 = Some(update),
            _ => self.0 = None,
        }
    }
}

pub(super) fn supervise<S: Read + Write>(
    mut outcome: Outcome<S>,
    format: WorldFormat,
    server: u8,
    watch: &Watch,
    reconnect: impl FnOnce() -> Result<(S, protocol::HelloAck), String>,
    mut record: impl FnMut(&str) -> Result<(), String>,
) -> Result<Outcome<S>, String> {
    let initial = outcome.snapshot.as_ref().ok_or(INVALID_FRAME)?;
    let mut trial = super::step::Trial::new(initial.generation, false);
    let result = monitor(&mut outcome, format, server, watch, &mut trial, &mut record);
    watch.team.lock().unwrap().reset();
    watch.finish_context("Сессия прервана. Повтора нет.");
    match result {
        Ok(()) => return Ok(outcome),
        Err(error) if !error.starts_with("ERR-IG-023:") || watch.cancel.load(Ordering::Acquire) => {
            return Err(error)
        }
        Err(error) => record(&format!("event=panel_link_lost reason={error:?}"))?,
    }
    watch.recovering.store(true, Ordering::Release);
    if watch.step_busy.load(Ordering::Acquire) {
        watch.finish_step(
            "ERR-IG-023: разрыв во время шага. Проверьте позицию и цель. Повтор отключён.".into(),
        );
        record("event=step_interrupted repeat=false")?;
    }
    drop(outcome.stream);
    let (stream, agent) = reconnect()?;
    if agent.version != outcome.agent.version || agent.capabilities != outcome.agent.capabilities {
        return Err("ERR-IG-027: при восстановлении изменился контракт IG.".into());
    }
    outcome.stream = stream;
    record("event=panel_resync repeat_login=false repeat_action=false")?;
    let result = monitor(&mut outcome, format, server, watch, &mut trial, record);
    watch.team.lock().unwrap().reset();
    watch.finish_context("Сессия прервана. Повтора нет.");
    result?;
    Ok(outcome)
}

#[derive(Default)]
struct Scene {
    previous: std::collections::BTreeMap<u32, (u8, [i32; 3], bool, u8)>,
    stamp: Option<(u32, u32)>,
    event_revision: u32,
}

impl Scene {
    // Короткое появление и удаление между двумя снимками тоже должны попасть в журнал.
    fn observe(
        &mut self,
        mut data: &[u8],
        session: u32,
        own: u32,
        format: WorldFormat,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        if number(&mut data)? != session {
            return Ok(());
        }
        let revision = number(&mut data)?;
        if u16::from_le_bytes(take(&mut data)?) != 2 {
            return Ok(());
        }
        let kind = u16::from_le_bytes(take(&mut data)?);
        // Снимок не содержит историю применений. Одна ревизия может сопровождать несколько событий.
        observations::record_event(revision, kind, data, record)?;
        if self.stamp.is_some_and(|(_, last)| revision <= last) || revision < self.event_revision {
            return Ok(());
        }
        if matches!(kind, 1..=4) {
            let (actor, _, tag) = live_state::read_actor_event(&mut data, format)?;
            let item = if kind == 4 {
                let item_id = number(&mut data)?;
                let count = number(&mut data)?;
                format!(" item_id={item_id} count={count}")
            } else {
                String::new()
            };
            if !data.is_empty() {
                return Err(INVALID_FRAME.into());
            }
            if actor.id == own || actor.id == 0 {
                return Ok(());
            }
            self.previous
                .insert(actor.id, (actor.kind, actor.position, actor.dead, tag));
            record(&format!(
                "event=panel_actor_seen revision={revision} id={} kind={} position={:?} summon={tag}{item}",
                actor.id, actor.kind, actor.position
            ))?;
        } else if matches!(kind, 6..=8 | 11 | 12 | 25) {
            let id = number(&mut data)?;
            match kind {
                8 => {
                    self.previous.remove(&id);
                    record(&format!(
                        "event=panel_actor_removed revision={revision} id={id}"
                    ))?;
                }
                11 | 12 => {
                    if let Some(actor) = self.previous.get_mut(&id) {
                        actor.2 = kind == 11;
                    }
                }
                _ => {
                    let pos = [
                        number(&mut data)? as i32,
                        number(&mut data)? as i32,
                        number(&mut data)? as i32,
                    ];
                    if kind != 7 {
                        take::<4>(&mut data)?;
                    }
                    if let Some(actor) = self.previous.get_mut(&id) {
                        actor.1 = pos;
                    }
                }
            }
            if !data.is_empty() {
                return Err(INVALID_FRAME.into());
            }
        } else if !matches!(kind, 14 | 15 | 28) {
            return Ok(());
        }
        self.event_revision = revision;
        Ok(())
    }

    fn publish(
        &mut self,
        world: &live_state::WorldSnapshot,
        inventory: u16,
        watch: &Watch,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        let generation = world.generation;
        let revision = world.revision;
        if self.stamp == Some((generation, revision)) {
            return Ok(());
        }
        if self.stamp.is_none_or(|(epoch, _)| epoch != generation) {
            self.previous.clear();
        }
        let mut current = std::collections::BTreeMap::new();
        let mut counts = [0usize; 4];
        let excluded = world.excluded.as_ref().map_or(0, Vec::len);
        for (actor, tag) in world
            .actors
            .iter()
            .map(|a| (a, 0))
            .chain(world.excluded.iter().flatten().map(|(a, t)| (a, *t)))
        {
            if actor.id == world.own.id || actor.id == 0 {
                continue;
            }
            if tag == 0 && actor.kind <= 3 {
                counts[actor.kind as usize] += 1;
            }
            let value = (actor.kind, actor.position, actor.dead, tag);
            if current.insert(actor.id, value).is_some() {
                return Err(INVALID_FRAME.into());
            }
            if self
                .previous
                .get(&actor.id)
                .is_none_or(|old| old.0 != actor.kind || old.2 != actor.dead || old.3 != tag)
            {
                let dead = match (tag, actor.dead) {
                    (_, true) => "true",
                    (0, false) => "false",
                    _ => "unknown",
                };
                record(&format!(
                    "event=panel_object revision={revision} id={} kind={} position={:?} dead={dead} summon={tag}",
                    actor.id, actor.kind, actor.position
                ))?;
            }
        }
        for id in self.previous.keys().filter(|id| !current.contains_key(id)) {
            record(&format!("event=panel_removed revision={revision} id={id}"))?;
        }
        let [_, players, npcs, items] = counts;
        let position = world.own.position;
        let target = world.target_id;
        record(&format!(
            "event=panel_world generation={generation} revision={revision} position={position:?} \
             target={target} players={players} npc={npcs} ground={items} inventory={inventory} excluded={excluded}"
        ))?;
        *watch.scene.lock().unwrap()=format!(
            "Позиция {position:?} · Цель {target} · Игроки {players} · NPC {npcs} · На земле {items} \
             · Инвентарь {inventory} · Исключены {excluded} · Ревизия {revision}"
        );
        self.previous = current;
        self.stamp = Some((generation, revision));
        Ok(())
    }
}

pub(super) fn monitor<S: Read + Write>(
    outcome: &mut Outcome<S>,
    format: WorldFormat,
    server: u8,
    watch: &Watch,
    trial: &mut super::step::Trial,
    mut record: impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    let session = &outcome.session;
    let initial = outcome.snapshot.as_ref().ok_or(INVALID_FRAME)?;
    let own = initial.own.id;
    let mut generation = initial.generation;
    let stream = &mut outcome.stream;
    let supported = outcome.agent.capabilities & CAP_PARTY != 0;
    let mut cache = Cache::default();
    let mut seq = 1000u32;
    let mut scene = Scene::default();
    let mut last_positions = std::collections::BTreeMap::new();
    let mut last_companions = std::collections::BTreeMap::new();
    let mut last_target = None;
    let mut creation: Option<Creation> = None;
    let mut was_paused = false;
    watch.begin_monitoring();
    let mut first = true;
    record(&format!(
        "event=panel_connected session={} pid={} generation={generation} party_supported={supported}",
        session.id,session.pid
    ))?;
    let format = format.panel(outcome.agent.capabilities);
    let party_actions = outcome.agent.capabilities & CAP_PARTY_ACTIONS != 0;
    let accept_enabled = supported && party_actions;
    let mut invitations = invites::Invitations::new(session.id, generation);
    watch.party_actions.store(false, Ordering::Release);
    if supported || format.cp_class || format.position {
        // Повторный Hello заменяет все флаги текущего соединения.
        let flags = format.flags()
            | if supported { FLAG } else { 0 }
            | if accept_enabled { invites::FLAG } else { 0 };
        let hello = protocol::handshake(stream, flags, &mut record)?;
        if hello.capabilities != outcome.agent.capabilities
            || hello.version != outcome.agent.version
        {
            return Err("ERR-IG-027: изменился профиль API IG.".into());
        }
    }
    let can_stop = outcome.agent.capabilities & CAP_STOP_MOVEMENT != 0;
    watch.party_actions.store(accept_enabled, Ordering::Release);
    record(&format!(
        "event=panel_contract cp_class={} actor_position={} stop_movement={can_stop} party={supported} \
         party_actions_offered={party_actions} party_actions_enabled={accept_enabled} targeted_actions={}",
        format.cp_class, format.position, format.targeted_actions
    ))?;
    let mut last_attributes = None;
    let mut last_sync = None;
    let mut resync_started = None;
    while !watch.cancel.load(Ordering::Acquire) {
        let started = Instant::now();
        let previous = scene.stamp;
        let mut request = |kind, body: &[u8], cache: &mut Cache| {
            seq = seq.wrapping_add(1).max(1000);
            live_state::request_with_events(stream, kind, kind + 1, seq, body, |kind, payload| {
                if accept_enabled {
                    invitations.observe(kind, payload, watch, &mut record)?;
                }
                if kind == protocol::SESSION_EVENT {
                    scene.observe(payload, session.id, own, format, &mut record)?;
                    trial.observe(payload, session.id, own, &mut record)?;
                }
                if kind == EVENT {
                    if let Some(update) = decode(payload, true, session.id, own, format.cp_class)? {
                        let revision = update.revision;
                        let source = update.generation;
                        cache.event(update);
                        record(&format!(
                            "event=party_event session={} generation={source} party_revision={revision} resync={}",
                            session.id,cache.0.is_none()
                        ))?;
                    }
                }
                Ok(())
            })
        };
        let list = request(0x50, &[], &mut cache)?;
        if live_state::session_state(&list, session)? != (3, u32::from(server)) {
            return Err("ERR-IG-022: текущая сессия вышла из мира.".into());
        }
        let id = session.id.to_le_bytes();
        let bytes = request(0x52, &id, &mut cache)?;
        let received = Instant::now();
        let (mut world, items, vitals, details) =
            live_state::decode_scene(&bytes, session.id, format)?;
        world.run_dir = initial.run_dir.clone();
        if previous
            .is_some_and(|(epoch, revision)| epoch == world.generation && revision > world.revision)
        {
            return Err("ERR-IG-022: получен устаревший снимок мира.".into());
        }
        if world.own.id != own || world.own_name != initial.own_name {
            return Err("ERR-IG-022: активный персонаж сменился.".into());
        }
        if world.generation != generation {
            generation = world.generation;
            last_positions.clear();
            last_companions.clear();
            last_target = None;
            cache.0 = None;
        }
        let refresh_party = watch.refresh_party.swap(false, Ordering::AcqRel);
        if supported
            && (cache.0.is_none()
                || refresh_party
                || watch.context_busy()
                || last_sync.is_none_or(|t| started.duration_since(t) >= Duration::from_secs(10)))
        {
            let payload = request(QUERY, &id, &mut cache)?;
            cache.0 = decode(&payload, false, session.id, own, format.cp_class)?
                .filter(|s| s.generation == generation);
            last_sync = Some(started);
            if let Some(snapshot) = &cache.0 {
                let (state, count, leader, distribution) = match &snapshot.party {
                    Party::Unknown | Party::InitialUnknown => ("unknown", 0, 0, None),
                    Party::Solo => ("none", 0, 0, None),
                    Party::Active {
                        members,
                        leader,
                        distribution,
                    } => ("active", members.len(), *leader, Some(*distribution)),
                };
                record(&format!(
                    "event=party_ack session={} generation={generation} party_revision={} \
                     state={state} members={count} leader={leader} distribution={distribution:?} initial={}",
                    session.id, snapshot.revision, snapshot.party == Party::InitialUnknown
                ))?;
            }
        }
        if previous.is_some_and(|(epoch, _)| epoch != generation) {
            scene.event_revision = 0;
        }
        if scene.event_revision > world.revision {
            if resync_started.get_or_insert(started).elapsed() >= Duration::from_secs(3) {
                return Err("ERR-IG-023: снимок мира отстаёт от событий более трёх секунд.".into());
            }
            record("event=panel_world_resync reason=newer_event")?;
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        resync_started = None;
        let selected = ExpectedTarget::selected(&world, &details);
        if selected != last_target {
            if let Some(target) = selected {
                record(&format!(
                    "event=panel_target generation={generation} object_id={} incarnation={}",
                    target.object_id, target.incarnation
                ))?;
            } else {
                record(&format!(
                    "event=panel_target generation={generation} confirmed=false"
                ))?;
            }
            last_target = selected;
        }
        for (id, companion) in &details.companions {
            if last_companions.get(id) != Some(companion) {
                let value = |n: Option<u32>| n.map_or_else(|| "unknown".into(), |v| v.to_string());
                record(&format!(
                    "event=panel_companion generation={generation} revision={} object_id={id} \
                     summon={} incarnation={} hp={}/{} mp={}/{} dead={}",
                    world.revision,
                    companion.kind,
                    value(companion.incarnation),
                    value(companion.hp[0]),
                    value(companion.hp[1]),
                    value(companion.mp[0]),
                    value(companion.mp[1]),
                    if companion.dead == Some(true) {
                        "true"
                    } else {
                        "unknown"
                    }
                ))?;
            }
        }
        let attributes = (generation, vitals.cp, details.class_id);
        if format.cp_class && last_attributes != Some(attributes) {
            record(&format!(
                "event=panel_own_attributes generation={generation} object={own} cp={:?} class_id={:?}",
                vitals.cp, details.class_id
            ))?;
            last_attributes = Some(attributes);
        }
        trial.track_position(details.own_position);
        if format.position {
            for (object, stamp) in &details.positions {
                if last_positions.get(object) != Some(stamp) {
                    record(&format!(
                        "event=panel_position generation={generation} object={object} incarnation={} position_revision={} position_tick_ms={}",
                        stamp.incarnation, stamp.revision, stamp.tick_ms
                    ))?;
                }
            }
        }
        let heartbeat = Heartbeat {
            at: started,
            pid: session.pid,
            session: session.id,
            generation,
            own,
            dead: world.own.dead,
            vitals,
            class_id: details.class_id,
            party: cache.observed_party(&world.actors),
        };
        let tick_ms = u64::from_le_bytes(bytes[4..12].try_into().unwrap());
        trial.observe_team(
            watch,
            &world,
            &details,
            started,
            tick_ms,
            can_stop && outcome.agent.capabilities & 0x0200 != 0,
        );
        last_positions = details.positions;
        last_companions = details.companions;
        let context = watch.context_tick(&heartbeat, Instant::now());
        if let Some(pending) = &creation {
            if pending.generation != generation || pending.sent.elapsed() >= Duration::from_secs(15)
            {
                record("event=party_distribution_unconfirmed")?;
                creation = None;
            } else if let Some(actual) = pending.observed(&heartbeat.party, own) {
                let requested = pending.requested;
                record(&format!(
                    "event=party_distribution_result requested={requested} actual={actual} matched={}",
                    actual == requested
                ))?;
                watch.team.lock().unwrap().creation_result = Some((requested, actual));
                creation = None;
            }
        }
        if !matches!(heartbeat.party, Party::Active { .. }) {
            watch.team.lock().unwrap().creation_result = None;
        }
        let existing_distribution = match &heartbeat.party {
            Party::Active { distribution, .. } => Some(*distribution),
            _ => None,
        };
        let mut request = None;
        let mut mode = 0;
        if let Some(GameAction::Invite(invited, name)) = &context {
            if let Some(current) = existing_distribution {
                mode = current;
            } else {
                mode = watch.invite_policy.lock().unwrap().distribution;
                request = Some(Creation {
                    generation,
                    invited: *invited,
                    name: name.clone(),
                    requested: mode,
                    sent: Instant::now(),
                });
            }
        }
        invitations.reconcile(watch, &heartbeat, &mut record)?;
        watch.report(heartbeat);
        if watch.recovering.load(Ordering::Acquire) {
            trial.reconcile(&world, watch, &mut record)?;
            watch.recovering.store(false, Ordering::Release);
            record("event=panel_restored")?;
        }
        let paused = watch.paused.load(Ordering::Acquire);
        if paused != was_paused {
            record(&format!("event=panel_pause active={paused}"))?;
            was_paused = paused;
        }
        scene.publish(&world, items, watch, &mut record)?;
        record(&format!(
            "event=panel_refresh revision={} request_us={} apply_us={}",
            world.revision,
            received.duration_since(started).as_micros(),
            received.elapsed().as_micros()
        ))?;
        if watch.step_busy.load(Ordering::Acquire) && outcome.agent.capabilities & 0x0200 == 0 {
            watch.finish_step("ERR-IG-032: нет поддержки наблюдения движения.".into());
        }
        let next_seq = seq.wrapping_add(1).max(1000);
        let outgoing = if let Some(action) = &context {
            record(&format!("event=context_action action={}", action.kind()))?;
            Some(context_command(action, mode))
        } else if let Some(answer) =
            invitations.prepare(watch, next_seq, invites::clock_ms(), &mut record)?
        {
            Some(answer)
        } else {
            trial.team_tick(watch, &world, session, &mut record)?
        };
        if let Some((kind, fields)) = outgoing {
            seq = next_seq;
            let mut command = id.to_vec();
            command.extend(seq.to_le_bytes());
            command.extend(kind.to_le_bytes());
            command.extend(fields);
            // Текущие поручения панели выбирают цель, но не применяют к ней умения или предметы.
            append_target(&mut command, kind, format.targeted_actions, None, selected)?;
            let answering = kind == invites::ANSWER;
            let source = if answering {
                "party_answer"
            } else if context.is_some() {
                "context"
            } else {
                "step"
            };
            record(&format!(
                "event={source}_dispatch command={kind} seq={seq} reaction_us={}",
                received.elapsed().as_micros()
            ))?;
            if watch.cancel.load(Ordering::Acquire)
                || (answering && !invitations.still_allowed(watch, invites::clock_ms()))
                || (kind != 25 && watch.paused.load(Ordering::Acquire))
                || (kind == 25 && (!can_stop || !watch.paused.load(Ordering::Acquire)))
                || started.elapsed() >= Duration::from_secs(3)
            {
                if answering {
                    invitations.cancelled();
                    record(&format!("event=party_answer_cancelled command_id={seq}"))?;
                } else if context.is_some() {
                    watch.finish_context("Команда отменена. Проверьте состояние сессии.");
                } else {
                    watch.team.lock().unwrap().formation.clear_targets();
                    *trial = super::step::Trial::new(generation, false);
                    watch.finish_step(
                        "Команда отменена. Сверьте позицию и режим управления.".into(),
                    );
                }
            } else {
                if kind == 24 && can_stop {
                    trial.track_move(seq);
                }
                if let Some(pending) = request {
                    record(&format!(
                        "event=party_distribution_requested requested={mode}"
                    ))?;
                    creation = Some(pending);
                }
                let ack = live_state::request_with_events(
                    stream,
                    0x30,
                    0x31,
                    seq,
                    &command,
                    |ty, bytes| {
                        if accept_enabled {
                            invitations.observe(ty, bytes, watch, &mut record)?;
                        }
                        if ty == protocol::SESSION_EVENT {
                            scene.observe(bytes, session.id, own, format, &mut record)?;
                            trial.observe(bytes, session.id, own, &mut record)?;
                        } else if ty == EVENT {
                            if let Some(update) =
                                decode(bytes, true, session.id, own, format.cp_class)?
                            {
                                cache.event(update);
                            }
                        }
                        Ok(())
                    },
                )?;
                let code = super::step::check_ack(&ack, session.id, seq)?;
                record(&format!(
                    "event={source}_ack command={kind} seq={seq} code={code}"
                ))?;
                if answering {
                    invitations.acknowledge(watch, code);
                } else if code != 0 {
                    let error = format!(
                        "ERR-IG-022: команда отклонена, код {code}. {}",
                        command_hint(kind, format.targeted_actions, code)
                    );
                    if context.is_some() {
                        if matches!(context, Some(GameAction::Invite(..))) {
                            creation = None;
                        }
                        watch.finish_context(&error);
                    } else {
                        watch.team.lock().unwrap().formation.clear_targets();
                        *trial = super::step::Trial::new(generation, false);
                        watch.finish_step(error);
                    }
                } else if context.is_none() {
                    *watch.action.lock().unwrap() = if kind == 25 {
                        "Ожидание подтверждения остановки."
                    } else if kind == 24 {
                        "Ожидание серверной позиции."
                    } else {
                        "Ожидание подтверждения цели."
                    }
                    .into();
                }
            }
        }
        if first {
            record("event=panel_first_refresh")?;
            first = false;
        }
        let interval = if watch.step_busy.load(Ordering::Acquire) {
            Duration::from_millis(100)
        } else if watch.team.lock().unwrap().active() {
            Duration::from_millis(250)
        } else {
            Duration::from_secs(1)
        };
        while started.elapsed() < interval
            && !watch.refresh_party.load(Ordering::Acquire)
            && !watch.cancel.load(Ordering::Acquire)
            && !watch.step_requested.load(Ordering::Acquire)
        {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn addressed_action_never_downgrades_or_follows_a_replacement() {
        assert!(command_hint(5, true, 8).contains("ERR-GL-108"));
        assert!(command_hint(13, true, 8).contains("ERR-GL-108"));
        assert_eq!(command_hint(5, false, 8), live_state::status_hint(8));
        assert_eq!(command_hint(6, true, 8), live_state::status_hint(8));
        let target = ExpectedTarget {
            generation: 3,
            object_id: 7,
            incarnation: 2,
        };
        for kind in [5, 13] {
            let mut command = vec![42];
            assert!(append_target(&mut command, kind, false, Some(target), Some(target)).is_err());
            for other in [
                None,
                Some(ExpectedTarget {
                    generation: 4,
                    ..target
                }),
                Some(ExpectedTarget {
                    object_id: 8,
                    ..target
                }),
                Some(ExpectedTarget {
                    incarnation: 3,
                    ..target
                }),
            ] {
                assert!(append_target(&mut command, kind, true, Some(target), other).is_err());
            }
            assert_eq!(command, [42]);
            append_target(&mut command, kind, true, Some(target), Some(target)).unwrap();
            assert_eq!(command, [42, 1, 3, 0, 0, 0, 7, 0, 0, 0, 2, 0, 0, 0]);
        }
        let mut command = vec![42];
        append_target(&mut command, 13, false, None, None).unwrap();
        append_target(&mut command, 6, true, None, Some(target)).unwrap();
        assert_eq!(command, [42]);
        append_target(&mut command, 13, true, None, Some(target)).unwrap();
        assert_eq!(command, [42, 0]);
    }

    #[test]
    fn context_actions_use_the_expected_ig_envelope() {
        assert_eq!(context_command(&GameAction::Town, 0), (11, vec![0; 4]));
        assert_eq!(
            context_command(&GameAction::Invite(9, "A".into()), 0),
            (
                15,
                vec![2, 11, 0, 0, 0, 11, 0, 0x29, 65, 0, 0, 0, 0, 0, 0, 0]
            )
        );
        assert_eq!(
            context_command(&GameAction::Leave, 0),
            (15, vec![2, 3, 0, 0, 0, 3, 0, 0x2b])
        );
        assert_eq!(
            context_command(&GameAction::Expel(9, "Я".into()), 0),
            (15, vec![2, 7, 0, 0, 0, 7, 0, 0x2c, 47, 4, 0, 0])
        );
        assert_eq!(
            context_command(&GameAction::Transfer(9, "A".into()), 0),
            (15, vec![2, 9, 0, 0, 0, 9, 0, 0xd0, 4, 0, 65, 0, 0, 0])
        );
    }

    #[test]
    fn short_lived_ground_item_is_visible_even_between_snapshots() {
        let mut scene = Scene::default();
        let event = |rev: u32, kind: u16| {
            let mut data = 7u32.to_le_bytes().to_vec();
            data.extend(rev.to_le_bytes());
            data.extend(2u16.to_le_bytes());
            data.extend(kind.to_le_bytes());
            data.extend(35u32.to_le_bytes());
            data
        };
        let mut item = event(2, 4);
        item.push(3);
        item.extend([0; 6 + 12 + 28]);
        item.extend(57u32.to_le_bytes());
        item.extend(200u32.to_le_bytes());
        let mut seen = Vec::new();
        for bytes in [&item, &event(3, 8), &item] {
            scene
                .observe(bytes, 7, 9, WorldFormat::default(), &mut |line| {
                    seen.push(line.to_owned());
                    Ok(())
                })
                .unwrap();
        }
        assert!(scene.previous.is_empty());
        assert_eq!(seen.len(), 2);
        assert!(seen[0].contains("id=35 kind=3"));
        assert!(seen[0].ends_with("item_id=57 count=200"));
        assert!(seen[1].contains("panel_actor_removed"));
    }

    #[test]
    fn observations_are_session_scoped_and_do_not_advance_the_scene() {
        let mut scene = Scene {
            stamp: Some((3, 10)),
            ..Scene::default()
        };
        let mut seen = Vec::new();
        for (session, revision) in [(7u32, 10u32), (8, 10), (7, 10), (7, 15)] {
            let mut data = session.to_le_bytes().to_vec();
            data.extend(revision.to_le_bytes());
            data.extend(2u16.to_le_bytes());
            data.extend(31u16.to_le_bytes());
            data.extend(35u32.to_le_bytes());
            scene
                .observe(&data, 7, 9, WorldFormat::default(), &mut |line| {
                    seen.push(line.to_owned());
                    Ok(())
                })
                .unwrap();
        }
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[0], seen[1]);
        assert!(seen[2].ends_with("revision=15 kind=SkillCanceled object_id=35"));
        assert_eq!(scene.event_revision, 0);
        assert_eq!(scene.stamp, Some((3, 10)));
    }

    fn frame(event: bool, state: u8, revision: u32) -> Vec<u8> {
        let mut data = 7u32.to_le_bytes().to_vec();
        if !event {
            data.extend(0u32.to_le_bytes());
        }
        for field in [3, 20, revision] {
            data.extend(field.to_le_bytes());
        }
        if event {
            data.push(0);
        }
        data.push(state);
        let active = state == 2;
        data.extend(if active { 4u32 } else { 0 }.to_le_bytes());
        data.extend(1u32.to_le_bytes());
        data.push(u8::from(active));
        data.extend(if active { 2u16 } else { 0 }.to_le_bytes());
        if active {
            for id in [4u32, 9] {
                data.extend(id.to_le_bytes());
                protocol::put_string(&mut data, "Имя").unwrap();
                for n in 1u32..=8 {
                    data.extend(n.to_le_bytes());
                }
            }
        }
        if !event {
            protocol::put_string(&mut data, "").unwrap();
        }
        data
    }

    #[test]
    fn panel_negotiates_invites_and_only_answers_the_saved_sender_on_a_compatible_connection() {
        use protocol::{write_frame, HelloAck, Session};
        for (supported, trusted) in [(false, true), (true, false), (true, true)] {
            let caps = 0x3ff | CAP_PARTY | if supported { CAP_PARTY_ACTIONS } else { 0 };
            let mut hello = vec![2, 0, 1, 0, 1, 0, b'v'];
            hello.extend(caps.to_le_bytes());
            hello.extend(1u16.to_le_bytes());
            let mut input = vec![0; 24];
            write_frame(&mut input, 2, 1, &hello).unwrap();
            input.extend([0; 16]);
            if supported {
                let mut offer = vec![7, 0, 0, 0, 3, 0, 0, 0, 1, 0, 0, 0];
                protocol::put_string(&mut offer, "Leader").unwrap();
                offer.extend(0u32.to_le_bytes());
                offer.extend(invites::clock_ms().to_le_bytes());
                offer.extend(0u32.to_le_bytes());
                write_frame(&mut input, 0x5c, 0, &offer).unwrap();
            }
            let session = [1, 0, 7, 0, 0, 0, 42, 0, 0, 0, 3, 1, 0, 0, 0, 0, 0, 0, 0];
            write_frame(&mut input, 0x51, 1001, &session).unwrap();
            let mut world = 7u32.to_le_bytes().to_vec();
            world.extend([0; 8]);
            world.extend([3, 3, 0, 0, 0, 1, 0, 0, 0, 1, 9, 0, 0, 0, 1]);
            world.extend([0; 6 + 12 + 28 + 8]);
            let initial = live_state::world_snapshot(&world, 7).unwrap();
            input.extend([0; 20]);
            write_frame(&mut input, 0x53, 1002, &world).unwrap();
            input.extend([0; 20]);
            write_frame(&mut input, 0x5a, 1003, &frame(false, 0, 0)).unwrap();
            let before = input.len();
            let answer = supported && trusted;
            if answer {
                input.extend([0; 46]);
                let mut ack = 7u32.to_le_bytes().to_vec();
                ack.extend(1004u32.to_le_bytes());
                ack.extend([0; 6]);
                write_frame(&mut input, 0x31, 1004, &ack).unwrap();
            }
            let mut outcome = Outcome {
                stream: std::io::Cursor::new(input),
                agent: HelloAck {
                    version: "v".into(),
                    capabilities: caps,
                    session_count: 1,
                },
                session: Session { id: 7, pid: 42 },
                snapshot: Some(initial),
                selection: None,
            };
            let watch = Watch::default();
            if trusted {
                watch
                    .invite_policy
                    .lock()
                    .unwrap()
                    .allowed
                    .push("leader".into());
            }
            monitor(
                &mut outcome,
                WorldFormat::default(),
                1,
                &watch,
                &mut super::super::step::Trial::new(3, false),
                |line| {
                    if line == "event=panel_first_refresh" {
                        watch.stop();
                    }
                    Ok(())
                },
            )
            .unwrap();
            let bytes = outcome.stream.into_inner();
            let flags = u32::from_le_bytes(bytes[20..24].try_into().unwrap());
            assert_eq!(
                flags,
                if supported {
                    FLAG | invites::FLAG
                } else {
                    FLAG
                }
            );
            assert_eq!(watch.party_actions.load(Ordering::Acquire), supported);
            assert_eq!(watch.latest().unwrap().party, Party::InitialUnknown);
            if answer {
                let (kind, seq, body) = protocol::read_frame(&mut &bytes[before..]).unwrap();
                assert_eq!((kind, seq), (0x30, 1004));
                assert_eq!(
                    &body[8..],
                    b"\x1a\0\x03\0\0\0\x01\0\0\0\x06\0Leader\x01\0\0\0"
                );
            } else {
                assert_eq!(bytes.len(), before);
            }
        }
    }

    #[test]
    fn creation_checks_actual_loot_only_for_the_requested_group() {
        let (_, fields) = context_command(&GameAction::Invite(4, "A".into()), 3);
        assert!(fields.ends_with(&3u32.to_le_bytes()));
        let mut party = decode(&frame(false, 2, 1), false, 7, 9, false)
            .unwrap()
            .unwrap()
            .party;
        let pending = Creation {
            generation: 1,
            invited: 4,
            name: "Имя".into(),
            requested: 3,
            sent: Instant::now(),
        };
        assert_eq!(pending.observed(&Party::Solo, 9), None);
        let Party::Active {
            leader,
            distribution,
            ..
        } = &mut party
        else {
            panic!()
        };
        *leader = 9;
        *distribution = 0;
        assert_eq!(pending.observed(&party, 9), Some(0));
        assert_eq!(pending.observed(&party, 4), None);
        assert_eq!(
            Creation {
                invited: 99,
                ..pending
            }
            .observed(&party, 9),
            None
        );
    }

    #[test]
    fn guest_life_is_taken_only_from_the_visible_player_in_this_snapshot() {
        let cache = Cache(decode(&frame(false, 2, 1), false, 7, 9, false).unwrap());
        let mut actor = live_state::ActorSummary {
            id: 4,
            kind: 1,
            position: [0; 3],
            dead: true,
            attackable: false,
        };
        let observed = |actors: &[live_state::ActorSummary]| {
            let Party::Active { members, .. } = cache.observed_party(actors) else {
                panic!()
            };
            assert_eq!(members[1].dead, None);
            members[0].dead
        };
        assert_eq!(observed(&[actor]), Some(true));
        assert_eq!(observed(&[]), None);
        actor.kind = 2;
        assert_eq!(observed(&[actor]), None);
        actor.kind = 1;
        actor.dead = false;
        assert_eq!(observed(&[actor]), Some(false));
    }

    #[test]
    fn only_a_valid_initial_reply_distinguishes_unknown_from_missing_party_data() {
        let initial = frame(false, 0, 0);
        let mut with_leader = initial.clone();
        with_leader[21] = 9;
        for (data, event, expected) in [
            (initial, false, Party::InitialUnknown),
            (with_leader, false, Party::Unknown),
            (frame(false, 0, 1), false, Party::Unknown),
            (frame(true, 0, 0), true, Party::Unknown),
        ] {
            let cache = Cache(decode(&data, event, 7, 9, false).unwrap());
            assert_eq!(cache.observed_party(&[]), expected);
        }
        assert_eq!(Cache::default().observed_party(&[]), Party::Unknown);
    }

    #[test]
    fn replies_and_events_distinguish_absence_and_check_identity_and_bounds() {
        for event in [false, true] {
            for (state, expected) in [(0, Party::Unknown), (1, Party::Solo)] {
                assert_eq!(
                    decode(&frame(event, state, 1), event, 7, 9, false)
                        .unwrap()
                        .unwrap()
                        .party,
                    expected
                );
            }
            let mut data = frame(event, 2, 1);
            let Party::Active {
                leader, members, ..
            } = decode(&data, event, 7, 9, false).unwrap().unwrap().party
            else {
                panic!()
            };
            assert_eq!(leader, 4);
            assert_eq!(members[1].vitals.cp, [1, 2]);
            assert_eq!(members[1].vitals.hp, [3, 4]);
            assert_eq!(members[1].vitals.mp, [5, 6]);
            assert_eq!(members[0].class_id, Some(8));
            assert_eq!(
                decode(&data, event, 7, 10, false).unwrap().unwrap().party,
                Party::Unknown
            );
            for end in 0..data.len() {
                assert!(decode(&data[..end], event, 7, 9, false).is_err());
            }
            data.push(0);
            assert!(decode(&data, event, 7, 9, false).is_err());
        }
        let mut ack = frame(false, 1, 1);
        ack[4] = 1;
        assert!(decode(&ack, false, 7, 9, false).is_err());
        assert!(decode(&frame(true, 2, 1), true, 1, 9, false)
            .unwrap()
            .is_none());
    }

    #[test]
    fn party_mask_is_a_suffix_even_when_class_is_zero() {
        for event in [true, false] {
            let mut data = frame(event, 2, 1);
            let end = data.len() - if event { 0 } else { 2 };
            let first_end = end - (4 + 2 + "Имя".len() + 8 * 4);
            data[first_end - 4..first_end].fill(0);
            let snapshot = decode(&data, event, 7, 9, false).unwrap().unwrap();
            let Party::Active { members, .. } = snapshot.party else {
                panic!()
            };
            assert_eq!(members[0].class_id, None);
            data[end - 4..end].fill(0);
            data.insert(end, 3);
            data.insert(first_end, 7);
            let snapshot = decode(&data, event, 7, 9, true).unwrap().unwrap();
            let Party::Active { members, .. } = snapshot.party else {
                panic!()
            };
            assert_eq!(members[0].class_id, Some(0));
            assert_eq!(members[1].class_id, None);
            assert_eq!(members[1].vitals.cp, [1, 2]);
            data[first_end] = 8;
            assert!(decode(&data, event, 7, 9, true).is_err());
        }
    }

    #[test]
    fn wrap_duplicate_gap_and_generation_require_authoritative_snapshot() {
        let update = |rev| {
            decode(&frame(true, 2, rev), true, 7, 9, false)
                .unwrap()
                .unwrap()
        };
        let mut cache = Cache(Some(update(u32::MAX)));
        cache.event(update(0));
        cache.event(update(0));
        assert_eq!(cache.0.as_ref().unwrap().revision, 0);
        cache.event(update(2));
        cache.event(update(3));
        assert!(cache.0.is_none());
        cache.0 = Some(update(3));
        cache.event(Snapshot {
            generation: 4,
            ..update(4)
        });
        assert!(cache.0.is_none());
    }
}
