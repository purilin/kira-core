//! External adapter credentials. The database only receives SHA-256 digests.
use crate::digest;
use chat_core::inbox::Inbox;
use uuid::Uuid;

pub(crate) const WEB_LABEL: &str = "Kira Web";

pub(crate) enum IssueError {
    InvalidLabel,
    Duplicate,
    Storage,
}

impl std::fmt::Display for IssueError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidLabel => "invalid or reserved client label",
            Self::Duplicate => "client label already exists",
            Self::Storage => "unable to save client",
        })
    }
}

pub(crate) fn token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

pub(crate) async fn issue(inbox: &Inbox, label: &str) -> Result<(String, String), IssueError> {
    if label.trim().is_empty()
        || label.chars().count() > 80
        || label.chars().any(char::is_control)
        || label.trim().eq_ignore_ascii_case(WEB_LABEL)
    {
        return Err(IssueError::InvalidLabel);
    }
    let id = Uuid::new_v4().to_string();
    let secret = token();
    inbox
        .issue(&id, label, &digest(&secret))
        .await
        .map_err(|error| {
            if error
                .as_database_error()
                .is_some_and(|db| db.is_unique_violation())
            {
                IssueError::Duplicate
            } else {
                IssueError::Storage
            }
        })?;
    Ok((id, secret))
}
