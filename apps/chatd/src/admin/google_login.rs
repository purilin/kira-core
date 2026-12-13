use super::{AdminState, ApiError, ApiResponse};
use axum::{Json, extract::State, http::StatusCode};
use rustix::{
    fd::OwnedFd,
    fs::{Mode, OFlags},
    pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt},
    termios::{LocalModes, OptionalActions, Winsize, tcgetattr, tcsetattr, tcsetwinsize},
};
use serde::Deserialize;
use serde_json::json;
use std::{
    fs::{DirBuilder, File},
    io,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::Path,
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::unix::AsyncFd,
    sync::{Mutex, Semaphore, oneshot},
    time::timeout,
};

const LOGIN_LIFETIME: Duration = Duration::from_secs(300);
type LoginResult = Result<(), &'static str>;

pub(super) struct GoogleLogin {
    slot: Mutex<Option<Attempt>>,
    available: Arc<Semaphore>,
}

struct Attempt {
    id: uuid::Uuid,
    code: oneshot::Sender<String>,
    result: oneshot::Receiver<LoginResult>,
}

impl Default for GoogleLogin {
    fn default() -> Self {
        Self {
            slot: Mutex::new(None),
            available: Arc::new(Semaphore::new(1)),
        }
    }
}

pub(super) async fn start(State(state): State<AdminState>) -> ApiResponse {
    let permit = state
        .google_login
        .available
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError::new(StatusCode::CONFLICT, "agy_login_in_progress"))?;
    let home = state.models.account_home();
    ensure_private_directory(home).map_err(|_| login_error("agy_login_storage"))?;
    let workspace = tempfile::tempdir().map_err(|_| login_error("agy_login_unavailable"))?;
    let mut command = rig_driver::google_acp_login_command(home, workspace.path())
        .map_err(|_| login_error("agy_login_unavailable"))?;
    let (terminal, input, output, errors) =
        login_terminal().map_err(|_| login_error("agy_login_terminal"))?;
    let mut child = command
        .stdin(input)
        .stdout(output)
        .stderr(errors)
        .spawn()
        .map_err(|error| {
            login_error(if error.kind() == io::ErrorKind::NotFound {
                "agy_missing"
            } else {
                "agy_login_unavailable"
            })
        })?;
    // Command owns the parent-side copies of the slave descriptors.
    drop(command);

    let id = uuid::Uuid::new_v4();
    let (send_link, link) = oneshot::channel();
    let (code, receive_code) = oneshot::channel();
    let (send_result, result) = oneshot::channel();
    *state.google_login.slot.lock().await = Some(Attempt { id, code, result });
    let models = state.models.clone();
    tokio::spawn(async move {
        let _workspace = workspace;
        let url = match timeout(Duration::from_secs(20), authorization_url(&terminal)).await {
            Ok(Ok(url)) => url,
            Ok(Err(error)) => {
                let _ = send_link.send(Err(error));
                let _ = child.kill().await;
                return;
            }
            Err(_) => {
                let _ = send_link.send(Err("agy_login_link_timeout"));
                let _ = child.kill().await;
                return;
            }
        };
        if send_link.send(Ok(url)).is_err() {
            let _ = child.kill().await;
            return;
        }
        let outcome = match timeout(LOGIN_LIFETIME, receive_code).await {
            Ok(Ok(code)) => {
                match timeout(Duration::from_secs(35), finish(&terminal, &mut child, code)).await {
                    Ok(result) => result,
                    Err(_) => Err("agy_login_finish_timeout"),
                }
            }
            _ => Err("agy_login_expired"),
        };
        let outcome = match outcome {
            Ok(()) => models
                .activate_account()
                .await
                .map_err(|_| "agy_login_storage"),
            Err(error) => {
                let _ = child.kill().await;
                Err(error)
            }
        };
        drop(permit);
        let _ = send_result.send(outcome);
    });
    let url = link
        .await
        .map_err(|_| login_error("agy_login_unavailable"))?
        .map_err(login_error)?;
    Ok(Json(json!({"id":id.to_string(),"url":url.as_str()})))
}

#[derive(Deserialize)]
pub(super) struct Cancel {
    id: String,
}

