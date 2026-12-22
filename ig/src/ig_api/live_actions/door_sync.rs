//! TASK-EID-0016. Ревизия дверей отделена от подтверждения движения.
//! До первой точки принятия решения события заменяются полным снимком.
use super::super::protocol::{take, take_string, DOOR_EVENT, INVALID_FRAME};
use super::{request_with_events, ActionRun, Evidence};
use crate::doors::State;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::time::{Duration, Instant};

const QUERY_DOORS: u16 = 0x0056;
const DOORS_ACK: u16 = 0x0057;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    id: u32,
    state: State,
}

fn number(bytes: &mut &[u8]) -> Result<u32, String> {
    Ok(u32::from_le_bytes(take(bytes)?))
}

fn entry(bytes: &mut &[u8]) -> Result<(u32, Entry), String> {
    let object = number(bytes)?;
    let id = number(bytes)?;
    let state = match take::<1>(bytes)? {
        [0] => State::Unknown,
        [1] => State::Open,
        [2] => State::Closed,
        _ => return Err(INVALID_FRAME.into()),
    };
    Ok((object, Entry { id, state }))
}

#[derive(Default)]
pub(super) struct DoorSync {
    revision: Option<u32>,
    pub(super) doors_revision: Option<u32>,
    world_doors_revision: Option<u32>,
    last_world: Option<u32>,
    world_advances: u64,
    stable_advances: u64,
    mismatches: u64,
    event_gaps: u64,
    removals: u64,
    snapshots: u64,
    background_snapshots: u64,
    last_event: Option<(u32, bool)>,
    objects: BTreeMap<u32, Entry>,
    published: BTreeMap<u32, State>,
    dirty: bool,
    resync: bool,

    last_snapshot: Option<Instant>,
    crossing: bool,
}

impl DoorSync {
    pub(super) fn new(doors_revision: Option<u32>) -> Self {
        Self {
            doors_revision,
            world_doors_revision: doors_revision,
            ..Self::default()
        }
    }

    pub(super) fn observe_world(&mut self, world: u32, revision: Option<u32>) {
        if self.last_world.is_some_and(|previous| world > previous) {
            self.world_advances += 1;
            if revision.is_some() && self.world_doors_revision == revision {
                self.stable_advances += 1;
            }
        }
        self.last_world = Some(world);
        self.world_doors_revision = revision;
        // Снимок мира выявляет потерю даже последнего события, но не содержит самих дверей.
        if self.doors_revision != revision {
            self.mismatches += 1;
            self.resync = true;
        }
    }

    pub(super) fn summary(&self, session: u32, generation: u32) -> String {
        format!(
            "event=door_sync_stats session_id={session} generation={generation} world_revision={:?} world_doors_revision={:?} applied_doors_revision={:?} world_advances={} stable_advances={} mismatches={} event_gaps={} removals={} snapshots={} background_snapshots={} pending_resync={}",
            self.last_world, self.world_doors_revision, self.doors_revision,
            self.world_advances, self.stable_advances, self.mismatches, self.event_gaps,
            self.removals, self.snapshots, self.background_snapshots, self.resync
        )
    }

    fn due(&self, world: u32) -> bool {
        self.resync
            || self.crossing
            || self.revision.is_none_or(|rev| {
                self.doors_revision.is_none()
                    && rev < world
                    && self
                        .last_snapshot
                        .is_none_or(|time| time.elapsed() >= Duration::from_secs(2))
            })
    }

