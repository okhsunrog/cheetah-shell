//! One contest per input sequence. Retiring a candidate is irreversible.
//! After a claim, further motion belongs to that recognizer, unless the
//! recognizer explicitly transfers an overview hold to the carousel.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Tap,
    Client,
    Back,
    Lift,
    Hold,
    Switch,
    Dismiss,
    Shade,
    Drawer,
    Page,
    HomeEdge,
    Brightness,
    Volume,
    Settings,
    Cover,
    Banner,
    Keyboard,
    Seek,
}

impl Kind {
    const ALL: [Self; 18] = [
        Self::Tap,
        Self::Client,
        Self::Back,
        Self::Lift,
        Self::Hold,
        Self::Switch,
        Self::Dismiss,
        Self::Shade,
        Self::Drawer,
        Self::Page,
        Self::HomeEdge,
        Self::Brightness,
        Self::Volume,
        Self::Settings,
        Self::Cover,
        Self::Banner,
        Self::Keyboard,
        Self::Seek,
    ];
    fn bit(self) -> u32 {
        1 << (self as u8)
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Tap => "tap",
            Self::Client => "client",
            Self::Back => "back",
            Self::Lift => "lift",
            Self::Hold => "overview-hold",
            Self::Switch => "switch",
            Self::Dismiss => "dismiss",
            Self::Shade => "shade",
            Self::Drawer => "drawer",
            Self::Page => "page",
            Self::HomeEdge => "home-edge",
            Self::Brightness => "brightness",
            Self::Volume => "volume",
            Self::Settings => "settings",
            Self::Cover => "cover",
            Self::Banner => "banner",
            Self::Keyboard => "keyboard",
            Self::Seek => "seek",
        }
    }
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    Possible,
    Claimed(Kind),
    Completed(Kind),
    Cancelled,
}

#[derive(Default, Debug, Clone, Copy)]
pub struct Arena {
    offered: u32,
    live: u32,
    phase: Phase,
}

impl Arena {
    pub fn new(candidates: &[Kind]) -> Self {
        let mask = candidates.iter().fold(0, |mask, k| mask | k.bit());
        debug_assert_ne!(mask, 0);
        Self {
            offered: mask,
            live: mask,
            phase: Phase::Possible,
        }
    }
    pub fn exclusive(kind: Kind) -> Self {
        Self {
            offered: kind.bit(),
            live: kind.bit(),
            phase: Phase::Claimed(kind),
        }
    }
    pub fn pending(&self) -> bool {
        self.phase == Phase::Possible
    }
    pub fn accepts(&self, kind: Kind) -> bool {
        self.live & kind.bit() != 0
    }
    pub fn winner(&self) -> Option<Kind> {
        match self.phase {
            Phase::Claimed(k) | Phase::Completed(k) => Some(k),
            _ => None,
        }
    }
    /// One more candidate for a contest that has just begun.
    pub fn offer(&mut self, kind: Kind) {
        if self.pending() {
            self.offered |= kind.bit();
            self.live |= kind.bit();
        }
    }
    pub fn reject(&mut self, kind: Kind) {
        if self.pending() {
            self.live &= !kind.bit();
            if self.live == 0 {
                self.cancel();
            }
        }
    }
    pub fn claim(&mut self, kind: Kind) -> bool {
        if !self.pending() || !self.accepts(kind) {
            return false;
        }
        self.phase = Phase::Claimed(kind);
        self.live = kind.bit();
        true
    }
    pub(super) fn handoff(&mut self, to: Kind) -> bool {
        if !matches!(
            (self.phase, to),
            (Phase::Claimed(Kind::Lift), Kind::Hold) | (Phase::Claimed(Kind::Hold), Kind::Switch)
        ) {
            return false;
        }
        self.phase = Phase::Claimed(to);
        self.offered |= to.bit();
        self.live = to.bit();
        true
    }
    pub fn complete(&mut self, fallback: Kind) {
        if self.pending() && !self.claim(fallback) {
            self.cancel();
        }
        if let Phase::Claimed(k) = self.phase {
            self.phase = Phase::Completed(k);
        }
    }
    pub fn cancel(&mut self) {
        if matches!(self.phase, Phase::Possible | Phase::Claimed(_)) {
            self.live = 0;
            self.phase = Phase::Cancelled;
        }
    }
    pub fn phase(&self) -> &'static str {
        match self.phase {
            Phase::Idle => "idle",
            Phase::Possible => "possible",
            Phase::Claimed(_) => "claimed",
            Phase::Completed(_) => "completed",
            Phase::Cancelled => "cancelled",
        }
    }
    pub fn candidates(&self, rejected: bool) -> impl Iterator<Item = &'static str> {
        let mask = if rejected {
            self.offered & !self.live
        } else {
            self.live
        };
        Kind::ALL
            .into_iter()
            .filter(move |k| mask & k.bit() != 0)
            .map(Kind::name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    proptest! {
        #[test]
        fn retired_candidates_and_terminal_sequences_cannot_win_again(ops in prop::collection::vec(0u8..8,1..60)) {
            let mut arena=Arena::new(&[Kind::Tap,Kind::Drawer,Kind::Page]);
            for op in ops {
                let previous=arena;
                let kind=[Kind::Tap,Kind::Drawer,Kind::Page][usize::from(op%3)];
                match op {
                    0..=2 => arena.reject(kind),
                    3..=5 => {arena.claim(kind);},
                    6 => arena.complete(Kind::Tap),
                    _=>arena.cancel(),
                }
                prop_assert_eq!(arena.live & !previous.live,0);
                if matches!(previous.phase,Phase::Completed(_)|Phase::Cancelled) {
                    prop_assert_eq!(arena.phase,previous.phase);
                }
                if let Some(winner)=arena.winner() {
                    prop_assert_eq!(arena.live,winner.bit());
                }
            }
        }
    }
}
