//! Одно входящее предложение на соединение. Вступление подтверждает только состав группы.
use super::{
    number, protocol::put_string, take, take_string, Heartbeat, Party, Watch, INVALID_FRAME,
};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

pub(super) const FLAG: u32 = 0x0040;
pub(super) const ANSWER: u16 = 26;
pub(super) const WAITING: &str = "Ответ на приглашение передан. Сверяем состав.";
const INVITE: u16 = 0x005C;
const CLOSED: u16 = 0x005D;
const RESULT: u16 = 0x005E;

// observed_tick_ms отсчитывается от старта Windows, а не от эпохи Unix.
#[cfg(windows)]
pub(super) fn clock_ms() -> u64 {
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
}

#[cfg(not(windows))]
pub(super) fn clock_ms() -> u64 {
    // У синтетического потока панели своя фиксированная шкала. Вне Windows живых сессий нет.
    if cfg!(test) {
        1000
    } else {
        0
    }
}

struct Offer {
    id: u32,
    name: String,
    tick: u64,
}

impl Offer {
    fn fresh(&self, now_ms: u64) -> bool {
        self.tick != 0 && now_ms.checked_sub(self.tick).is_some_and(|age| age < 3000)
    }

    fn permitted(&self, watch: &Watch) -> bool {
        !self.name.is_empty()
            && watch.can_act()
            && watch.invite_policy.lock().unwrap().permits(&self.name)
    }
}

struct Sent {
    offer: Offer,
    command: u32,
    at: Instant,
}

pub(super) struct Invitations {
    session: u32,
    generation: u32,
    highest: u32,
    pending: Option<Offer>,
    // Результат передачи может прийти уже после сверки состава или отказа в CommandAck.
    awaiting_result: Option<(u32, u32)>,
    sent: Option<Sent>,
}

impl Invitations {
    pub(super) fn new(session: u32, generation: u32) -> Self {
        Self {
            session,
            generation,
            highest: 0,
            pending: None,
            awaiting_result: None,
            sent: None,
        }
    }

    pub(super) fn observe(
        &mut self,
        kind: u16,
        mut bytes: &[u8],
        watch: &Watch,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        if !matches!(kind, INVITE | CLOSED | RESULT) || number(&mut bytes)? != self.session {
            return Ok(());
        }
        let generation = number(&mut bytes)?;
        if generation != self.generation {
            return Ok(());
        }
        let command = if kind == RESULT {
            number(&mut bytes)?
        } else {
            0
        };
        let id = number(&mut bytes)?;
        if id == 0 {
            return Err(INVALID_FRAME.into());
        }
        match kind {
            INVITE => {
                let name = take_string(&mut bytes)?;
                let distribution = number(&mut bytes)?;
                let tick = u64::from_le_bytes(take(&mut bytes)?);
                let replaces = number(&mut bytes)?;
                if !bytes.is_empty() || replaces >= id {
                    return Err(INVALID_FRAME.into());
                }
                if id <= self.highest {
                    return Ok(());
                }
                self.highest = id;
                let offer = Offer {
                    id,
                    name: name.into(),
                    tick,
                };
                // Даже запрещённый отправитель отменяет разрешение на предыдущее предложение.
                let allowed = offer.permitted(watch);
                self.pending = allowed.then_some(offer);
                if allowed {
                    watch.refresh_party.store(true, Ordering::Release);
                }
                record(&format!(
                    "event=party_offer generation={generation} offer={id} replaces={replaces} \
                     distribution={distribution} tick_ms={tick} allowed={allowed}"
                ))
            }
            CLOSED => {
                let [reason] = take(&mut bytes)?;
                if !bytes.is_empty() || reason > 7 {
                    return Err(INVALID_FRAME.into());
                }
                self.highest = self.highest.max(id);
                if self.pending.as_ref().is_some_and(|offer| offer.id <= id) {
                    self.pending = None;
                }
                record(&format!(
                    "event=party_offer_closed generation={generation} offer={id} reason={reason}"
                ))
            }
            _ => {
                let [transmitted, reason] = take(&mut bytes)?;
                if !bytes.is_empty() || !matches!((transmitted, reason), (1, 0) | (0, 1..=8)) {
                    return Err(INVALID_FRAME.into());
                }
                let matched = self.awaiting_result == Some((command, id));
                if matched {
                    self.awaiting_result = None;
                }
                if matched && transmitted == 0 {
                    self.sent = None;
                    watch.refresh_party.store(true, Ordering::Release);
                }
                record(&format!(
                    "event=party_answer_result generation={generation} command_id={command} \
                     offer={id} transmitted={transmitted} reason={reason} matched={matched}"
                ))
            }
        }
    }

