//! Prepare a capability-specific message. Keep transfer tickets out of history.
use super::{MessageSendCapabilities, Transfer, outgoing_arguments, valid_event_id};
use axum::body::Bytes;
use chat_core::{
    inbox::Inbox,
    turn::{Action, ActionStatus},
};
use serde_json::{Value, json};

pub(super) struct Prepared {
    pub arguments: Value,
    pub receipt: Value,
    pub media: Option<(&'static str, Bytes)>,
}

pub(super) async fn prepare(
    inbox: &Inbox,
    action: &Action,
    caps: &MessageSendCapabilities,
    upload: Option<Transfer>,
) -> Result<Prepared, ()> {
    let (mut arguments, mut degradation) = outgoing_arguments(inbox, action, caps).await;
    let media = match upload {
        Some(Transfer::Voice(bytes)) if caps.voice && action.voice => {
            arguments["voice"] = json!({"mime":"audio/mpeg","size_bytes":bytes.len()});
            Some(("voice", bytes))
        }
        Some(Transfer::Sticker { bytes, mime, id })
            if caps.stickers
                && action.sticker_id == Some(id)
                && matches!(inbox.sticker(&action.target(), id).await, Ok(Some(_))) =>
        {
            arguments["sticker"] = json!({"id":id,"mime":mime,"size_bytes":bytes.len()});
            Some(("sticker", bytes))
        }
        _ => {
            if action.text.trim().is_empty() {
                return Err(());
            }
            if action.voice {
                degradation.push("voice_unavailable")
            }
            if action.sticker_id.is_some() {
                degradation.push("sticker_unavailable")
            }
            None
        }
    };
    let receipt = json!({"message":arguments,"degradation":degradation});
    Ok(Prepared {
        arguments,
        receipt,
        media,
    })
}

pub(super) fn receipt(mut sent: Value, data: Option<&Value>) -> ActionStatus {
    if data.is_some_and(|value| value["media_delivered"] == false)
        && (sent["message"]["voice"].is_object() || sent["message"]["sticker"].is_object())
    {
        if sent["message"]["text"]
            .as_str()
            .is_none_or(|s| s.trim().is_empty())
        {
            return ActionStatus::Rejected;
        }
        if let Some(message) = sent["message"].as_object_mut() {
            message.remove("voice");
            message.remove("sticker");
        }
        if let Some(reasons) = sent["degradation"].as_array_mut() {
            reasons.push(json!("adapter_text_fallback"));
        }
    }
    if let Some(id) = data
        .and_then(|value| value["message_id"].as_str())
        .filter(|id| valid_event_id(id))
    {
        sent["message_id"] = json!(id);
    }
    ActionStatus::SucceededWith(sent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reconnect_to_text_only_client_drops_transfer_and_retains_caption() {
        let dir = tempfile::tempdir().unwrap();
        let db = Inbox::open(&dir.path().join("reply.db")).await.unwrap();
        let action:Action=serde_json::from_value(json!({
            "action_id":8,"client_id":"c","account":"bot","conversation":"one","text":"早安","voice":true,"voice_script":"[happy]早安"
        })).unwrap();
        let voice = || Some(Transfer::Voice(Bytes::from_static(b"bytes")));
        let old = prepare(&db, &action, &Default::default(), voice())
            .await
            .unwrap();
        assert!(old.media.is_none());
        assert_eq!(old.arguments, json!({"text":"早安"}));
        let caps = MessageSendCapabilities {
            voice: true,
            ..Default::default()
        };
        let mut new = prepare(&db, &action, &caps, voice()).await.unwrap();
        assert_eq!(new.arguments["voice"]["size_bytes"], 5);
        assert_eq!(new.arguments["text"], "早安");
        assert!(new.arguments.get("voice_script").is_none());
        new.arguments["voice"]["download_path"] = json!("/v1/files/ticket");
        assert!(!new.receipt.to_string().contains("ticket"));
        let ActionStatus::SucceededWith(sent) = receipt(
            new.receipt,
            Some(&json!({"message_id":"m","media_delivered":false})),
        ) else {
            panic!()
        };
        assert_eq!(sent["message"], old.arguments);
        assert_eq!(sent["message_id"], "m");
    }
}
