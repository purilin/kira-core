pub mod bootstrap;
pub mod cli;
pub mod config_watch;
pub mod logging;
pub mod paths;

pub type AppResult<T> = Result<T, Box<dyn std::error::Error>>;

pub async fn run() -> AppResult<()> {
    cli::run().await
}
