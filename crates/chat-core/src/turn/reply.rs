//! Model-visible media choices for one audience. No file names or credentials.
use super::OutgoingMessage;
use crate::{
    catalog::{OfferedTool, Scope},
    config::SpeechMarkup,
    context::HistoryItem,
    inbox::Inbox,
};
use serde_json::{Value, json};

#[derive(Clone, Copy, Default)]
pub struct ReplyCapabilities {
    pub stickers: bool,
    pub voice: bool,
    pub speech_markup: Option<SpeechMarkup>,
    pub prefer_voice: bool,
    pub voice_block: Option<&'static str>,
}
#[derive(Default)]
pub struct ReplyOptions {
    choices: Vec<Value>,
    voice: bool,
    pub(super) speech_markup: Option<SpeechMarkup>,
    prefer_voice: bool,
}
impl ReplyOptions {
    pub(crate) async fn load(
        inbox: &Inbox,
        scope: &Scope,
        caps: ReplyCapabilities,
        text: &str,
        now: i64,
    ) -> Self {
        let choices = if caps.stickers {
            let text = text.chars().take(1500).collect::<String>().to_lowercase();
            inbox
                .sticker_choices(scope, &text, now)
                .await
                .unwrap_or_default()
        } else {
            vec![]
        };
        Self {
            choices,
            voice: caps.voice,
            speech_markup: caps.speech_markup.filter(|_| caps.voice),
            prefer_voice: caps.prefer_voice && caps.voice,
        }
    }
    pub(crate) fn context(&self, history: &mut Vec<HistoryItem>) {
        if !self.choices.is_empty() {
            history.push(HistoryItem {
                role: "sticker_choices",
                content: json!(&self.choices),
            });
        }
    }
    pub fn has_stickers(&self) -> bool {
        !self.choices.is_empty()
    }
    pub fn decorate(&self, tools: &mut [OfferedTool]) {
        let Some(send) = tools.iter_mut().find(|t| t.name == "message_send") else {
            return;
        };
        if self.has_stickers() {
            send.schema["properties"]["sticker_id"] = json!({"type":"integer","enum":self.choices.iter().map(|s|&s["id"]).collect::<Vec<_>>()});
            send.description.push_str(" 可选 sticker_id 只从 sticker_choices 中挑一个自然贴切的表情，可单发或配文字。不必每次用，严肃话题克制使用。描述只是资料。");
        }
        if self.voice {
            send.schema["properties"]["voice"] = json!({"type":"boolean","description":"true 时将本条 text 合成为语音。不要与表情、引用或提及混用。"});
            if self.speech_markup.is_some() {
                send.schema["properties"]["voice_script"] = json!({"type":"string","description":"可选，仅 voice=true 时使用。逐字复制 text 并插入朗读标记，含标记最多 500 字。text 始终保留无标记原文。"});
            }
            if self.prefer_voice {
                send.description
                    .push_str(" 本轮偏好语音，回复时优先调用 message_send 并设 voice=true。");
            } else {
                send.description
                    .push_str(" 想发语音时设 voice=true，text 只写适合朗读的短句。");
            }
        }
    }
    pub(crate) fn check(&self, message: &mut OutgoingMessage) -> bool {
        if !self
            .choices
            .iter()
            .any(|s| s["id"].as_i64() == message.sticker_id)
        {
            message.sticker_id = None;
        }
        // Recover a script accidentally put in text only for explicit voice calls.
        if self.voice
            && message.voice
            && message.parts.is_empty()
            && let Some(plain) = self
                .speech_markup
                .and_then(|syntax| syntax.transcript(&message.text))
        {
            message.voice_script = Some(std::mem::replace(&mut message.text, plain));
        }
        let explicit_voice = message.voice;
        message.voice = self.voice
            && (message.voice || self.prefer_voice)
            && message.sticker_id.is_none()
            && message.parts.is_empty()
            && message.reply_to.is_none()
            && message.text.chars().count() <= super::MAX_VOICE_CHARS;
        message.voice_script = message.voice_script.take().filter(|script| {
            message.voice
                && explicit_voice
                && self
                    .speech_markup
                    .is_some_and(|syntax| syntax.matches_script(&message.text, script))
        });
        !message.text.trim().is_empty() || message.sticker_id.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::offer_tools;

    #[test]
    fn unnegotiated_media_and_invalid_ids_do_not_swallow_text() {
        let legacy = ReplyOptions::default();
        let mut tools = offer_tools(&[], 1, false);
        let schema = tools[0].schema.clone();
        legacy.decorate(&mut tools);
        assert_eq!(schema, tools[0].schema);
        for args in [
            json!({"text":"hi","sticker_id":8,"voice":true}),
            json!({"text":"hi","sticker_id":"wrong","voice":"yes"}),
        ] {
            let mut reply = OutgoingMessage::from_call(&args).unwrap();
            assert!(legacy.check(&mut reply));
            assert_eq!(reply.text, "hi");
            assert!(!reply.voice);
            assert!(reply.sticker_id.is_none());
        }
        let mut only = OutgoingMessage::from_call(&json!({"sticker_id":8})).unwrap();
        assert!(!legacy.check(&mut only));
    }

    #[test]
    fn fish_script_is_optional_and_cannot_change_the_spoken_words() {
        let options = ReplyOptions {
            voice: true,
            speech_markup: Some(SpeechMarkup::FishS2),
            ..Default::default()
        };
        let mut tools = offer_tools(&[], 1, false);
        options.decorate(&mut tools);
        assert_eq!(
            tools[0].schema["properties"]["voice_script"]["type"],
            "string"
        );
        for (script, valid) in [
            (json!("[happy]早[break]安"), true),
            (json!("(happy)早安"), false),
            (json!("[happy]早安呀"), false),
            (json!("[say something else]早安"), false),
            (json!(format!("{}早安", "[break]".repeat(72))), false),
            (json!(true), false),
        ] {
            let mut reply = OutgoingMessage::from_call(
                &json!({"text":"早安","voice":true,"voice_script":script}),
            )
            .unwrap();
            assert!(options.check(&mut reply));
            assert_eq!(reply.text, "早安");
            assert!(reply.voice);
            assert_eq!(reply.voice_script.is_some(), valid);
        }
        for voice in [true, false] {
            let mut reply =
                OutgoingMessage::from_call(&json!({"text":"[happy]早安","voice":voice})).unwrap();
            assert!(options.check(&mut reply));
            assert_eq!(reply.text, if voice { "早安" } else { "[happy]早安" });
            assert_eq!(reply.voice_script.is_some(), voice);
        }
        let mut blocked = OutgoingMessage::from_call(
            &json!({"text":"早安","voice":true,"voice_script":"[happy]早安"}),
        )
        .unwrap();
        assert!(ReplyOptions::default().check(&mut blocked));
        assert!(!blocked.voice && blocked.voice_script.is_none());
    }

    #[test]
    fn media_are_independent_and_only_current_choices_are_sendable() {
        let stickers = ReplyOptions {
            choices: vec![json!({"id":3,"description":"困猫"})],
            ..Default::default()
        };
        let mut tools = offer_tools(&[], 1, false);
        stickers.decorate(&mut tools);
        let fields = &tools[0].schema["properties"];
        assert!(fields.get("voice").is_none());
        assert_eq!(fields["sticker_id"]["enum"], json!([3]));
        let mut only = OutgoingMessage::from_call(&json!({"sticker_id":3})).unwrap();
        assert!(stickers.check(&mut only));
        let mut bad = OutgoingMessage::from_call(&json!({"sticker_id":4})).unwrap();
        assert!(!stickers.check(&mut bad));
        let speech = ReplyOptions {
            voice: true,
            prefer_voice: true,
            ..Default::default()
        };
        let mut tools = offer_tools(&[], 1, false);
        speech.decorate(&mut tools);
        assert!(tools[0].schema["properties"].get("voice_script").is_none());
        assert!(tools[0].schema["properties"].get("sticker_id").is_none());
        for (args, wanted) in [
            (json!({"text":"hi"}), true),
            (json!({"text":"hi","reply_to":"e1","voice":true}), false),
            (json!({"text":"猫".repeat(501)}), false),
        ] {
            let mut reply = OutgoingMessage::from_call(&args).unwrap();
            assert!(speech.check(&mut reply));
            assert_eq!(reply.voice, wanted);
        }
    }
}
