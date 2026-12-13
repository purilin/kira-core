use super::*;
use chat_core::inbox::life::{Change, Routine, local, target_date};

#[derive(Deserialize)]
pub(super) struct DateQuery {
    day: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    revision: i64,
    routine: Routine,
}

fn zone(state: &AdminState) -> String {
    state.active.borrow().0.social_contact.timezone.clone()
}
pub(super) async fn get(
    State(state): State<AdminState>,
    Query(q): Query<DateQuery>,
) -> ApiResponse {
    let zone = zone(&state);
    let now = now_ms();
    let (today, clock) = local(now, &zone);
    let date = target_date(q.day.as_deref().unwrap_or("today"), today)
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "bad_date"))?;
    let (revision, routine) = state.inbox.routine().await.map_err(ApiError::internal)?;
    let day = state
        .inbox
        .life_day(date, today)
        .await
        .map_err(ApiError::internal)?;
    let timeline = state
        .inbox
        .life_timeline(date, &zone, now_ms())
        .await
        .map_err(ApiError::internal)?;
    let current_slot = day
        .as_ref()
        .filter(|_| routine.enabled && date == today)
        .map(|d| d.current_slot(&clock));
    let global = state.active.borrow().0.memory.cross_conversation_search;
    let recent = if let Some(d) = day.as_ref().filter(|_| global && current_slot.is_some()) {
        state
            .inbox
            .schedule_activity(d, now, &zone)
            .await
            .map_err(ApiError::internal)?
    } else {
        None
    };
    Ok(Json(
        json!({"recent_activity":recent,"timeline":timeline,"zone":zone,"today":today.to_string(),"clock":clock,"selected":date.to_string(),"day":day,"current_slot":current_slot,"revision":revision,"routine":routine,"defaults":Routine::default()}),
    ))
}
fn saved(changed: bool) -> ApiResponse {
    if changed {
        Ok(Json(json!({"saved":true})))
    } else {
        Err(ApiError::new(StatusCode::CONFLICT, "schedule_changed"))
    }
}
pub(super) async fn save(State(state): State<AdminState>, Json(q): Json<Settings>) -> ApiResponse {
    if !q.routine.valid() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid_routine"));
    }
    let (today, clock) = local(now_ms(), &zone(&state));
    saved(
        state
            .inbox
            .save_routine(q.revision, &q.routine, today, &clock)
            .await
            .map_err(ApiError::internal)?,
    )
}
pub(super) async fn change(State(state): State<AdminState>, Json(q): Json<Change>) -> ApiResponse {
    saved(
        state
            .inbox
            .change_activity(&q, now_ms(), &zone(&state))
            .await
            .map_err(ApiError::internal)?,
    )
}
