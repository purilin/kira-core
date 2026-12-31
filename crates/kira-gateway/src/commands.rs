//! Host-provided built-in command trait decoupled from gateway transport.

use kira_protocol::{CommandError, CommandSpec, Role};
use serde_json::Value;
use std::{future::Future, pin::Pin};

/// Boxed async future type used by [`CommandHandler`] without requiring `async-trait`.
pub type CommandFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Authenticated invocation context passed to a [`CommandHandler`].
#[derive(Clone, Debug)]
pub struct CommandContext {
    pub client_id: String,
    pub account: Option<String>,
    pub conversation: Option<String>,
    pub actor: Option<String>,
    pub role: Option<Role>,
}

/// Successful output from a built-in host command.
#[derive(Clone, Debug)]
pub struct CommandOutput {
    pub summary: Option<String>,
    pub data: Value,
}

/// Host-side registry and executor for protocol-level built-in commands.
pub trait CommandHandler: Send + Sync {
    /// Returns the built-in command specifications advertised in `hello_ack.commands`.
    fn specs(&self) -> Vec<CommandSpec>;

    /// Executes a built-in command after gateway authentication and role checks succeed.
    fn execute<'a>(
        &'a self,
        ctx: CommandContext,
        command: &'a str,
        args: Value,
    ) -> CommandFuture<'a, Result<CommandOutput, CommandError>>;
}
