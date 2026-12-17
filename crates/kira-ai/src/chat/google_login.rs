use rustix::{
    fd::OwnedFd,
    fs::{Mode, OFlags},
    pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt},
    termios::{LocalModes, OptionalActions, Winsize, tcgetattr, tcsetattr, tcsetwinsize},
};
use std::{
    fs::{DirBuilder, File},
    future::Future,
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
use url::Url;
use uuid::Uuid;

const LOGIN_LIFETIME: Duration = Duration::from_secs(300);
type LoginResult = Result<(), &'static str>;

pub struct GoogleLogin {
    slot: Mutex<Option<Attempt>>,
    available: Arc<Semaphore>,
}

struct Attempt {
    id: Uuid,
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

impl GoogleLogin {
    pub async fn start<F, Fut>(
        &self,
        home: &Path,
        on_authenticated: F,
    ) -> Result<(Uuid, String), &'static str>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), ()>> + Send,
    {
        let permit = self
            .available
            .clone()
            .try_acquire_owned()
            .map_err(|_| "agy_login_in_progress")?;
        ensure_private_directory(home).map_err(|_| "agy_login_storage")?;
        let workspace = tempfile::tempdir().map_err(|_| "agy_login_unavailable")?;
        let mut command = super::discovery::google_acp_login_command(home, workspace.path())
            .map_err(|_| "agy_login_unavailable")?;
        let (terminal, input, output, errors) =
            login_terminal().map_err(|_| "agy_login_terminal")?;
        let mut child = command
            .stdin(input)
            .stdout(output)
            .stderr(errors)
            .spawn()
            .map_err(|error| {
                if error.kind() == io::ErrorKind::NotFound {
                    "agy_missing"
                } else {
                    "agy_login_unavailable"
                }
            })?;
        // Command owns the parent-side copies of the slave descriptors.
        drop(command);

        let id = Uuid::new_v4();
        let (send_link, link) = oneshot::channel();
        let (code, receive_code) = oneshot::channel();
        let (send_result, result) = oneshot::channel();
        *self.slot.lock().await = Some(Attempt { id, code, result });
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
                    match timeout(Duration::from_secs(35), finish(&terminal, &mut child, code))
                        .await
                    {
                        Ok(result) => result,
                        Err(_) => Err("agy_login_finish_timeout"),
                    }
                }
                _ => Err("agy_login_expired"),
            };
            let outcome = match outcome {
                Ok(()) => on_authenticated().await.map_err(|()| "agy_login_storage"),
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
            .map_err(|_| "agy_login_unavailable")?
            .map_err(|e| e)?;
        Ok((id, url.to_string()))
    }

    pub async fn cancel(&self, id: Uuid) -> bool {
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

    pub async fn complete(&self, id: Uuid, code: String) -> Result<(), &'static str> {
        let attempt = {
            let mut slot = self.slot.lock().await;
            if slot.as_ref().is_none_or(|entry| entry.id != id) {
                return Err("agy_login_expired");
            }
            slot.take().expect("login ID was just matched")
        };
        attempt.code.send(code).map_err(|_| "agy_login_expired")?;
        attempt
            .result
            .await
            .map_err(|_| "agy_login_unavailable")?
    }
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

async fn authorization_url(terminal: &AsyncFd<OwnedFd>) -> Result<Url, &'static str> {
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

fn find_url(output: &str) -> Option<Url> {
    output.match_indices("https://").find_map(|(start, _)| {
        let candidate = &output[start..];
        let end = candidate.find(|c: char| {
            c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '<' | '>')
        })?;
        let url = Url::parse(candidate[..end].trim_end_matches([')', ']'])).ok()?;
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
        let id = Uuid::new_v4();
        let permit = login.available.clone().try_acquire_owned().unwrap();
        let (code, receive) = oneshot::channel();
        let (done, result) = oneshot::channel();
        *login.slot.lock().await = Some(Attempt { id, code, result });
        tokio::spawn(async move {
            assert!(receive.await.is_err());
            drop(permit);
            let _ = done.send(Err("agy_login_expired"));
        });
        assert!(!login.cancel(Uuid::new_v4()).await);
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
