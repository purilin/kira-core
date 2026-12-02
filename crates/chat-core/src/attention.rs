use crate::event::Hint;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Wait,
    Direct,
    Proactive,
}

#[derive(Debug, Clone, Copy)]
pub struct Candidate {
    pub hint: Hint,
    pub watched: bool,
    pub focused: bool,
}

pub trait AttentionPolicy {
    fn decide(candidate: Candidate, proactive_due: bool) -> Decision;
}

pub struct DefaultAttention;

impl DefaultAttention {
    pub fn decide(candidate: Candidate, proactive_due: bool) -> Decision {
        <Self as AttentionPolicy>::decide(candidate, proactive_due)
    }
}

impl AttentionPolicy for DefaultAttention {
    fn decide(candidate: Candidate, proactive_due: bool) -> Decision {
        if candidate.hint != Hint::Background || candidate.watched || candidate.focused {
            Decision::Direct
        } else if proactive_due {
            Decision::Proactive
        } else {
            Decision::Wait
        }
    }
}
