use super::*;

// isom/mp4 brands are shared with video. Inspect track handlers rather than
// accepting an arbitrary ftyp marker or searching for "soun" inside payloads.
fn boxes(mut bytes: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        let size = u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?);
        let kind = bytes.get(4..8)?;
        let (header, end) = match size {
            0 => (8, bytes.len()),
            1 => (
                16,
                usize::try_from(u64::from_be_bytes(bytes.get(8..16)?.try_into().ok()?)).ok()?,
            ),
            n => (8, n as usize),
        };
        let body = bytes.get(header..end)?;
        bytes = &bytes[end..];
        Some((kind, body))
    })
}
fn audio_mp4(b: &[u8]) -> bool {
    if b.get(4..8) != Some(b"ftyp") {
        return false;
    }
    let mut audio = false;
    for (kind, body) in boxes(b)
        .filter(|(k, _)| *k == b"moov")
        .flat_map(|(_, b)| boxes(b))
        .filter(|(k, _)| *k == b"trak")
        .flat_map(|(_, b)| boxes(b))
        .filter(|(k, _)| *k == b"mdia")
        .flat_map(|(_, b)| boxes(b))
    {
        if kind == b"hdlr" {
            match body.get(8..12) {
                Some(b"soun") => audio = true,
                Some(b"vide") => return false,
                _ => {}
            }
        }
    }
    audio
}

#[test]
fn generic_mp4_brand_requires_audio_and_no_video() {
    fn atom(kind: &[u8], data: &[u8]) -> Vec<u8> {
        [&((8 + data.len()) as u32).to_be_bytes()[..], kind, data].concat()
    }
    let track = |kind: &[u8]| {
        atom(
            b"trak",
            &atom(b"mdia", &atom(b"hdlr", &[&[0; 8][..], kind].concat())),
        )
    };
    let mut file = atom(b"ftyp", b"isom");
    assert!(audio(&file).is_err());
    file.extend(atom(b"moov", &track(b"soun")));
    assert_eq!(audio(&file).unwrap().0, "m4a");
    file.extend(atom(b"moov", &track(b"vide")));
    assert!(audio(&file).is_err());
}

fn audio(b: &[u8]) -> Result<(&'static str, &'static str)> {
    if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WAVE") {
        Ok(("wav", "audio/wav"))
    } else if b.starts_with(b"OggS") {
        Ok(("ogg", "audio/ogg"))
    } else if b.starts_with(b"fLaC") {
        Ok(("flac", "audio/flac"))
    } else if b.starts_with(b"ID3") || (b.len() > 2 && b[0] == 0xff && b[1] & 0xe6 == 0xe2) {
        Ok(("mp3", "audio/mpeg"))
    } else if b.get(4..12) == Some(b"ftypM4A ") || audio_mp4(b) {
        Ok(("m4a", "audio/mp4"))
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
    let day = time::OffsetDateTime::now_utc().date();
    if !rt
        .inbox
        .reserve_speech(&format!("stt:{day}"), t.transcription_daily_limit)
        .await
        .map_err(|_| "quota_unavailable")?
    {
        return Err("transcription_limit");
    }
    transcribe(remote, &t.transcription_model, ext, mime, &file.bytes).await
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

#[cfg(test)]
mod tests {
    use super::*;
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
