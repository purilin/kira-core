//! A shared fictional routine. Calendar entries never count as successful actions.
mod continuity;
mod planner;
use super::Inbox;
use crate::{context::HistoryItem, model::resolve_timezone};
use jiff::{Timestamp, civil::Date};
pub use planner::Planning;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Error, SqliteConnection};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Routine {
    pub enabled: bool,
    pub autonomous: bool,
    pub jitter: u8,
    pub slots: Vec<Slot>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Slot {
    pub start: String,
    pub mode: Mode,
    pub activities: Vec<String>,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Sleep,
    Free,
    Focus,
    Meal,
}

impl Default for Routine {
    fn default() -> Self {
        use Mode::*;
        let slots = [
            ("00:00", Sleep, "睡觉"),
            ("07:40", Meal, "起床吃早饭|洗漱，准备早餐"),
            ("08:40", Free, "翻翻小说|听音乐|随便逛逛"),
            ("10:20", Focus, "练习画画|读书|学点新东西"),
            ("12:10", Meal, "午饭时间"),
            ("13:00", Free, "午休|听歌放松"),
            ("14:10", Focus, "整理灵感|练习画画|继续阅读"),
            ("16:30", Free, "休息一会儿|挑歌听|发呆"),
            ("18:20", Meal, "晚饭时间"),
            ("19:10", Free, "看动画|读小说|随便聊聊"),
            ("22:30", Free, "准备休息|睡前听音乐"),
            ("23:40", Sleep, "睡觉"),
        ]
        .into_iter()
        .map(|(start, mode, options)| Slot {
            start: start.into(),
            mode,
            activities: options.split('|').map(String::from).collect(),
        })
        .collect();
        Self {
            enabled: true,
            autonomous: false,
            jitter: 10,
            slots,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Entry {
    #[serde(flatten)]
    slot: Slot,
    choice: usize,
    original: usize,
    edited: bool,
}
#[derive(Debug, Serialize)]
pub struct Day {
    pub day: String,
    pub revision: i64,
    pub planner: String,
    plan: Vec<Entry>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub day: String,
    pub revision: i64,
    pub slot: usize,
    pub choice: i32,
}

pub fn local(ms: i64, zone: &str) -> (Date, String) {
    let now = Timestamp::from_millisecond(ms)
        .unwrap_or_else(|_| Timestamp::now())
        .to_zoned(resolve_timezone(zone));
    (now.date(), format!("{:02}:{:02}", now.hour(), now.minute()))
}
fn minute(s: &str) -> Option<i32> {
    let (h, m) = s.split_once(':')?;
    if h.len() != 2 || m.len() != 2 || !h.bytes().chain(m.bytes()).all(|c| c.is_ascii_digit()) {
        return None;
    }
    let h = h.parse::<i32>().ok()?;
    let m = m.parse::<i32>().ok()?;
    (h < 24 && m < 60).then_some(h * 60 + m)
}

impl Routine {
    pub fn valid(&self) -> bool {
        if self.jitter > 30 || !(1..=24).contains(&self.slots.len()) {
            return false;
        }
        let mut prev = -1;
        self.slots.iter().enumerate().all(|(i, s)| {
            let Some(at) = minute(&s.start) else {
                return false;
            };
            let valid = if i == 0 { at == 0 } else { at > prev };
            prev = at;
            valid
                && (1..=8).contains(&s.activities.len())
                && s.activities.iter().all(|a| {
                    !a.trim().is_empty() && a.chars().count() <= 48 && !a.contains(char::is_control)
                })
        })
    }
    fn generate(&self, date: Date) -> Vec<Entry> {
        let seed = i64::from(date.year()) * 367 + i64::from(date.day_of_year());
        self.slots
            .iter()
            .enumerate()
            .map(|(i, s)| {
                // Stable across restarts even if the process loses power before the first insert.
                let random = ((seed as u64)
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(i as u64 * 9857))
                .rotate_left(19);
                let mut slot = s.clone();
                if i > 0
                    && let (Some(at), Some(prev)) =
                        (minute(&s.start), minute(&self.slots[i - 1].start))
                {
                    let next = self
                        .slots
                        .get(i + 1)
                        .and_then(|n| minute(&n.start))
                        .unwrap_or(1440);
                    let d = i32::from(self.jitter)
                        .min((at - prev - 1) / 2)
                        .min((next - at - 1) / 2)
                        .max(0);
                    let actual = (at + (random % ((2 * d + 1) as u64)) as i32 - d).clamp(0, 1439);
                    slot.start = format!("{:02}:{:02}", actual / 60, actual % 60);
                }
                let choice = if s.activities.is_empty() {
                    0
                } else {
                    (random >> 24) as usize % s.activities.len()
                };
                Entry {
                    slot,
                    choice,
                    original: choice,
                    edited: false,
                }
            })
            .collect()
    }
}

impl Day {
    fn index(&self, clock: &str) -> usize {
        self.plan
            .partition_point(|e| e.slot.start.as_str() <= clock)
            .saturating_sub(1)
    }
    fn item(&self, i: usize) -> Value {
        let e = &self.plan[i];
        json!({"start":e.slot.start,"mode":e.slot.mode,"activity":e.slot.activities[e.choice]})
    }
    pub fn mode(&self, clock: &str) -> Mode {
        self.plan[self.index(clock)].slot.mode
    }
    fn brief(&self, clock: &str) -> Value {
        let i = self.index(clock);
        let mut data = json!({"date":self.day,"current":self.item(i)});
        if i > 0 {
            data["previous"] = self.item(i - 1);
        }
        if i + 1 < self.plan.len() {
            data["next"] = self.item(i + 1);
        }
        data
    }
}
fn invalid() -> Error {
    Error::Protocol("invalid daily schedule".into())
}
fn encode<T: Serialize>(v: &T) -> Result<String, Error> {
    serde_json::to_string(v).map_err(|_| invalid())
}
fn decode(row: (String, i64, String, String)) -> Result<Day, Error> {
    let (day, revision, planner, raw) = row;
    let plan: Vec<Entry> = serde_json::from_str(&raw).map_err(|_| invalid())?;
    if plan.is_empty()
        || plan
            .iter()
            .any(|e| e.choice >= e.slot.activities.len() || e.original >= e.slot.activities.len())
    {
        return Err(invalid());
    }
    Ok(Day {
        day,
        revision,
        planner,
        plan,
    })
}
const SELECT: &str = "SELECT day,revision,planner,plan FROM life_days WHERE day=?";

impl Inbox {
    pub async fn routine(&self) -> Result<(i64, Routine), Error> {
        let (rev, raw): (i64, Option<String>) =
            sqlx::query_as("SELECT revision,settings FROM life_settings WHERE singleton=1")
                .fetch_one(&self.0)
                .await?;
        let settings: Routine = raw
            .map(|raw| serde_json::from_str(&raw))
            .transpose()
            .map_err(|_| invalid())?
            .unwrap_or_default();
        if !settings.valid() {
            return Err(invalid());
        }
        Ok((rev, settings))
    }
    pub async fn save_routine(
        &self,
        revision: i64,
        routine: &Routine,
        today: Date,
        clock: &str,
    ) -> Result<bool, Error> {
        if !routine.valid() {
            return Err(invalid());
        }
        let mut tx = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let updated=sqlx::query("UPDATE life_settings SET revision=revision+1,settings=? WHERE singleton=1 AND revision=?")
            .bind(encode(routine)?).bind(revision).execute(&mut *tx).await?;
        if updated.rows_affected() == 0 {
            return Ok(false);
        }
        for date in [today, today.tomorrow().map_err(|_| invalid())?] {
            let Some(row) = sqlx::query_as(SELECT)
                .bind(date.to_string())
                .fetch_optional(&mut *tx)
                .await?
            else {
                continue;
            };
            let old = decode(row)?;
            let mut plan = routine.generate(date);
            for entry in &mut plan {
                if let Some(prev) = old.plan.iter().find(|p| {
                    p.slot.start == entry.slot.start
                        && p.slot.mode == entry.slot.mode
                        && p.slot.activities == entry.slot.activities
                }) {
                    *entry = prev.clone();
                }
            }
            if date == today {
                let boundary = plan[plan
                    .partition_point(|e| e.slot.start.as_str() <= clock)
                    .saturating_sub(1)]
                .slot
                .start
                .clone();
                let mut past: Vec<_> = old
                    .plan
                    .into_iter()
                    .take_while(|e| e.slot.start < boundary)
                    .collect();
                past.extend(plan.into_iter().filter(|e| e.slot.start >= boundary));
                plan = past;
            }
            sqlx::query("UPDATE life_days SET revision=revision+1,plan=? WHERE day=?")
                .bind(encode(&plan)?)
                .bind(date.to_string())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    pub async fn life_day(&self, date: Date, today: Date) -> Result<Option<Day>, Error> {
        let day = date.to_string();
        if let Some(row) = sqlx::query_as(SELECT)
            .bind(&day)
            .fetch_optional(&self.0)
            .await?
        {
            return decode(row).map(Some);
        }
        if date != today && Some(date) != today.tomorrow().ok() {
            return Ok(None);
        }
        let (rev, routine) = self.routine().await?;
        if !routine.enabled {
            return Ok(None);
        }
        let mut tx = self.0.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("INSERT OR IGNORE INTO life_days(day,plan) SELECT ?,? FROM life_settings WHERE singleton=1 AND revision=?")
            .bind(&day).bind(encode(&routine.generate(date))?).bind(rev).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM life_days WHERE day<date(?,'-30 days')")
            .bind(today.to_string())
            .execute(&mut *tx)
            .await?;
        let row = sqlx::query_as(SELECT)
            .bind(day)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        row.map(decode).transpose()
    }

    pub async fn life_now(&self, ms: i64, zone: &str) -> Result<Option<(Day, String)>, Error> {
        let (date, clock) = local(ms, zone);
        let row:Option<(String,i64,String,String)>=sqlx::query_as("SELECT day,d.revision,planner,plan FROM life_days d JOIN life_settings s ON s.singleton=1 WHERE d.day=? AND coalesce(json_extract(s.settings,'$.enabled'),1)")
            .bind(date.to_string()).fetch_optional(&self.0).await?;
        if let Some(row) = row {
            return Ok(Some((decode(row)?, clock)));
        }
        if !self.routine().await?.1.enabled {
            return Ok(None);
        }
        Ok(self.life_day(date, date).await?.map(|d| (d, clock)))
    }

    pub(crate) async fn life_context(
        &self,
        ms: i64,
        zone: &str,
        global: bool,
        deps: &mut super::MemoryDependencies,
    ) -> Option<HistoryItem> {
        match self.life_now(ms, zone).await {
            Ok(Some((day, clock))) => Some(HistoryItem {
                role: "daily_schedule",
                content: {
                    let mut value = day.brief(&clock);
                    let entry = &day.plan[day.index(&clock)];
                    let mode = entry.slot.mode;
                    let working=global && !entry.edited && matches!(mode,Mode::Free|Mode::Focus)
                        && sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM current_intentions WHERE status='running' AND due_ms>? AND kind NOT IN ('watch','feed'))").bind(ms).fetch_one(&self.0).await.unwrap_or(false);
                    value["availability"] = json!(match mode {
                        Mode::Sleep | Mode::Meal => "resting",
                        _ if working => "occupied",
                        Mode::Focus => "focused",
                        _ => "available",
                    });
                    if global {
                        match self.activity_context(&day, ms, zone, deps).await {
                            Ok(Some(hint)) => value["recent_activity"] = hint,
                            Ok(None) => (),
                            Err(err) => {
                                tracing::warn!(event="schedule.activity_unavailable",error=%err)
                            }
                        }
                    }
                    value
                },
            }),
            Ok(None) => None,
            Err(e) => {
                tracing::warn!(event="schedule.unavailable",error=%e);
                None
            }
        }
    }

    pub async fn change_activity(
        &self,
        change: &Change,
        ms: i64,
        zone: &str,
    ) -> Result<bool, Error> {
        let mut tx = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let ok = Self::apply_activity(&mut tx, change, ms, zone, false)
            .await?
            .is_some();
        tx.commit().await?;
        Ok(ok)
    }
    pub(crate) async fn apply_activity(
        conn: &mut SqliteConnection,
        c: &Change,
        ms: i64,
        zone: &str,
        current_only: bool,
    ) -> Result<Option<Value>, Error> {
        let (today, clock) = local(ms, zone);
        let current = c.day == today.to_string();
        if !current && !today.tomorrow().is_ok_and(|date| date.to_string() == c.day) {
            return Ok(None);
        }
        let Some(row) = sqlx::query_as(SELECT)
            .bind(&c.day)
            .fetch_optional(&mut *conn)
            .await?
        else {
            return Ok(None);
        };
        let mut day = decode(row)?;
        if c.revision != day.revision
            || (current && c.slot < day.index(&clock))
            || (current_only && (!current || c.slot != day.index(&clock)))
        {
            return Ok(None);
        }
        let Some(e) = day.plan.get_mut(c.slot) else {
            return Ok(None);
        };
        if c.choice == -1 {
            e.choice = e.original;
            e.edited = false;
        } else if (c.choice as usize) < e.slot.activities.len() {
            e.choice = c.choice as usize;
            e.edited = true;
        } else {
            return Ok(None);
        }
        let changed=sqlx::query("UPDATE life_days SET plan=?,revision=revision+1 WHERE day=? AND revision=? AND (SELECT coalesce(json_extract(settings,'$.enabled'),1) FROM life_settings)")
            .bind(encode(&day.plan)?).bind(&day.day).bind(c.revision).execute(conn).await?;
        Ok((changed.rows_affected() == 1)
            .then(|| json!({"activity":day.item(c.slot),"revision":c.revision+1})))
    }
}

pub(crate) fn tools() -> [crate::catalog::OfferedTool; 3] {
    use crate::catalog::OfferedTool;
    let change = json!({"type":"object","properties":{"day":{"type":"string"},"revision":{"type":"integer"},"slot":{"type":"integer"},"choice":{"type":"integer"}},"required":["day","revision","slot","choice"],"additionalProperties":false});
    [
        OfferedTool{name:"schedule_read".into(),description:"查看自己的虚拟日程。day 为 today、tomorrow 或 YYYY-MM-DD，返回时段编号、活动候选和版本。计划不代表真实行为。".into(),schema:json!({"type":"object","properties":{"day":{"type":"string"}},"additionalProperties":false})},
        OfferedTool{name:"schedule_plan".into(),description:"先用 schedule_read。自主调整今天或明天尚未结束的一个时段，choice 是候选下标，从 0 开始，-1 取消调整。不可用于约定或发送提醒。".into(),schema:change.clone()},
        OfferedTool{name:"activity_change".into(),description:"先用 schedule_read。临时切换当前时段的虚拟活动，choice 为候选下标，从 0 开始，-1 恢复。".into(),schema:change}
    ]
}

impl Day {
    pub fn current_slot(&self, clock: &str) -> usize {
        self.index(clock)
    }
    pub fn choices(&self) -> Value {
        let entries:Vec<_>=self.plan.iter().enumerate().map(|(slot,e)|json!({"slot":slot,"start":e.slot.start,"choices":e.slot.activities,"choice":e.choice})).collect();
        json!({"day":self.day,"revision":self.revision,"slots":entries})
    }
}

pub fn target_date(day: &str, today: Date) -> Option<Date> {
    match day {
        "today" => Some(today),
        "tomorrow" => today.tomorrow().ok(),
        "yesterday" => today.yesterday().ok(),
        _ => day
            .parse::<Date>()
            .ok()
            .filter(|date| date.to_string() == day),
    }
}
pub(crate) fn is_tool(name: &str) -> bool {
    matches!(name, "schedule_read" | "schedule_plan" | "activity_change")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn stable_days_and_optimistic_edits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("life.db");
        let db = Inbox::open(&path).await.unwrap();
        let ms = 17 * 3600000;
        let zone = "Asia/Shanghai";
        let (date, clock) = local(ms, zone);
        assert_eq!(date.to_string(), "1970-01-02");
        let (day, now) = db.life_now(ms, zone).await.unwrap().unwrap();
        assert_eq!(day.mode(&now), Mode::Sleep);
        let change = Change {
            day: day.day.clone(),
            revision: day.revision,
            slot: 1,
            choice: 1,
        };
        assert!(db.change_activity(&change, ms, zone).await.unwrap());
        assert!(!db.change_activity(&change, ms, zone).await.unwrap());
        drop(db);
        let db = Inbox::open(&path).await.unwrap();
        let day = db.life_now(ms, zone).await.unwrap().unwrap().0;
        assert_eq!(day.plan[1].choice, 1);
        let (rev, mut routine) = db.routine().await.unwrap();
        routine.autonomous = true;
        assert!(db.save_routine(rev, &routine, date, &clock).await.unwrap());
        let budget = crate::config::Budget {
            total_cloud_calls_per_day: 5,
            proactive_cloud_calls_per_day: 0,
        };
        let claim = db
            .claim_planning(ms, zone, "1970-01-01", &budget)
            .await
            .unwrap()
            .unwrap();
        assert!(
            db.claim_planning(ms, zone, "1970-01-01", &budget)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            db.complete_planning(claim, vec![(2, 1)], ms, zone)
                .await
                .unwrap()
        );
        let day = db.life_now(ms, zone).await.unwrap().unwrap().0;
        assert_eq!(day.planner, "model");
        assert_eq!(day.plan[2].choice, 1);
        assert!(day.plan[1].edited);
        routine.enabled = false;
        assert!(
            db.save_routine(rev + 1, &routine, date, &clock)
                .await
                .unwrap()
        );
        assert!(db.life_now(ms, zone).await.unwrap().is_none());
        assert!(!db.save_routine(rev, &routine, date, &clock).await.unwrap());
    }
    #[test]
    fn validate_and_keep_slots_ordered() {
        let mut r = Routine {
            jitter: 30,
            ..Default::default()
        };
        r.slots[1].start = "00:01".into();
        assert!(r.valid());
        assert!(
            r.generate(local(0, "UTC").0)
                .windows(2)
                .all(|w| w[0].slot.start < w[1].slot.start)
        );
        r.slots[1].start = "00:00".into();
        assert!(!r.valid());
    }
}