    fn event(&mut self, mut bytes: &[u8], session: u32, generation: u32) -> Result<(), String> {
        if number(&mut bytes)? != session {
            return Ok(());
        }
        let epoch = number(&mut bytes)?;
        let revision = number(&mut bytes)?;
        let (object, value) = entry(&mut bytes)?;
        let update = if self.doors_revision.is_some() {
            let present = match take::<1>(&mut bytes)? {
                [0] => false,
                [1] => true,
                _ => return Err(INVALID_FRAME.into()),
            };
            Some((number(&mut bytes)?, present))
        } else {
            None
        };
        if !bytes.is_empty() {
            return Err(INVALID_FRAME.into());
        }
        if epoch != generation {
            self.resync = true;
            return Ok(());
        }
        let Some(previous) = self.revision else {
            return Ok(());
        };
        if let (Some(last), Some((next, present))) = (self.doors_revision, update) {
            self.last_event = update;
            match next.wrapping_sub(last) {
                0 => return Ok(()),
                1 if object != 0 && (!present || value.id != 0) => {
                    self.doors_revision = Some(next);
                }
                delta => {
                    if delta > 1 {
                        self.event_gaps += 1;
                    }
                    self.resync = true;
                    return Ok(());
                }
            }
            if present {
                self.objects.insert(object, value);
            } else {
                let removed = self.objects.remove(&object);
                self.removals += u64::from(removed.is_some());
                self.resync |= removed.is_none() || self.objects.is_empty();
            }
        } else {
            if revision <= previous {
                return Ok(());
            }
            self.resync |= revision - previous > 1 || object == 0 || value.id == 0;
            self.objects.insert(object, value);
        }
        self.revision = Some(revision);
        self.dirty = true;
        Ok(())
    }

    fn snapshot(
        &mut self,
        mut bytes: &[u8],
        session: u32,
        generation: u32,
        minimum: u32,
    ) -> Result<(), String> {
        if number(&mut bytes)? != session {
            return Err(INVALID_FRAME.into());
        }
        let status = number(&mut bytes)?;
        if status != 0 {
            return Err(format!(
                "ERR-IG-022: снимок дверей недоступен, status={status}"
            ));
        }
        let epoch = number(&mut bytes)?;
        let revision = number(&mut bytes)?;
        if epoch != generation
            || revision < minimum
            || self.revision.is_some_and(|last| last > revision)
        {
            return Err(
                "ERR-IG-022: поколение или ревизия снимка дверей не соответствует миру".into(),
            );
        }
        let count = u16::from_le_bytes(take(&mut bytes)?);
        let mut objects = BTreeMap::new();
        for _ in 0..count {
            let (object, value) = entry(&mut bytes)?;
            if object == 0 || value.id == 0 || objects.insert(object, value).is_some() {
                return Err(INVALID_FRAME.into());
            }
        }
        take_string(&mut bytes)?;
        let counter = self
            .doors_revision
            .map(|_| number(&mut bytes))
            .transpose()?;
        if !bytes.is_empty() {
            return Err(INVALID_FRAME.into());
        }
        self.snapshots += 1;
        self.doors_revision = counter;
        self.dirty |= self.objects != objects;
        self.objects = objects;
        self.revision = Some(revision);
        self.last_snapshot = Some(Instant::now());
        self.crossing = false;
        self.resync = false;
        Ok(())
    }

    fn changes(&mut self) -> Vec<(u32, State)> {
        if !self.dirty {
            return Vec::new();
        }
        let mut current = BTreeMap::new();
        for value in self.objects.values() {
            // При нескольких объектах одной геометрии закрытая створка имеет приоритет.
            let state = current.entry(value.id).or_insert(value.state);
            if value.state == State::Closed || *state == State::Open {
                *state = value.state;
            }
        }
        let mut updates = Vec::new();
        for id in self.published.keys() {
            if !current.contains_key(id) {
                updates.push((*id, State::Unknown));
            }
        }
        for (&id, &state) in &current {
            if self.published.get(&id) != Some(&state) {
                updates.push((id, state));
            }
        }
        self.published = current;
        self.dirty = false;
        updates
    }
}

impl ActionRun {
    pub(super) fn receive(
        &mut self,
        kind: u16,
        bytes: &[u8],
        evidence: &mut Evidence,
    ) -> Result<(), String> {
        if kind == DOOR_EVENT {
            if let Some(api) = &mut self.door_api {
                api.event(bytes, self.session_id, self.generation)?;
            }
            return Ok(());
        }
        {
            let mut fields = bytes;
            if number(&mut fields)? == self.session_id {
                let _revision = number(&mut fields)?;
                if u16::from_le_bytes(take(&mut fields)?) == 3 && number(&mut fields)? == 7 {
                    take_string(&mut fields)?;
                    if !fields.is_empty() {
                        return Err(INVALID_FRAME.into());
                    }
                    match evidence {
                        Evidence::Chat { .. } => {
                            return Err(
                                "ERR-IG-023: BUSY, исход сообщения неизвестен, повтор запрещён"
                                    .into(),
                            )
                        }
                        Evidence::Movement(motion) => {
                            motion.actual = None;
                            motion.destination = None;
                            if let Some(client) = &mut motion.client {
                                client.report = None;
                                client.progress_anchor = None;
                            }
                        }
                        // Утерянное одноразовое событие не восстанавливается снимком.
                        _ => *evidence = Evidence::Idle,
                    }
                    if let Some(api) = &mut self.door_api {
                        api.resync = true;
                    }
                    self.world_lost = true;
                    return Ok(());
                }
            }
        }
        self.observe(bytes, evidence)
    }

