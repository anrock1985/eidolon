//! TASK-EID-0016. Ревизия дверей отделена от подтверждения движения.
//! До первой точки принятия решения события заменяются полным снимком.
use super::super::protocol::{take, take_string, DOOR_EVENT, INVALID_FRAME};
use super::{request_with_events, ActionRun, Evidence};
use crate::doors::State;
use std::collections::BTreeMap;
use std::io::{Read, Write};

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
    objects: BTreeMap<u32, Entry>,
    published: BTreeMap<u32, State>,
    dirty: bool,
    resync: bool,
    pub(super) lost: bool,
}

impl DoorSync {
    fn event(&mut self, mut bytes: &[u8], session: u32, generation: u32) -> Result<(), String> {
        if number(&mut bytes)? != session {
            return Ok(());
        }
        let epoch = number(&mut bytes)?;
        let revision = number(&mut bytes)?;
        let (object, value) = entry(&mut bytes)?;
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
        if revision <= previous {
            return Ok(());
        }
        // Ревизии общие для всего мира. Разрыв возможен и при фильтрации.
        self.resync |= revision - previous > 1 || object == 0 || value.id == 0;
        self.objects.insert(object, value);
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
        if !bytes.is_empty() {
            return Err(INVALID_FRAME.into());
        }
        self.dirty |= self.objects != objects;
        self.objects = objects;
        self.revision = Some(revision);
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
        if let Some(api) = &mut self.door_api {
            let mut fields = bytes;
            if number(&mut fields)? == self.session_id {
                let _revision = number(&mut fields)?;
                if u16::from_le_bytes(take(&mut fields)?) == 3 && number(&mut fields)? == 7 {
                    take_string(&mut fields)?;
                    if !fields.is_empty() {
                        return Err(INVALID_FRAME.into());
                    }
                    api.resync = true;
                    api.lost = true;
                    return Ok(());
                }
            }
        }
        self.observe(bytes, evidence)
    }

    pub(super) fn sync_doors(
        &mut self,
        stream: &mut (impl Read + Write),
        evidence: &mut Evidence,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<bool, String> {
        let Some(api) = &self.door_api else {
            return Ok(false);
        };
        // Обновление мира без DoorEvent может означать удаление объекта.
        // Не опрашиваем сервис на каждой клетке и каждом тике движения.
        if api.dirty {
            record(&format!(
                "event=door_event session_id={} generation={} revision={}",
                self.session_id,
                self.generation,
                api.revision.unwrap()
            ))?;
        }
        if api.resync || api.revision.is_none_or(|rev| rev < self.oldest_revision) {
            let reason = if api.lost {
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
            record(&format!("event=door_snapshot seq={seq} session_id={session} generation={} revision={} count={} reason={reason}",self.generation,api.revision.unwrap(),api.objects.len()))?;
            if api.lost {
                // Снимок восстанавливает двери, но не потерянное подтверждение команды.
                return Err("ERR-IG-023: после BUSY двери сверены, полнота событий сценария не подтверждена".into());
            }
        }
        let changes = self.door_api.as_mut().unwrap().changes();
        self.navigator
            .as_mut()
            .unwrap()
            .doors
            .apply(changes, record)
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
    fn closed_before_routing_and_open_during_command_then_gap_and_busy() {
        let root =
            crate::run_log::create_run_directory(&std::env::temp_dir(), "doors-api").unwrap();
        let mut run = flat_navigation();
        let mut record = |_: &str| Ok(());
        run.door_api = Some(Default::default());
        let nav = run.navigator.as_mut().unwrap();
        nav.doors = crate::doors::Doors::load(&root, &root, 1, 42, &mut record).unwrap();
        let a = [-83880, 153656, -3168];
        let b = [-83880, 153540, -3168];
        let id = nav.doors.crossing(a, b, false).unwrap();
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
            run.navigator.as_ref().unwrap().doors.crossing(a, b, true),
            Some(id)
        );
        run.command(&mut wire, 6, &42u32.to_le_bytes(), &mut evidence)
            .unwrap();
        assert!(run
            .refresh_doors(&mut wire, &mut evidence, [152, 152, 0], &mut record)
            .unwrap());
        assert_eq!(
            run.navigator.as_ref().unwrap().doors.crossing(a, b, true),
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