    pub(super) fn reconcile(
        &mut self,
        watch: &Watch,
        current: &Heartbeat,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        if current.generation != self.generation || current.session != self.session {
            *self = Self::new(current.session, current.generation);
            Self::finish(watch, "Сессия изменилась. Вступление не подтверждено.");
            return Ok(());
        }
        let Some(sent) = &self.sent else {
            return Ok(());
        };
        let outcome = if let Party::Active { members, .. } = &current.party {
            if members
                .iter()
                .any(|m| m.id != current.own && m.name.eq_ignore_ascii_case(&sent.offer.name))
            {
                "joined"
            } else {
                "other_party"
            }
        } else if current.at.saturating_duration_since(sent.at) >= Duration::from_secs(15) {
            "unconfirmed"
        } else {
            return Ok(());
        };
        record(&format!(
            "event=party_answer_roster command_id={} offer={} outcome={outcome}",
            sent.command, sent.offer.id
        ))?;
        Self::finish(
            watch,
            match outcome {
                "joined" => "Состав группы с пригласившим подтверждён.",
                "other_party" => "Персонаж в группе. Пригласивший в составе не подтверждён.",
                _ => "ERR-IG-025: вступление не подтверждено за 15 с. Повтора нет.",
            },
        );
        self.sent = None;
        Ok(())
    }

    fn finish(watch: &Watch, message: &str) {
        let mut action = watch.action.lock().unwrap();
        if *action == WAITING {
            *action = message.into();
        }
    }

