use super::*;
use crate::config::Budget;

pub struct Planning {
    pub(super) day: Day,
    pub input: Value,
}

impl Inbox {
    pub async fn claim_planning(
        &self,
        ms: i64,
        zone: &str,
        utc: &str,
        budget: &Budget,
    ) -> Result<Option<Planning>, Error> {
        let (rev, routine) = self.routine().await?;
        if !routine.enabled || !routine.autonomous || budget.total_cloud_calls_per_day < 2 {
            return Ok(None);
        }
        let (date, clock) = local(ms, zone);
        let Some(day) = self.life_day(date, date).await? else {
            return Ok(None);
        };
        if day.planner != "local" {
            return Ok(None);
        }
        let candidates: Vec<_> = day
            .plan
            .iter()
            .enumerate()
            .filter(|(_, e)| !e.edited && e.slot.start > clock && e.slot.activities.len() > 1)
            .map(|(i, e)| json!({"slot":i,"start":e.slot.start,"choices":e.slot.activities}))
            .collect();
        if candidates.is_empty() {
            return Ok(None);
        }
        let yesterday = self
            .life_day(date.yesterday().map_err(|_| invalid())?, date)
            .await?
            .map(|d| (0..d.plan.len()).map(|i| d.item(i)).collect::<Vec<_>>());
        let mut tx = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let claim = sqlx::query(
            "UPDATE life_days SET planner='fallback' WHERE day=? AND revision=? AND planner='local'
            AND EXISTS(SELECT 1 FROM life_settings WHERE revision=?)",
        )
        .bind(&day.day)
        .bind(day.revision)
        .bind(rev)
        .execute(&mut *tx)
        .await?;
        let reserved = Budget {
            total_cloud_calls_per_day: budget.total_cloud_calls_per_day - 1,
            proactive_cloud_calls_per_day: 0,
        };
        if claim.rows_affected() == 0
            || !Self::reserve_cloud_call_on(&mut tx, utc, false, &reserved).await?
        {
            return Ok(None);
        }
        tx.commit().await?;
        let input = json!({"date":day.day,"yesterday_plan":yesterday,"candidates":candidates});
        Ok(Some(Planning { day, input }))
    }

    pub async fn complete_planning(
        &self,
        mut request: Planning,
        choices: Vec<(usize, usize)>,
        ms: i64,
        zone: &str,
    ) -> Result<bool, Error> {
        let (today, now) = local(ms, zone);
        let day = &mut request.day;
        if day.day != today.to_string() || choices.is_empty() || choices.len() > day.plan.len() {
            return Ok(false);
        }
        let mut seen = std::collections::HashSet::new();
        for (index, choice) in choices {
            let Some(entry) = day.plan.get_mut(index) else {
                return Ok(false);
            };
            if !seen.insert(index)
                || entry.edited
                || entry.slot.start <= now
                || choice >= entry.slot.activities.len()
                || entry.slot.activities.len() < 2
            {
                return Ok(false);
            }
            entry.choice = choice;
            entry.original = choice;
        }
        Ok(sqlx::query("UPDATE life_days SET plan=?,revision=revision+1,planner='model' WHERE day=? AND revision=? AND planner='fallback'")
            .bind(encode(&day.plan)?).bind(&day.day).bind(day.revision).execute(&self.0).await?.rows_affected()==1)
    }
}
