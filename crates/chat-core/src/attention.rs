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

impl Candidate {
    pub(crate) fn for_event(event: &crate::event::Event, watched: bool, focused: bool) -> Self {
        let private_chat = event.is_conversational_event()
            && event.conversation_options.conversation_kind
                == Some(crate::event::ConversationKind::Direct);
        let hint = if private_chat && event.hint == Hint::Background {
            Hint::Interactive
        } else {
            event.hint
        };
        Self {
            hint,
            watched,
            focused,
        }
    }

    // Match the same precedence as next_batch.sql. A promoted private chat
    // can be distinguished from an explicit interaction using the stored hint.
    pub(crate) fn reason(self, original: Hint) -> &'static str {
        match self.hint {
            Hint::Wake => "wake",
            Hint::Interactive if original == Hint::Background => "private",
            Hint::Interactive => "interactive",
            Hint::Background if self.watched => "watched",
            Hint::Background if self.focused => "focused",
            Hint::Background => "observation",
        }
    }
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
