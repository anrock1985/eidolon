use crate::world::Position;

/// Сколько раз маршрут пересчитывается от фактической точки остановки.
pub(super) const MAX_REPLANS: u32 = 3;
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ReplanReason {
    SectorEdge,
    TargetMoved,
    ActorBlocking,
    TurnClearance,
    ApproachSide,
    LegTimeout,
    HeightCorrection,

    BlockedArea(Position),
    NoProgress,
    PassageRejected,
}

const PRECISE_REPLANS: u32 = 64;

#[derive(Default)]
pub(super) struct ReplanBudget {
    ordinary: u32,
    precise: u32,
    in_passage: bool,
}

impl ReplanBudget {
    pub(super) fn is_precise(&self) -> bool {
        self.in_passage
    }

    pub(super) fn enter_leg(&mut self, precise: bool) {
        if !precise {
            self.precise = 0;
        }
        self.in_passage = precise;
    }

    pub(super) fn usage(&self, ordinary_limit: u32) -> (u32, u32) {
        if self.in_passage {
            (self.precise, PRECISE_REPLANS)
        } else {
            (self.ordinary, ordinary_limit)
        }
    }

    pub(super) fn exhausted(&self, ordinary_limit: u32) -> bool {
        let (used, limit) = self.usage(ordinary_limit);
        used >= limit
    }

    pub(super) fn charge(&mut self, ordinary_limit: u32) -> bool {
        if self.exhausted(ordinary_limit) {
            return false;
        }
        if self.in_passage {
            self.precise += 1;
        } else {
            self.ordinary += 1;
        }
        true
    }
}

impl ReplanReason {
    pub(super) fn budget(self) -> u32 {
        match self {
            Self::ActorBlocking => 5,
            Self::TurnClearance
            | Self::ApproachSide
            | Self::HeightCorrection
            | Self::BlockedArea(_)
            | Self::NoProgress => 6,
            Self::PassageRejected => 10,
            Self::TargetMoved | Self::LegTimeout | Self::SectorEdge => MAX_REPLANS,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::SectorEdge => "sector_edge",
            Self::TargetMoved => "target_moved",
            Self::ActorBlocking => "actor_blocking",
            Self::TurnClearance => "turn_clearance",
            Self::ApproachSide => "approach_side",
            Self::LegTimeout => "leg_timeout",
            Self::HeightCorrection => "height_correction",

            Self::BlockedArea(_) => "blocked_area",
            Self::NoProgress => "no_progress",
            Self::PassageRejected => "passage_rejected",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precise_budget_is_local_and_includes_exactly_64_replans() {
        let mut counters = ReplanBudget::default();
        assert!(counters.charge(3));
        for used in 0..64 {
            counters.enter_leg(true);
            assert_eq!(counters.usage(3), (used, 64));
            assert!(counters.charge(3));
        }
        assert!(!counters.charge(3));
        counters.enter_leg(false);
        assert_eq!(counters.usage(3), (1, 3));
        assert!(counters.charge(3));
        assert!(counters.charge(3));
        assert!(!counters.charge(3));
        counters.enter_leg(true);
        assert_eq!(counters.usage(3), (0, 64));
    }
}
