use std::path::Path;
use tracing_appender::{
    non_blocking::WorkerGuard,
    rolling::{RollingFileAppender, Rotation},
};
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, reload, util::SubscriberInitExt};

type FilterHandle = reload::Handle<EnvFilter, tracing_subscriber::Registry>;

pub struct Logging {
    _guard: WorkerGuard,
    filter: FilterHandle,
}

impl Logging {
    pub fn start(
        directory: &Path,
        settings: &chat_core::config::Logging,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        std::fs::create_dir_all(directory)?;
        let file = RollingFileAppender::builder()
            .rotation(Rotation::DAILY)
            .filename_prefix("chatd")
            .filename_suffix("jsonl")
            .max_log_files(settings.keep_daily_files)
            .build(directory)?;
        let (writer, guard) = tracing_appender::non_blocking::NonBlockingBuilder::default()
            .buffered_lines_limit(2048)
            .finish(file);
        let (layer, filter) = reload::Layer::new(EnvFilter::try_new(&settings.level)?);
        tracing_subscriber::registry()
            .with(layer)
            .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
            .with(tracing_subscriber::fmt::layer().json().with_writer(writer))
            .try_init()?;
        Ok(Self {
            _guard: guard,
            filter,
        })
    }

    pub fn update_level(&self, level: &str) -> Result<(), Box<dyn std::error::Error>> {
        self.filter.reload(EnvFilter::try_new(level)?)?;
        Ok(())
    }
}
