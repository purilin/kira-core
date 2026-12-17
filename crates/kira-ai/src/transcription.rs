//! Stateless speech-to-text transcription capability clients (OpenAI-compatible Whisper).

use serde_json::Value;

const MAX_RESPONSE_BYTES: usize = 256 * 1024;

/// Detect a supported audio container and return `(extension, mime)`.
///
/// This is a multipart format hint. The transcription service selects the audio track,
/// including when the container also carries cover art.
pub fn detect_audio(b: &[u8]) -> Result<(&'static str, &'static str), &'static str> {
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

/// Send an OpenAI-compatible multipart `/audio/transcriptions` request and return raw text.
pub async fn transcribe(
    http: &reqwest::Client,
    endpoint: &str,
    key: Option<&str>,
    model: &str,
    ext: &str,
    mime: &str,
    data: &[u8],
) -> Result<String, &'static str> {
    let boundary = uuid::Uuid::new_v4();
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.{ext}\"\r\nContent-Type: {mime}\r\n\r\n"
    )
    .into_bytes();
    body.reserve(data.len() + 48);
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let mut request = http.post(endpoint);
    if let Some(key) = key {
        request = request.header("Authorization", format!("Bearer {key}"));
    }
    let mut response = request
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await
        .map_err(|_| "transcription_failed")?;
    if !response.status().is_success() {
        return Err("service_failed");
    }
    let mut raw = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "service_failed")? {
        if raw.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err("response_too_large");
        }
        raw.extend_from_slice(&chunk);
    }
    let result: Value = serde_json::from_slice(&raw).map_err(|_| "invalid_json")?;
    result["text"]
        .as_str()
        .map(str::to_owned)
        .ok_or("invalid_transcription")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mp4_format_hints_leave_track_selection_to_transcription() {
        for header in [b"ftypM4A ", b"ftypisom", b"ftypmp42"] {
            let bytes = [&b"\0\0\0\x14"[..], header, &b"\0\0\0\0isom"[..]].concat();
            assert_eq!(detect_audio(&bytes).unwrap().1, "audio/mp4");
        }
        assert!(detect_audio(b"....ftypavif").is_err());
        assert!(detect_audio(b"....ftyp").is_err());
    }

    #[tokio::test]
    async fn transcribes_audio_only_with_fixed_filename() {
        let (ext, mime) = detect_audio(b"RIFF....WAVE").unwrap();
        assert!(detect_audio(b"example.txt").is_err());
        let router = axum::Router::new().route(
            "/",
            axum::routing::post(|headers: axum::http::HeaderMap, body: String| async move {
                assert_eq!(headers["authorization"], "Bearer secret");
                assert!(body.contains("name=\"model\"\r\n\r\nwhisper-1"));
                assert!(body.contains(
                    "filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFF....WAVE"
                ));
                axum::Json(json!({"text": "你好"}))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        assert_eq!(
            transcribe(
                &http,
                &url,
                Some("secret"),
                "whisper-1",
                ext,
                mime,
                b"RIFF....WAVE"
            )
            .await
            .unwrap(),
            "你好"
        );
        server.abort();
    }
}
