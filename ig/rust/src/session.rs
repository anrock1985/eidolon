use crate::scenario::{
    Decision, Event, Evidence, Failure, Profile, Scenario, Stage, INPUT, ORDER, REJECTED, TIMEOUT,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SessionKey {
    pub id: u32,
    pub generation: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Action {
    pub key: SessionKey,
    pub id: u64,
    pub decision: Decision,
}

#[derive(Debug)]
pub(crate) enum Delivery {
    Game { sequence: u64, event: Event },
    Outgoing { sequence: u64 },
    Receipt { action: u64, accepted: bool },
}

pub(crate) enum Input {
    Delivery(SessionKey, Delivery),
    Tick,
}

#[derive(Default)]
pub(crate) struct Update {
    pub action: Option<Action>,
    pub retired: Option<(u64, Outcome)>,
    pub evidence: Vec<Evidence>,
    pub disposition: Option<&'static str>,
}

#[derive(Debug)]
pub(crate) enum Outcome {
    Confirmed,
    Superseded,
    Failed,
    Unknown,
}

pub(crate) struct Session {
    scenario: Scenario,
    key: SessionKey,
    last_sequence: u64,
    last_action: u64,
    pending: Option<u64>,
    now_ms: u64,
    stage_started_ms: u64,
    timeout_ms: Option<u64>,
    scene_wait_ms: Option<u64>,
    no_progress_ms: Option<u64>,
    failure: Option<Failure>,
}

impl Session {
    pub fn start(profile: Profile, key: SessionKey, timeout_ms: Option<u64>) -> (Self, Action) {
        let session = Self {
            scenario: Scenario::new(profile),
            key,
            last_sequence: 0,
            last_action: 1,
            pending: Some(1),
            now_ms: 0,
            stage_started_ms: 0,
            timeout_ms,
            scene_wait_ms: None,
            no_progress_ms: None,
            failure: None,
        };
        (
            session,
            Action {
                key,
                id: 1,
                decision: Decision::Login,
            },
        )
    }

    pub fn stage(&self) -> Stage {
        self.scenario.stage
    }

    pub fn configure_scene(&mut self, wait_ms: u64, max_age_ms: u64, no_progress_ms: u64) {
        self.scene_wait_ms = Some(wait_ms);
        self.no_progress_ms = Some(no_progress_ms);
        self.scenario.max_age_ms = Some(max_age_ms);
    }

    pub fn character(&self) -> (u32, crate::world::Position) {
        (self.scenario.actor, self.scenario.position)
    }

    pub fn expects_sequence(&self, key: SessionKey, sequence: u64) -> bool {
        key == self.key && self.last_sequence.checked_add(1) == Some(sequence)
    }

    pub fn stop(&mut self, failure: Failure) -> Option<(u64, Outcome)> {
        self.failure.get_or_insert(failure);
        let outcome = if failure == REJECTED {
            Outcome::Failed
        } else {
            Outcome::Unknown
        };
        self.pending.take().map(|id| (id, outcome))
    }

    pub fn handle(&mut self, now_ms: u64, input: Input) -> Result<Update, Failure> {
        if let Some(failure) = self.failure {
            return Err(failure);
        }
        let result = self.apply(now_ms, input).and_then(|mut update| {
            if self.stage() == Stage::Surroundings
                && self
                    .scene_wait_ms
                    .is_some_and(|delay| now_ms - self.stage_started_ms >= delay)
            {
                self.advance(Event::SceneReady, now_ms, &mut update)?;
            }
            if let Some(limit) = self.no_progress_ms {
                self.scenario.check_progress(now_ms, limit)?;
            }
            Ok(update)
        });
        if let Err(failure) = result {
            self.failure = Some(failure);
        }
        result
    }

    fn apply(&mut self, now_ms: u64, input: Input) -> Result<Update, Failure> {
        if now_ms < self.now_ms {
            return Err(INPUT);
        }
        self.now_ms = now_ms;
        if self.stage() != Stage::Complete
            && self
                .timeout_ms
                .is_some_and(|limit| now_ms - self.stage_started_ms >= limit)
        {
            return Err(TIMEOUT);
        }
        let mut update = Update::default();
        let Input::Delivery(key, delivery) = input else {
            return Ok(update);
        };
        if key != self.key {
            update.disposition = Some("foreign_session_or_generation");
            return Ok(update);
        }
        match delivery {
            Delivery::Outgoing { sequence } => {
                if self.accept_sequence(sequence)? {
                    update.disposition = Some("observed_outgoing");
                } else {
                    update.disposition = Some("duplicate_observation");
                }
            }
            Delivery::Receipt { action, accepted } => {
                if action == 0 || action > self.last_action {
                    return Err(INPUT);
                }
                if self.pending != Some(action) {
                    update.disposition = Some("late_receipt");
                } else if accepted {
                    update.disposition = Some("accepted_by_adapter");
                } else {
                    return Err(REJECTED);
                }
            }
            Delivery::Game { sequence, event } => {
                if !self.accept_sequence(sequence)? {
                    update.disposition = Some("duplicate_observation");
                    return Ok(update);
                }
                if self.stage() == Stage::Complete {
                    return Err(ORDER);
                }
                self.advance(event, now_ms, &mut update)?;
            }
        }
        Ok(update)
    }

    fn accept_sequence(&mut self, sequence: u64) -> Result<bool, Failure> {
        if sequence == 0 {
            return Err(INPUT);
        }
        if sequence <= self.last_sequence {
            return Ok(false);
        }
        if sequence - self.last_sequence != 1 {
            return Err(Failure("ERR-IG-023", "пропущены наблюдения текущей сессии"));
        }
        self.last_sequence = sequence;
        Ok(true)
    }

    fn advance(&mut self, event: Event, now_ms: u64, update: &mut Update) -> Result<(), Failure> {
        let previous = self.stage();
        let decision = self.scenario.observe(event, now_ms, &mut update.evidence)?;
        if let Some(limit) = self.no_progress_ms {
            self.scenario.check_progress(now_ms, limit)?;
        }
        let stage = self.stage();
        if previous != stage {
            self.stage_started_ms = now_ms;
        }
        if previous != stage || decision.is_some() {
            // При исчезновении цели или пересчёте пути прежнее действие теряет адресат.
            let superseded = previous == stage
                || (matches!(previous, Stage::Target(_) | Stage::Approach { .. })
                    && stage == Stage::Surroundings);
            let outcome = if superseded {
                Outcome::Superseded
            } else {
                Outcome::Confirmed
            };
            update.retired = self.pending.take().map(|id| (id, outcome));
        }
        if let Some(decision) = decision {
            self.last_action = self.last_action.checked_add(1).ok_or(INPUT)?;
            self.pending = Some(self.last_action);
            update.action = Some(Action {
                key: self.key,
                id: self.last_action,
                decision,
            });
        }
        Ok(())
    }
}
