use super::*;

pub fn quota_key(day: &str) -> String {
    format!("stt:{day}")
}

pub(super) async fn run(
    rt: &ToolRuntime,
    remote: &Remote<'_>,
    t: &Tools,
    args: &Value,
) -> Result<Value> {
    let ws = rt.workspace.clone().ok_or("workspace_disabled")?;
    let path = args["path"].as_str().ok_or("missing_path")?.to_owned();
    let file =
        tokio::task::spawn_blocking(move || ws.snapshot_bounded::<{ 8 * 1024 * 1024 }>(&path))
            .await
            .ok()
            .and_then(|r| r.ok())
            .ok_or("file_unavailable_or_too_large")?;
    let (ext, mime) = kira_ai::transcription::detect_audio(&file.bytes)?;
    let day = quota_key(&time::OffsetDateTime::now_utc().date().to_string());
    if !rt
        .inbox
        .reserve_speech(&day, t.transcription_daily_limit)
        .await
        .map_err(|_| "quota_unavailable")?
    {
        return Err("transcription_limit");
    }
    struct SpeechQuotaGuard {
        inbox: chat_core::inbox::Inbox,
        day: String,
        armed: bool,
    }
    impl Drop for SpeechQuotaGuard {
        fn drop(&mut self) {
            if self.armed {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    let inbox = self.inbox.clone();
                    let day = std::mem::take(&mut self.day);
                    handle.spawn(async move {
                        let _ = inbox.release_speech(&day).await;
                    });
                }
            }
        }
    }
    let mut guard = SpeechQuotaGuard {
        inbox: rt.inbox.clone(),
        day: day.clone(),
        armed: true,
    };
    let result = kira_ai::transcription::transcribe(
        &remote.http,
        remote.url,
        remote.key.as_deref(),
        &t.transcription_model,
        ext,
        mime,
        &file.bytes,
    )
    .await
    .map(|text| excerpt(&text));
    if result.is_ok() {
        guard.armed = false;
    } else {
        let _ = rt.inbox.release_speech(&day).await;
        guard.armed = false;
    }
    result
}
