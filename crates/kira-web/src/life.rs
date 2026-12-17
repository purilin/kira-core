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

pub(super) async fn behavior(
    State(state): State<AdminState>,
    Query(q): Query<IntentQuery>,
) -> ApiResponse {
    let _permit = state
        .report_reads
        .acquire()
        .await
        .map_err(ApiError::internal)?;
    let mut data = if q.id.is_some() {
        state.inbox.read_intents(None, q.id, now_ms()).await
    } else {
        state.inbox.behavior_overview(now_ms()).await
    }
    .map_err(ApiError::internal)?;
    let cfg = state.active.borrow();
    data["enabled"] = json!(cfg.0.tools.background_tasks);
    data["search"] = json!(cfg.0.tools.web_search_enabled && state.models.search().is_some());
    data["network"] = json!(cfg.0.tools.web_browse && cfg.0.tools.web_fetch_enabled);
    data["allowance"] = json!(cfg.0.budget.proactive_cloud_calls_per_day);
    data["total_limit"] = json!(cfg.0.budget.total_cloud_calls_per_day);
    Ok(Json(data))
}
#[derive(Deserialize)]
pub(super) struct IntentQuery {
    id: Option<i64>,
}
pub(super) async fn manage(
    State(state): State<AdminState>,
    Json(change): Json<chat_core::inbox::behavior::Change>,
) -> ApiResponse {
    state
        .inbox
        .change_intent(None, &change, now_ms())
        .await
        .map(Json)
        .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "invalid_or_unavailable_intent"))
}
#[derive(Deserialize)]
pub(super) struct Preference {
    label: String,
    affinity: i64,
}
pub(super) async fn preference(
    State(state): State<AdminState>,
    Json(update): Json<Preference>,
) -> ApiResponse {
    state
        .inbox
        .set_affinity(&update.label, update.affinity)
        .await
        .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "invalid_preference"))?;
    saved(true)
}