pub(super) async fn cancel(
    State(state): State<AdminState>,
    Json(input): Json<Cancel>,
) -> ApiResponse {
    let id = uuid::Uuid::parse_str(&input.id).map_err(|_| login_error("agy_login_expired"))?;
    Ok(Json(
        json!({"cancelled":state.google_login.cancel(id).await}),
    ))
}

impl GoogleLogin {
    async fn cancel(&self, id: uuid::Uuid) -> bool {
        let Some(attempt) = self.slot.lock().await.take_if(|a| a.id == id) else {
            return false;
        };
        // Closing the code channel stops this exact child. Wait for the permit
        // to be released so an immediate new login can acquire it.
        drop(attempt.code);
        timeout(Duration::from_secs(3), attempt.result)
            .await
            .is_ok()
    }
}

#[derive(Deserialize)]
pub(super) struct Complete {
    id: String,
    code: String,
}

pub(super) async fn complete(
    State(state): State<AdminState>,
    Json(input): Json<Complete>,
) -> ApiResponse {
    let id = uuid::Uuid::parse_str(&input.id).map_err(|_| login_error("agy_login_expired"))?;
    let code = input.code.trim();
    if !crate::model_credentials::valid_key(code) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_agy_login_code",
        ));
    }
    let attempt = {
        let mut slot = state.google_login.slot.lock().await;
        if slot.as_ref().is_none_or(|entry| entry.id != id) {
            return Err(login_error("agy_login_expired"));
        }
        slot.take().expect("login ID was just matched")
    };
    attempt
        .code
        .send(code.to_owned())
        .map_err(|_| login_error("agy_login_expired"))?;
    attempt
        .result
        .await
        .map_err(|_| login_error("agy_login_unavailable"))?
        .map_err(login_error)?;
    tracing::info!(event = "model.credentials_updated", provider = "google_acp");
    Ok(Json(json!({"source":"stored_account"})))
}

fn login_error(code: &'static str) -> ApiError {
    ApiError::new(StatusCode::SERVICE_UNAVAILABLE, code)
}

fn ensure_private_directory(path: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let info = path.symlink_metadata()?;
            if info.is_dir() && info.permissions().mode() & 0o077 == 0 {
                Ok(())
            } else {
                Err(io::ErrorKind::PermissionDenied.into())
            }
        }
        Err(error) => Err(error),
    }
}

fn login_terminal() -> io::Result<(AsyncFd<OwnedFd>, Stdio, Stdio, Stdio)> {
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
    rustix::io::fcntl_setfd(&master, rustix::io::FdFlags::CLOEXEC)?;
    grantpt(&master)?;
    unlockpt(&master)?;
    let name = ptsname(&master, Vec::new())?;
    let slave = rustix::fs::open(
        name.as_c_str(),
        OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let mut attributes = tcgetattr(&slave)?;
    attributes
        .local_modes
        .remove(LocalModes::ECHO | LocalModes::ECHONL);
    tcsetattr(&slave, OptionalActions::Now, &attributes)?;
    tcsetwinsize(
        &slave,
        Winsize {
            ws_row: 24,
            ws_col: 120,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )?;
    let slave = File::from(slave);
    rustix::fs::fcntl_setfl(&master, OFlags::NONBLOCK)?;
    // SAFETY: The master is an owned descriptor and remains open and unchanged
    // for the entire registration. Only the slave is shared with the child.
    let terminal = unsafe { AsyncFd::register(master) }.map_err(|error| error.into_parts().1)?;
    Ok((
        terminal,
        slave.try_clone()?.into(),
        slave.try_clone()?.into(),
        slave.into(),
    ))
}

async fn terminal_read(terminal: &AsyncFd<OwnedFd>, buffer: &mut [u8]) -> io::Result<usize> {
    loop {
        let mut ready = terminal.readable().await?;
        if let Ok(result) =
            ready.try_io(|fd| rustix::io::read(fd.get_ref(), &mut *buffer).map_err(Into::into))
        {
            return result;
        }
    }
}

async fn write_code(terminal: &AsyncFd<OwnedFd>, mut code: String) -> io::Result<()> {
    code.push('\n');
    let mut remaining = code.as_bytes();
    while !remaining.is_empty() {
        let mut ready = terminal.writable().await?;
        if let Ok(result) =
            ready.try_io(|fd| rustix::io::write(fd.get_ref(), remaining).map_err(Into::into))
        {
            let count = result?;
            if count == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            remaining = &remaining[count..];
        }
    }
    Ok(())
}

async fn authorization_url(terminal: &AsyncFd<OwnedFd>) -> Result<reqwest::Url, &'static str> {
    let mut output = Vec::new();
    let mut buffer = [0u8; 1024];
    while output.len() < 32 * 1024 {
        let size = terminal_read(terminal, &mut buffer)
            .await
            .map_err(|_| "agy_login_link_missing")?;
        if size == 0 {
            break;
        }
        output.extend_from_slice(&buffer[..size]);
        if let Some(url) = find_url(&String::from_utf8_lossy(&output)) {
            return Ok(url);
        }
    }
    Err("agy_login_link_missing")
}

fn find_url(output: &str) -> Option<reqwest::Url> {
    output.match_indices("https://").find_map(|(start, _)| {
        let candidate = &output[start..];
        let end = candidate.find(|c: char| {
            c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '<' | '>')
        })?;
        let url = reqwest::Url::parse(candidate[..end].trim_end_matches([')', ']'])).ok()?;
        (matches!(
            url.host_str(),
            Some("accounts.google.com" | "antigravity.google")
        ) && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none()
            && url
                .query_pairs()
                .any(|(name, _)| matches!(name.as_ref(), "client_id" | "state" | "code_challenge")))
        .then_some(url)
    })
}