    pub(super) fn check_crossing(
        &mut self,
        from: crate::world::Position,
        to: crate::world::Position,
    ) {
        if let (Some(api), Some(nav)) = (&mut self.door_api, &self.navigator) {
            api.crossing |= nav.crosses_door(from, to);
        }
    }

    pub(super) fn sync_doors(
        &mut self,
        stream: &mut (impl Read + Write),
        evidence: &mut Evidence,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<bool, String> {
        let Some(api) = &mut self.door_api else {
            return Ok(false);
        };
        if api.dirty || api.last_event.is_some() {
            let last = api.last_event.take();
            record(&format!(
                "event=door_event session_id={} generation={} revision={} doors_revision={:?} present={:?} applied_doors_revision={:?}",
                self.session_id, self.generation, api.revision.unwrap(),
                last.map(|event|event.0), last.map(|event|event.1), api.doors_revision
            ))?;
        }
        let world_counter = api.world_doors_revision;
        let expired = self
            .navigator
            .as_ref()
            .is_some_and(|nav| nav.needs_door_confirmation());
        if expired || api.due(self.oldest_revision) {
            let reason = if api.crossing {
                "crossing"
            } else if expired {
                "expiry"
            } else if self.world_lost {
                "busy"
            } else if api.revision.is_none() {
                "initial"
            } else if api.resync {
                "gap"
            } else {
                "world_advanced"
            };
            let seq = self.next_seq()?;
            let session = self.session_id;
            let response = request_with_events(
                stream,
                QUERY_DOORS,
                DOORS_ACK,
                seq,
                &session.to_le_bytes(),
                |kind, event| self.receive(kind, event, evidence),
            )?;
            let api = self.door_api.as_mut().unwrap();
            api.snapshot(&response, session, self.generation, self.oldest_revision)?;
            api.background_snapshots += u64::from(reason == "world_advanced");
            record(&format!(
                "event=door_snapshot seq={seq} session_id={session} generation={} revision={} count={} reason={reason} doors_revision={:?} world_doors_revision={world_counter:?}",
                self.generation, api.revision.unwrap(), api.objects.len(), api.doors_revision
            ))?;
            if self.world_lost {
                // Снимок восстанавливает двери, но не потерянное подтверждение команды.
                return Err(
                    "ERR-IG-023: BUSY во время сверки дверей, повторная команда запрещена".into(),
                );
            }
        }
        self.check_teleport()?;
        let changes = self.door_api.as_mut().unwrap().changes();
        if let (Some(_), Some(position), Some(nav)) =
            (&self.city, self.route_position, &self.navigator)
        {
            for &(id, state) in &changes {
                if let Some(point) = nav.door_center(id) {
                    let delta =
                        std::array::from_fn::<_, 3, _>(|i| point[i].saturating_sub(position[i]));
                    let present = self.door_api.as_ref().unwrap().published.contains_key(&id);
                    record(&format!("event=city_door_aoi id={id} state={state:?} present={present} position={position:?} delta={delta:?}"))?;
                }
            }
        }
        self.navigator
            .as_mut()
            .unwrap()
            .apply_door_updates(changes, record)
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::protocol::{read_frame, write_frame, SESSION_EVENT};
    use super::super::tests::flat_navigation;
    use super::*;

    fn words(values: &[u32]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }

    fn snapshot(revision: u32, entries: &[(u32, u32, u8)]) -> Vec<u8> {
        let mut bytes = words(&[1, 0, 1, revision]);
        bytes.extend((entries.len() as u16).to_le_bytes());
        for &(object, id, state) in entries {
            bytes.extend(words(&[object, id]));
            bytes.push(state);
        }
        bytes.extend([0, 0]);
        bytes
    }

    #[test]
    fn legacy_and_repeated_world_snapshots_do_not_prove_stable_doors() {
        for revision in [None, Some(7)] {
            let mut api = DoorSync::new(revision);
            for world in [10, 10, 11] {
                api.observe_world(world, revision);
            }
            assert_eq!(api.world_advances, 1);
            assert_eq!(api.stable_advances, u64::from(revision.is_some()));
        }
    }

    #[test]
    fn separate_counter_handles_motion_wrap_loss_and_confirmed_removal() {
        let mut api = DoorSync::new(Some(0));
        let full = |rev| [snapshot(4, &[(10, 11, 2)]), words(&[rev])].concat();
        let event =
            |rev, present| [words(&[1, 1, 100, 10, 12]), vec![1, present], words(&[rev])].concat();
        api.snapshot(&full(u32::MAX), 1, 1, 4).unwrap();
        api.changes();
        api.last_snapshot = Some(Instant::now() - Duration::from_secs(3));
        api.observe_world(98, Some(u32::MAX));
        assert!(!api.due(98));
        api.event(&event(0, 1), 1, 1).unwrap();
        assert_eq!(api.changes(), [(11, State::Unknown), (12, State::Open)]);
        api.event(&event(0, 0), 1, 1).unwrap();
        assert!(!api.due(100));
        assert!(api.event(&event(1, 2), 1, 1).is_err());
        assert!(api.event(&event(1, 0)[..25], 1, 1).is_err());
        api.event(&event(2, 0), 1, 1).unwrap();
        assert!(api.due(100));
        assert_eq!(api.objects.len(), 1);
        let current = [snapshot(100, &[(10, 12, 1)]), words(&[2])].concat();
        api.snapshot(&current, 1, 1, 100).unwrap();
        api.observe_world(101, Some(3));
        assert!(api.due(101));
        assert_eq!(api.doors_revision, Some(2));
        api.snapshot(&current, 1, 1, 100).unwrap();
        api.event(&event(3, 0), 1, 1).unwrap();
        assert!(api.due(100));
        assert!(api.snapshot(&words(&[1, 7]), 1, 1, 100).is_err());
        assert!(api.snapshot(&snapshot(101, &[]), 1, 1, 100).is_err());
        assert!(api.due(101));
        let empty = [snapshot(101, &[]), words(&[3])].concat();
        api.snapshot(&empty, 1, 1, 100).unwrap();
        assert!(!api.due(101));
        assert_eq!(api.changes(), [(12, State::Unknown)]);
        let stats = api.summary(1, 1);
        assert!(stats.contains("mismatches=1 event_gaps=1 removals=1 snapshots=4"));
        assert!(stats.contains("pending_resync=false"));
        assert!(DoorSync::default().snapshot(&empty, 1, 1, 100).is_err());
    }

    #[test]
    fn snapshot_is_atomic_and_removes_missing_objects() {
        let mut api = DoorSync::default();
        let initial = snapshot(4, &[(10, 11, 1), (20, 11, 2), (30, 12, 0)]);
        api.snapshot(&initial, 1, 1, 4).unwrap();
        assert_eq!(api.changes(), [(11, State::Closed), (12, State::Unknown)]);
        for invalid in [
            snapshot(3, &[]),
            snapshot(5, &[(10, 11, 3)]),
            snapshot(5, &[(10, 11, 2), (10, 12, 1)]),
            initial[..initial.len() - 1].to_vec(),
            [initial.clone(), vec![0]].concat(),
            words(&[1, 7]),
        ] {
            assert!(api.snapshot(&invalid, 1, 1, 1).is_err());
        }
        assert!(api.snapshot(&initial, 2, 1, 1).is_err());
        assert!(api.snapshot(&initial, 1, 2, 1).is_err());
        assert!(api.snapshot(&initial, 1, 1, 5).is_err());
        assert_eq!(api.objects.len(), 3);
        assert!(api.changes().is_empty());
        api.snapshot(&snapshot(5, &[(10, 11, 1)]), 1, 1, 5).unwrap();
        assert_eq!(api.changes(), [(12, State::Unknown), (11, State::Open)]);
    }

    #[test]
    fn only_new_events_of_this_world_apply() {
        let mut api = DoorSync::default();
        api.snapshot(&snapshot(4, &[(10, 11, 2)]), 1, 1, 1).unwrap();
        api.changes();
        assert!(!api.due(5));
        api.crossing = true;
        assert!(api.due(4));
        api.crossing = false;
        api.last_snapshot = Some(Instant::now() - Duration::from_secs(3));
        assert!(api.due(5));
        for (session, generation, revision) in [(2, 1, 5), (1, 1, 3), (1, 1, 4), (1, 2, 5)] {
            api.event(
                &[words(&[session, generation, revision, 10, 12]), vec![1]].concat(),
                1,
                1,
            )
            .unwrap();
            assert!(api.changes().is_empty());
        }
        assert!(api.resync);
        api.snapshot(&snapshot(4, &[(10, 11, 2)]), 1, 1, 1).unwrap();
        api.event(&[words(&[1, 1, 5, 10, 12]), vec![1]].concat(), 1, 1)
            .unwrap();
        assert_eq!(api.changes(), [(11, State::Unknown), (12, State::Open)]);
        assert!(!api.resync);
    }

    #[derive(Default)]
    struct Wire {
        input: std::io::Cursor<Vec<u8>>,
        sent: Vec<u8>,
    }

    impl Read for Wire {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.input.read(buf)
        }
    }

    impl Write for Wire {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.sent.write(buf)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn busy_reloads_world_and_optional_doors_without_replaying_action() {
        for doors in [false, true] {
            let mut run = flat_navigation();
            run.door_api = doors.then(DoorSync::default);
            let mut wire = Wire::default();
            let mut evidence = Evidence::Selection {
                target: 2,
                before: 1,
                approach: Some(2),
                dialog: Some(3),
                linked: None,
            };
            let busy = [words(&[1, 5]), vec![3, 0], words(&[7]), vec![0, 0]].concat();
            run.receive(SESSION_EVENT, &busy, &mut evidence).unwrap();
            assert!(matches!(evidence, Evidence::Idle));
            let world = [
                words(&[1, 0, 0]),
                vec![3],
                words(&[1, 6]),
                vec![1],
                words(&[1]),
                vec![1],
                vec![0; 6],
                words(&[152, 152, 0]),
                vec![0; 28],
                words(&[2, 0]),
            ]
            .concat();
            write_frame(wire.input.get_mut(), 0x53, 6, &world).unwrap();
            if doors {
                write_frame(wire.input.get_mut(), DOORS_ACK, 7, &snapshot(6, &[])).unwrap();
            }
            assert_eq!(run.snapshot(&mut wire, &mut evidence).unwrap().target_id, 2);
            assert!(!run.world_lost);
            assert_eq!(run.steering.world_resyncs, 1);
            let mut sent = wire.sent.as_slice();
            assert_eq!(read_frame(&mut sent).unwrap().0, 0x52);
            if doors {
                assert_eq!(read_frame(&mut sent).unwrap().0, QUERY_DOORS);
            }
            assert!(sent.is_empty());
        }
    }

    #[test]
    fn door_closing_before_action_prevents_proximity_credit() {
        let root =
            crate::run_log::create_run_directory(&std::env::temp_dir(), "dialog-door").unwrap();
        let mut run = flat_navigation();
        let mut record = |_: &str| Ok(());
        run.door_api = Some(Default::default());
        let mut doors = crate::doors::Doors::load(&root, &root, 1, 42, &mut record).unwrap();
        let from = [-83880, 153656, -3168];
        let to = [-83880, 153540, -3168];
        run.snapshot_position = from;
        let id = doors.crossing(from, to, false).unwrap();
        doors.apply([(id, State::Open)], &mut record).unwrap();
        run.navigator.as_mut().unwrap().bind_doors(doors);
        let mut world = words(&[1, 0, 0]);
        world.push(3);
        world.extend(words(&[1, 6]));
        world.push(1);
        for (actor, kind, position) in [(1, 1, from), (2, 2, to)] {
            world.extend(words(&[actor]));
            world.push(kind);
            world.extend([0; 6]);
            world.extend(position.into_iter().flat_map(i32::to_le_bytes));
            world.extend([0; 28]);
            if actor == 1 {
                world.extend(words(&[2]));
                world.extend(1u16.to_le_bytes());
            }
        }
        world.extend([0; 2]);
        let mut wire = Wire::default();
        write_frame(wire.input.get_mut(), 0x53, 6, &world).unwrap();
        write_frame(
            wire.input.get_mut(),
            DOORS_ACK,
            7,
            &snapshot(6, &[(10, id, 2)]),
        )
        .unwrap();
        let error = run
            .try_dialog(&mut wire, 2, 150, None, &mut record)
            .unwrap_err();
        assert!(error.starts_with("ERR-IG-035:"), "{error}");
        let mut sent = wire.sent.as_slice();
        assert_eq!(read_frame(&mut sent).unwrap().0, 0x52);
        assert_eq!(read_frame(&mut sent).unwrap().0, QUERY_DOORS);
        assert!(sent.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn closed_before_routing_and_open_during_command_then_gap_and_busy() {
        let root =
            crate::run_log::create_run_directory(&std::env::temp_dir(), "doors-api").unwrap();
        let mut run = flat_navigation();
        let mut record = |_: &str| Ok(());
        run.door_api = Some(Default::default());
        let nav = run.navigator.as_mut().unwrap();
        nav.bind_doors(crate::doors::Doors::load(&root, &root, 1, 42, &mut record).unwrap());
        let a = [-83880, 153656, -3168];
        let b = [-83880, 153540, -3168];
        let id = nav.doors().crossing(a, b, false).unwrap();
        let mut wire = Wire::default();
        let frames = wire.input.get_mut();
        write_frame(frames, DOORS_ACK, 6, &snapshot(1, &[(10, id, 2)])).unwrap();
        write_frame(
            frames,
            DOOR_EVENT,
            7,
            &[words(&[1, 1, 2, 10, id]), vec![1]].concat(),
        )
        .unwrap();
        write_frame(frames, 0x31, 7, &[words(&[1, 7, 0]), vec![0, 0]].concat()).unwrap();
        write_frame(frames, DOORS_ACK, 8, &snapshot(4, &[(10, id, 2)])).unwrap();
        write_frame(frames, DOORS_ACK, 9, &snapshot(5, &[])).unwrap();
        let mut evidence = Evidence::Idle;
        assert!(run
            .sync_doors(&mut wire, &mut evidence, &mut record)
            .unwrap());
        assert_eq!(
            run.navigator.as_ref().unwrap().doors().crossing(a, b, true),
            Some(id)
        );
        run.command(&mut wire, 6, &42u32.to_le_bytes(), &mut evidence)
            .unwrap();
        assert!(run
            .refresh_doors(&mut wire, &mut evidence, [152, 152, 0], &mut record)
            .unwrap());
        assert_eq!(
            run.navigator.as_ref().unwrap().doors().crossing(a, b, true),
            None
        );
        run.receive(
            DOOR_EVENT,
            &[words(&[1, 1, 4, 10, id]), vec![1]].concat(),
            &mut evidence,
        )
        .unwrap();
        assert!(run
            .sync_doors(&mut wire, &mut evidence, &mut record)
            .unwrap());
        run.receive(
            SESSION_EVENT,
            &[words(&[1, 5]), vec![3, 0], words(&[7]), vec![0, 0]].concat(),
            &mut evidence,
        )
        .unwrap();
        assert!(run
            .sync_doors(&mut wire, &mut evidence, &mut record)
            .unwrap_err()
            .contains("BUSY"));
        let mut sent = wire.sent.as_slice();
        for seq in 6..=9 {
            let frame = read_frame(&mut sent).unwrap();
            if seq == 7 {
                assert_eq!(frame.0, 0x30);
            } else {
                assert_eq!(frame, (QUERY_DOORS, seq, words(&[1])));
            }
        }
        assert!(sent.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }
}
