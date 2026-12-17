pub use kira_protocol::authorization::{Authorization, Check, Decision};
use tokio::sync::oneshot;
use uuid::Uuid;

pub struct Query {
    pub id: Uuid,
    pub check: Check,
    pub reply: oneshot::Sender<Decision>,
}