async fn finish(
    terminal: &AsyncFd<OwnedFd>,
    child: &mut tokio::process::Child,
    code: String,
) -> LoginResult {
    write_code(terminal, code)
        .await
        .map_err(|_| "agy_login_rejected")?;
    // Drain terminal output while agy exchanges the authorization code.
    let mut buffer = [0u8; 1024];
    let status = loop {
        tokio::select! {
            status = child.wait() => break status,
            result = terminal_read(terminal, &mut buffer) => {
                if !matches!(result, Ok(1..)) { break child.wait().await; }
            }
        }
    };
    if status.is_ok_and(|status| status.success()) {
        Ok(())
    } else {
        Err("agy_login_rejected")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_the_matching_pending_login_can_be_cancelled() {
        let login = GoogleLogin::default();
        let id = uuid::Uuid::new_v4();
        let permit = login.available.clone().try_acquire_owned().unwrap();
        let (code, receive) = oneshot::channel();
        let (done, result) = oneshot::channel();
        *login.slot.lock().await = Some(Attempt { id, code, result });
        tokio::spawn(async move {
            assert!(receive.await.is_err());
            drop(permit);
            let _ = done.send(Err("agy_login_expired"));
        });
        assert!(!login.cancel(uuid::Uuid::new_v4()).await);
        assert!(login.available.try_acquire().is_err());
        assert!(login.cancel(id).await);
        assert!(login.available.try_acquire().is_ok());
    }

    #[tokio::test]
    async fn terminal_auth_only_exposes_a_google_link_and_accepts_one_code() {
        let (terminal, input, output, errors) = login_terminal().unwrap();
        let mut command = tokio::process::Command::new("sh");
        command
            .args([
                "-c",
                r#"
                test -t 0 && test -t 1 || exit 1
                printf '%s\n' 'https://accounts.google.com.example.com/?state=fake'
                printf '%s\n' 'Authorize at https://accounts.google.com/o/oauth2/v2/auth?state=test'
                IFS= read -r code && test "$code" = '4/test-code'
            "#,
            ])
            .stdin(input)
            .stdout(output)
            .stderr(errors)
            .kill_on_drop(true);
        let mut child = command.spawn().unwrap();
        drop(command);
        let link = timeout(Duration::from_secs(2), authorization_url(&terminal))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(link.host_str(), Some("accounts.google.com"));
        timeout(
            Duration::from_secs(2),
            finish(&terminal, &mut child, "4/test-code".into()),
        )
        .await
        .unwrap()
        .unwrap();
    }
}
