use super::*;

// This is a multipart format hint. The service selects the audio track,
// including when the container also carries cover art.
fn audio(b: &[u8]) -> Result<(&'static str, &'static str)> {
    if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WAVE") {
        Ok(("wav", "audio/wav"))
    } else if b.starts_with(b"OggS") {
        Ok(("ogg", "audio/ogg"))
    } else if b.starts_with(b"fLaC") {
        Ok(("flac", "audio/flac"))
    } else if b.starts_with(b"ID3") || (b.len() > 2 && b[0] == 0xff && b[1] & 0xe6 == 0xe2) {
        Ok(("mp3", "audio/mpeg"))
    } else if matches!(b.get(4..12), Some(b"ftypM4A " | b"ftypM4B ")) {
        Ok(("m4a", "audio/mp4"))
    } else if matches!(
        b.get(4..12),
        Some(b"ftypisom" | b"ftypiso2" | b"ftypmp41" | b"ftypmp42")
    ) {
        Ok(("mp4", "audio/mp4"))
    } else {
        Err("unsupported_audio")
    }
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
    let (ext, mime) = audio(&file.bytes)?;
    let day = format!("stt:{}", time::OffsetDateTime::now_utc().date());
    if !rt
        .inbox
        .reserve_speech(&day, t.transcription_daily_limit)
        .await
        .map_err(|_| "quota_unavailable")?
    {
        return Err("transcription_limit");
    }
    let result = transcribe(remote, &t.transcription_model, ext, mime, &file.bytes).await;
    if result.is_err() {
        let _ = rt.inbox.release_speech(&day).await;
    }
    result
}

async fn transcribe(
    remote: &Remote<'_>,
    model: &str,
    ext: &str,
    mime: &str,
    data: &[u8],
) -> Result<Value> {
    let boundary = uuid::Uuid::new_v4();
    let mut body=format!("--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.{ext}\"\r\nContent-Type: {mime}\r\n\r\n").into_bytes();
    body.reserve(data.len() + 48);
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let response = remote
        .post()
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await
        .map_err(|_| "transcription_failed")?;
    let result = bounded(response).await?;
    Ok(excerpt(
        result["text"].as_str().ok_or("invalid_transcription")?,
    ))
}


/// Capability adapter exposing OpenAI-compatible audio transcription via `rig_driver::ai::SttCapability`.
pub struct WhisperStt {
    endpoint: String,
    model: String,
    key: Option<String>,
    http: reqwest::Client,
}

impl WhisperStt {
    pub fn new(endpoint: String, model: String, key: Option<String>, http: reqwest::Client) -> Self {
        Self {
            endpoint,
            model,
            key,
            http,
        }
    }
}

impl rig_driver::ai::SttCapability for WhisperStt {
    fn transcribe_audio<'a>(
        &'a self,
        audio_bytes: &'a [u8],
        _mime: &'a str,
    ) -> rig_driver::ai::BoxFuture<'a, std::result::Result<String, String>> {
        Box::pin(async move {
            let (ext, detected_mime) = audio(audio_bytes).map_err(str::to_owned)?;
            let remote = Remote {
                url: &self.endpoint,
                key: self.key.clone(),
                http: self.http.clone(),
            };
            let value = transcribe(&remote, &self.model, ext, detected_mime, audio_bytes)
                .await
                .map_err(str::to_owned)?;
            value["text"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| "invalid_transcription".to_owned())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mp4_format_hints_leave_track_selection_to_transcription() {
        for header in [b"ftypM4A ", b"ftypisom", b"ftypmp42"] {
            let bytes = [&b"\0\0\0\x14"[..], header, &b"\0\0\0\0isom"[..]].concat();
            assert_eq!(audio(&bytes).unwrap().1, "audio/mp4");
        }
        assert!(audio(b"....ftypavif").is_err());
        assert!(audio(b"....ftyp").is_err());
    }

    #[tokio::test]
    async fn transcribes_audio_only_with_fixed_filename() {
        let (ext, mime) = audio(b"RIFF....WAVE").unwrap();
        assert!(audio(b"example.txt").is_err());
        let router = axum::Router::new().route(
            "/",
            axum::routing::post(|headers: axum::http::HeaderMap, body: String| async move {
                assert_eq!(headers["authorization"], "Bearer secret");
                assert!(body.contains("name=\"model\"\r\n\r\nwhisper-1"));
                assert!(body.contains(
                    "filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFF....WAVE"
                ));
                axum::Json(json!({"text":"你好"}))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let remote = Remote {
            url: &url,
            key: Some("secret".into()),
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
        };
        assert_eq!(
            transcribe(&remote, "whisper-1", ext, mime, b"RIFF....WAVE")
                .await
                .unwrap()["text"],
            "你好"
        );
        server.abort();
    }
}
