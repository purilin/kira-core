//! Presentation cues may change delivery, never the words of an outgoing message.
use super::Action;
use crate::config::{SpeechMarkup, Tts};

pub const MAX_VOICE_CHARS: usize = 500;

impl SpeechMarkup {
    pub(super) fn matches_script(self, text: &str, script: &str) -> bool {
        self.transcript(script).as_deref() == Some(text)
    }

    pub(super) fn transcript(self, script: &str) -> Option<String> {
        if script.chars().count() > MAX_VOICE_CHARS {
            return None;
        }
        let (open, close) = match self {
            Self::FishS1 => ('(', ')'),
            Self::FishS2 | Self::FishS3 => ('[', ']'),
        };
        let mut rest = script;
        let mut plain = String::new();
        let mut scope = None;
        while !rest.is_empty() {
            if let Some(tail) = rest.strip_prefix(open) {
                let (cue, tail) = tail.split_once(close)?;
                if !matches!(
                    cue,
                    "happy"
                        | "excited"
                        | "calm"
                        | "sad"
                        | "surprised"
                        | "whispering"
                        | "chuckling"
                        | "laughing"
                        | "sighing"
                        | "break"
                        | "long-break"
                ) {
                    return None;
                }
                rest = tail;
            } else if let Some(tail) = rest.strip_prefix('<') {
                if self != Self::FishS3 {
                    return None;
                }
                let (tag, tail) = tail.split_once('>')?;
                if let Some(end) = tag.strip_prefix('/') {
                    if scope.take() != Some(end) {
                        return None;
                    }
                } else if matches!(tag, "whisper" | "emphasis" | "soft" | "fast" | "slow")
                    && scope.is_none()
                {
                    scope = Some(tag);
                } else {
                    return None;
                }
                rest = tail;
            } else {
                let ch = rest.chars().next().unwrap();
                plain.push(ch);
                rest = &rest[ch.len_utf8()..];
            }
        }
        (scope.is_none() && plain != script).then_some(plain)
    }
}

impl Action {
    /// The provider or model may have changed while the message was queued.
    pub fn speech_text(&self, config: &Tts) -> &str {
        if self.voice
            && let Some(script) = self.voice_script.as_deref()
            && let Some(markup) = config.speech_markup()
            && markup.matches_script(&self.text, script)
        {
            return script;
        }
        &self.text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SpeechMarkup::*;

    #[test]
    fn only_supported_models_accept_their_own_cues() {
        for (model, syntax) in [
            (None, Some(FishS2)),
            (Some("s1"), Some(FishS1)),
            (Some("s2-pro"), Some(FishS2)),
            (Some("s2.1-pro"), Some(FishS2)),
            (Some("s3-pro"), Some(FishS3)),
            (Some("drama-3"), Some(FishS3)),
            (Some("unknown"), None),
        ] {
            let config = Tts {
                model: model.map(String::from),
                ..Default::default()
            };
            assert_eq!(config.speech_markup(), syntax);
        }
        assert!(FishS1.matches_script("晚安。好梦。", "(whispering)晚安。(break)好梦。"));
        assert!(!FishS1.matches_script("晚安", "[whispering]晚安"));
        assert!(FishS3.matches_script("我有个小秘密", "[happy]我有个<whisper>小秘密</whisper>"));
        assert!(!FishS2.matches_script("好", "<soft>好</soft>"));
        for bad in [
            "<soft>好",
            "<soft>好</fast>",
            "<script>好</script>",
            "<soft><slow>好</slow></soft>",
        ] {
            assert!(!FishS3.matches_script("好", bad));
        }
    }
}