    pub(super) fn prepare(
        &mut self,
        watch: &Watch,
        command: u32,
        now_ms: u64,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Option<(u16, Vec<u8>)>, String> {
        let Some(offer) = self.pending.take() else {
            return Ok(None);
        };
        let fresh = offer.fresh(now_ms);
        let ready = watch.latest().is_some_and(|h| {
            h.session == self.session
                && h.generation == self.generation
                && !h.dead
                && h.at.elapsed() < Duration::from_secs(3)
                && matches!(h.party, Party::InitialUnknown | Party::Solo)
        });
        if !fresh || !ready || !offer.permitted(watch) || watch.context_busy() {
            record(&format!(
                "event=party_answer_skipped offer={} fresh={fresh} ready={ready}",
                offer.id
            ))?;
            return Ok(None);
        }
        let mut fields = self.generation.to_le_bytes().to_vec();
        fields.extend(offer.id.to_le_bytes());
        put_string(&mut fields, &offer.name)?;
        fields.extend(1u32.to_le_bytes());
        record(&format!(
            "event=party_answer_requested generation={} offer={} command_id={command}",
            self.generation, offer.id
        ))?;
        self.awaiting_result = Some((command, offer.id));
        self.sent = Some(Sent {
            offer,
            command,
            at: Instant::now(),
        });
        Ok(Some((ANSWER, fields)))
    }

    pub(super) fn still_allowed(&self, watch: &Watch, now_ms: u64) -> bool {
        self.sent.as_ref().is_some_and(|sent| {
            sent.offer.permitted(watch) && !watch.context_busy() && sent.offer.fresh(now_ms)
        })
    }

    pub(super) fn cancelled(&mut self) {
        self.awaiting_result = None;
        self.sent = None;
    }

    pub(super) fn acknowledge(&mut self, watch: &Watch, code: u32) {
        watch.refresh_party.store(true, Ordering::Release);
        *watch.action.lock().unwrap() = if code == 0 && self.sent.is_some() {
            WAITING.into()
        } else {
            self.sent = None;
            format!("ERR-IG-022: передача ответа не подтверждена (код IG {code}). Проверьте приглашение. Повтора нет.")
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ig_api::{live_state::request_with_events, protocol::write_frame};
    use crate::sessions::{Member, Vitals};
    use std::io::Cursor;

    fn setup() -> (Watch, Invitations) {
        let watch = Watch::default();
        watch.invite_policy.lock().unwrap().allowed = vec!["Leader".into()];
        watch.report(Heartbeat {
            at: Instant::now(),
            session: 7,
            generation: 3,
            own: 22,
            pid: 1,
            dead: false,
            vitals: Vitals::default(),
            class_id: None,
            party: Party::InitialUnknown,
        });
        (watch, Invitations::new(7, 3))
    }

    fn offer(id: u32, name: &str) -> Vec<u8> {
        let mut bytes = vec![7, 0, 0, 0, 3, 0, 0, 0];
        bytes.extend(id.to_le_bytes());
        put_string(&mut bytes, name).unwrap();
        bytes.extend(0u32.to_le_bytes());
        bytes.extend(1000u64.to_le_bytes());
        bytes.extend(id.saturating_sub(1).to_le_bytes());
        assert_eq!(bytes.len(), 30 + name.len());
        bytes
    }

    fn closed(reason: u8) -> Vec<u8> {
        vec![7, 0, 0, 0, 3, 0, 0, 0, 1, 0, 0, 0, reason]
    }

    fn result(reason: u8) -> Vec<u8> {
        vec![
            7,
            0,
            0,
            0,
            3,
            0,
            0,
            0,
            9,
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            u8::from(reason == 0),
            reason,
        ]
    }

    #[test]
    fn one_answer_keeps_the_exact_sender_and_never_uses_an_implicit_leader() {
        let (watch, mut state) = setup();
        let mut log = Vec::new();
        let mut record = |s: &str| {
            log.push(s.to_string());
            Ok(())
        };
        state
            .observe(INVITE, &offer(1, "LEADER"), &watch, &mut record)
            .unwrap();
        let (kind, fields) = state
            .prepare(&watch, 9, 1001, &mut record)
            .unwrap()
            .unwrap();
        assert_eq!(kind, 26);
        assert_eq!(fields, b"\x03\0\0\0\x01\0\0\0\x06\0LEADER\x01\0\0\0");
        assert!(state.still_allowed(&watch, 1002));
        watch.invite_policy.lock().unwrap().allowed.clear();
        assert!(!state.still_allowed(&watch, 1002));
        state
            .observe(INVITE, &offer(1, "LEADER"), &watch, &mut record)
            .unwrap();
        state
            .observe(INVITE, &offer(2, "Leader"), &watch, &mut record)
            .unwrap();
        assert!(state
            .prepare(&watch, 10, 1003, &mut record)
            .unwrap()
            .is_none());
        assert!(log
            .iter()
            .all(|line| !line.to_lowercase().contains("leader")));
    }

    #[test]
    fn replacement_and_close_invalidate_the_old_permission_including_delayed_duplicates() {
        for name in ["", "Leader2", "Other"] {
            let (watch, mut state) = setup();
            let mut record = |_: &str| Ok(());
            state
                .observe(INVITE, &offer(1, "Leader"), &watch, &mut record)
                .unwrap();
            state
                .observe(CLOSED, &closed(1), &watch, &mut record)
                .unwrap();
            state
                .observe(INVITE, &offer(2, name), &watch, &mut record)
                .unwrap();
            state
                .observe(INVITE, &offer(1, "Leader"), &watch, &mut record)
                .unwrap();
            assert!(state
                .prepare(&watch, 9, 1100, &mut record)
                .unwrap()
                .is_none());
        }
        for reason in 0..=7 {
            let (watch, mut state) = setup();
            state
                .observe(INVITE, &offer(1, "Leader"), &watch, &mut |_| Ok(()))
                .unwrap();
            state
                .observe(CLOSED, &closed(reason), &watch, &mut |_| Ok(()))
                .unwrap();
            assert!(state.pending.is_none());
        }
    }

    #[test]
    fn foreign_stale_paused_and_rebound_offers_are_never_answered() {
        for index in 0..9 {
            let (watch, mut state) = setup();
            let mut packet = offer(1, "Leader");
            let mut now = 1001;
            match index {
                0 => packet[0] = 8,
                1 => packet[4] = 4,
                2 => now = 999,
                3 => now = 4000,
                _ => {}
            }
            state
                .observe(INVITE, &packet, &watch, &mut |_| Ok(()))
                .unwrap();
            let mut h = watch.latest().unwrap();
            match index {
                4 => watch.paused.store(true, Ordering::Release),
                5 => h.generation += 1,
                6 => h.party = Party::Unknown,
                7 => watch.invite_policy.lock().unwrap().allowed.clear(),
                8 => watch.stop(),
                _ => {}
            }
            state.reconcile(&watch, &h, &mut |_| Ok(())).unwrap();
            watch.report(h);
            assert!(state
                .prepare(&watch, 9, now, &mut |_| Ok(()))
                .unwrap()
                .is_none());
            assert!(state.pending.is_none());
        }
    }

    #[test]
    fn command_ack_can_precede_follow_or_split_the_events_but_never_proves_membership() {
        for order in 0..3 {
            let (watch, mut state) = setup();
            state
                .observe(INVITE, &offer(1, "Leader"), &watch, &mut |_| Ok(()))
                .unwrap();
            let (_, answer) = state
                .prepare(&watch, 9, 1001, &mut |_| Ok(()))
                .unwrap()
                .unwrap();
            let mut command = vec![7, 0, 0, 0, 9, 0, 0, 0, 26, 0];
            command.extend(answer);
            let mut bytes = vec![0; 16 + command.len()];
            let mut frames = vec![(CLOSED, 0, closed(0)), (RESULT, 0, result(0))];
            let mut ack = command[..8].to_vec();
            ack.extend([0; 6]);
            frames.insert(order, (0x31, 9, ack));
            for (kind, seq, payload) in frames {
                write_frame(&mut bytes, kind, seq, &payload).unwrap();
                if kind == 0x31 {
                    bytes.extend([0; 16]); // Место для записи следующего запроса.
                }
            }
            write_frame(&mut bytes, 0x51, 10, &[]).unwrap();
            let mut stream = Cursor::new(bytes);
            let mut lines = Vec::new();
            let mut log = |line: &str| {
                lines.push(line.to_string());
                Ok(())
            };
            let mut receive = |kind, payload: &[u8]| state.observe(kind, payload, &watch, &mut log);
            let reply =
                request_with_events(&mut stream, 0x30, 0x31, 9, &command, &mut receive).unwrap();
            assert_eq!(crate::ig_api::step::check_ack(&reply, 7, 9).unwrap(), 0);
            state.acknowledge(&watch, 0);
            // События после квитанции читаются в ходе следующего запроса.
            request_with_events(&mut stream, 0x50, 0x51, 10, &[], |kind, bytes| {
                state.observe(kind, bytes, &watch, &mut log)
            })
            .unwrap();
            let mut h = watch.latest().unwrap();
            state.reconcile(&watch, &h, &mut log).unwrap();
            assert!(state.sent.is_some());
            h.party = Party::Active {
                leader: 12,
                distribution: 0,
                members: vec![Member {
                    id: 12,
                    name: "Leader".into(),
                    dead: None,
                    vitals: Vitals::default(),
                    level: 1,
                    class_id: None,
                }],
            };
            state.reconcile(&watch, &h, &mut log).unwrap();
            assert!(state.sent.is_none());
            assert!(lines.iter().any(|line| line.ends_with("matched=true")));
            assert!(lines.last().unwrap().contains("outcome=joined"));
        }
    }

    #[test]
    fn rejection_result_matches_only_the_right_command_before_or_after_ack() {
        for reason in 1..=8 {
            for result_first in [true, false] {
                let (watch, mut state) = setup();
                let mut record = |_: &str| Ok(());
                state
                    .observe(INVITE, &offer(1, "Leader"), &watch, &mut record)
                    .unwrap();
                state
                    .prepare(&watch, 9, 1001, &mut record)
                    .unwrap()
                    .unwrap();
                let mut other = result(reason);
                other[8] = 8;
                state.observe(RESULT, &other, &watch, &mut record).unwrap();
                assert!(state.sent.is_some());
                let code = if reason == 8 { 5 } else { 4 };
                if result_first {
                    state
                        .observe(RESULT, &result(reason), &watch, &mut record)
                        .unwrap();
                    state.acknowledge(&watch, code);
                } else {
                    state.acknowledge(&watch, code);
                    assert!(state.sent.is_none());
                    state
                        .observe(RESULT, &result(reason), &watch, &mut record)
                        .unwrap();
                }
                assert!(state.sent.is_none() && state.awaiting_result.is_none());
                assert!(state
                    .prepare(&watch, 10, 1002, &mut record)
                    .unwrap()
                    .is_none());
            }
        }
    }

    #[test]
    fn missing_membership_confirmation_times_out_without_reusing_the_offer() {
        let (watch, mut state) = setup();
        let mut record = |_: &str| Ok(());
        state
            .observe(INVITE, &offer(1, "Leader"), &watch, &mut record)
            .unwrap();
        state
            .prepare(&watch, 9, 1001, &mut record)
            .unwrap()
            .unwrap();
        state.acknowledge(&watch, 0);
        let mut h = watch.latest().unwrap();
        h.at = Instant::now() + Duration::from_secs(15);
        state.reconcile(&watch, &h, &mut record).unwrap();
        assert!(watch.action.lock().unwrap().contains("ERR-IG-025"));
        state
            .observe(INVITE, &offer(1, "Leader"), &watch, &mut record)
            .unwrap();
        assert!(state.pending.is_none());
    }

    #[test]
    fn rejects_bad_lengths_nonzero_event_sequence_and_inconsistent_results() {
        let (watch, mut state) = setup();
        for (kind, mut packet) in [
            (INVITE, offer(1, "Leader")),
            (CLOSED, closed(7)),
            (RESULT, result(8)),
        ] {
            for length in 0..packet.len() {
                assert!(state
                    .observe(kind, &packet[..length], &watch, &mut |_| Ok(()))
                    .is_err());
            }
            packet.push(0);
            assert!(state
                .observe(kind, &packet, &watch, &mut |_| Ok(()))
                .is_err());
        }
        let mut packet = result(1);
        packet[16] = 1;
        assert!(state
            .observe(RESULT, &packet, &watch, &mut |_| Ok(()))
            .is_err());
        let mut input = vec![0; 16];
        write_frame(&mut input, INVITE, 7, &offer(1, "Leader")).unwrap();
        assert!(
            request_with_events(&mut Cursor::new(input), 0x50, 0x51, 1, &[], |_, _| Ok(()))
                .is_err()
        );
    }
}
