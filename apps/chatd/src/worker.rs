use chat_core::{
    config::Config,
    inbox::Inbox,
    turn::{TurnOutcome, run_with_dispatch},
};
use rig_driver::RigDriver;
use std::time::Duration;
use tokio::{
    sync::watch,
    time::{Instant, sleep, timeout},
};

pub async fn run(
    inbox: Inbox,
    gateway: crate::gateway::Gateway,
    settings: watch::Receiver<Config>,
) {
    let mut last_proactive = Instant::now();
    loop {
        let config = settings.borrow().clone();
        if !config.model.name.trim().is_empty() {
            match step(&inbox, &gateway, &config, &mut last_proactive).await {
                Ok(TurnOutcome::Silent) => {
                    tracing::info!(event = "turn.finished", outcome = "silent")
                }
                Ok(TurnOutcome::ActionRecorded) => {
                    tracing::info!(event = "turn.finished", outcome = "action_recorded")
                }
                Ok(TurnOutcome::Idle | TurnOutcome::BudgetExhausted) => {}
                Err(reason) => {
                    tracing::warn!(event = "turn.failed", %reason, "turn deferred");
                    sleep(Duration::from_secs(30)).await;
                }
            }
        }
        sleep(Duration::from_millis(250)).await;
    }
}

async fn step(
    inbox: &Inbox,
    gateway: &crate::gateway::Gateway,
    config: &Config,
    last_proactive: &mut Instant,
) -> Result<TurnOutcome, String> {
    let driver = RigDriver::from_settings(&config.model)?;
    let interval = Duration::from_secs(config.attention.background_check_interval_secs);
    let proactive_due = last_proactive.elapsed() >= interval;
    if proactive_due {
        *last_proactive = Instant::now();
    }
    let day = time::OffsetDateTime::now_utc().date().to_string();
    timeout(
        Duration::from_secs(30),
        run_with_dispatch(
            inbox,
            &driver,
            &config.budget,
            &day,
            proactive_due,
            |action| gateway.dispatch(action),
        ),
    )
    .await
    .map_err(|_| "model processing timed out".to_owned())?
}
