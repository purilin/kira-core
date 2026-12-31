//! Owner-only previews and Markdown editing inside the existing capability root.
use super::*;
use crate::workspace::Workspace;
use base64::{Engine, engine::general_purpose::STANDARD};

fn root(state: &AdminState, access: AdminAccess) -> Result<Arc<Workspace>, ApiError> {
    if !access.can_write {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "owner_only"));
    }
    state
        .workspace
        .clone()
        .ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "workspace_disabled"))
}
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Browse {
    path: String,
    after: String,
    query: String,
    preview: bool,
    page: u64,
    offset: usize,
}
fn unavailable<T>(_: T) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, "file_unavailable")
}
fn editable(path: &str) -> bool {
    if !Workspace::valid_destination(path) || !path.ends_with(".md") {
        return false;
    }
    if path.starts_with("notes/")
        || path.starts_with("collections/")
        || (path.starts_with("shared/") && !path.starts_with("shared/archive/"))
    {
        return true;
    }
    let parts: Vec<&str> = path.split('/').collect();
    parts.len() >= 6
        && parts[0] == "sessions"
        && matches!(parts[4], "notes" | "collections")
}
pub(super) async fn browse(
    State(s): State<AdminState>,
    Extension(access): Extension<AdminAccess>,
    Query(q): Query<Browse>,
) -> ApiResponse {
    let ws = root(&s, access)?;
    let _permit = s.report_reads.acquire().await.map_err(ApiError::internal)?;
    let ext = q
        .path
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if q.preview && matches!(ext.as_str(), "pdf" | "docx" | "xlsx") {
        return match ws
            .document(q.path, q.page.clamp(1, 10_000), q.offset.min(524288))
            .await
        {
            chat_core::turn::ActionStatus::SucceededWith(data) => Ok(Json(data)),
            _ => Err(unavailable(())),
        };
    }
    if q.preview && matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp") {
        let file = tokio::task::spawn_blocking(move || {
            ws.snapshot_bounded::<{ crate::workspace::stickers::LIMIT }>(&q.path)
        })
        .await
        .map_err(ApiError::internal)?
        .map_err(unavailable)?;
        let (bytes, _, mime) = crate::workspace::stickers::validate(file.bytes.to_vec())
            .await
            .map_err(unavailable)?;
        return Ok(Json(
            json!({"image":format!("data:{mime};base64,{}",STANDARD.encode(bytes))}),
        ));
    }
    let result = tokio::task::spawn_blocking(move || -> std::io::Result<Value> {
        if !q.preview {
            let found = if q.query.is_empty() {
                ws.list(&q.path, &q.after)
            } else {
                ws.search(&q.path, &q.query)
            };
            return match found {
                Err(e)
                    if e.kind() == std::io::ErrorKind::NotFound
                        && matches!(q.path.as_str(), "shared" | "stickers" | "sessions" | "notes" | "collections" | "archive") =>
                {
                    Ok(json!({"entries":[]}))
                }
                other => other,
            };
        }
        let snap = ws.snapshot_bounded::<32768>(&q.path)?;
        let text = std::str::from_utf8(&snap.bytes).map_err(std::io::Error::other)?;
        if text.contains('\0') {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        Ok(json!({"text":text,"revision":crate::digest(text),"editable":editable(&q.path)}))
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(unavailable)?;
    Ok(Json(result))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Edit {
    path: String,
    text: String,
    revision: Option<String>,
    #[serde(default)]
    archive: bool,
}
pub(super) async fn edit(
    State(s): State<AdminState>,
    Extension(access): Extension<AdminAccess>,
    Json(q): Json<Edit>,
) -> ApiResponse {
    let ws = root(&s, access)?;
    if !editable(&q.path)
        || q.text.len() > 32768
        || q.text.contains('\0')
        || q.archive && q.revision.is_none()
    {
        return Err(unavailable(()));
    }
    let _guard = s.patch_lock.lock().await;
    let saved = tokio::task::spawn_blocking(move || -> std::io::Result<bool> {
        if let Some(rev) = q.revision {
            let file = ws.snapshot_bounded::<32768>(&q.path)?;
            if rev != crate::workspace::stickers::checksum(&file.bytes) {
                return Ok(false);
            }
            if q.archive {
                ws.archive_note(&q.path)?;
            } else {
                ws.write(&q.path, q.text.as_bytes())?
            }
        } else {
            ws.stage_attachment(&q.path, q.text.as_bytes())?
                .publish_new()?
        }
        Ok(true)
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            ApiError::new(StatusCode::CONFLICT, "already_exists")
        } else {
            unavailable(e)
        }
    })?;
    if !saved {
        return Err(ApiError::new(StatusCode::CONFLICT, "note_changed"));
    }
    Ok(Json(json!({"saved":true})))
}
