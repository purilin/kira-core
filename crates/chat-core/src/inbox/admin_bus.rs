//! In-memory ring buffer + broadcast channel for real-time admin UI notifications.
//!
//! Replaces the 6 SQLite triggers on `admin_events` so core chat writes incur
//! zero extra SQLite write amplification and SSE consumers wake immediately
//! without 500ms database polling.

use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::broadcast;

const MAX_EVENTS: usize = 1024;
const BROADCAST_CAPACITY: usize = 256;

#[derive(Clone, Debug)]
struct AdminEvent {
    id: i64,
    kind: String,
    object_id: Option<i64>,
    state: String,
    recorded_ms: i64,
}

struct Buffer {
    next_id: i64,
    latest_id: i64,
    events: VecDeque<AdminEvent>,
}

impl Default for Buffer {
    fn default() -> Self {
        Self {
            next_id: 1,
            latest_id: 0,
            events: VecDeque::with_capacity(64),
        }
    }
}

pub(crate) struct AdminEventBus {
    capacity: usize,
    buffer: Mutex<Buffer>,
    notify: broadcast::Sender<i64>,
}

impl Default for AdminEventBus {
    fn default() -> Self {
        Self::with_capacity(MAX_EVENTS)
    }
}

impl AdminEventBus {
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        let (notify, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            capacity: capacity.max(1),
            buffer: Mutex::new(Buffer::default()),
            notify,
        }
    }

    pub(crate) fn push(&self, kind: &str, object_id: Option<i64>, state: &str) -> i64 {
        let recorded_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let id = {
            let mut guard = self.buffer.lock().unwrap_or_else(|e| e.into_inner());
            let id = guard.next_id;
            guard.next_id += 1;
            guard.latest_id = id;
            if guard.events.len() >= self.capacity {
                guard.events.pop_front();
            }
            guard.events.push_back(AdminEvent {
                id,
                kind: kind.to_owned(),
                object_id,
                state: state.to_owned(),
                recorded_ms,
            });
            id
        };
        let _ = self.notify.send(id);
        id
    }

    pub(crate) fn changes_after(&self, after: i64) -> (Option<i64>, Vec<Value>) {
        let guard = self.buffer.lock().unwrap_or_else(|e| e.into_inner());
        let latest = guard.latest_id;
        let oldest = guard.events.front().map(|e| e.id);
        if after >= latest || oldest.is_some_and(|id| after != 0 && after < id - 1) {
            return ((after != latest).then_some(latest), Vec::new());
        }
        let items = guard
            .events
            .iter()
            .filter(|e| e.id > after)
            .take(100)
            .map(|e| {
                json!({
                    "id": e.id,
                    "type": e.kind,
                    "object_id": e.object_id,
                    "state": e.state,
                    "recorded_ms": e.recorded_ms,
                })
            })
            .collect();
        (None, items)
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<i64> {
        self.notify.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replays_changes_and_resets_when_cursor_is_stale_or_ahead() {
        let bus = AdminEventBus::with_capacity(3);
        assert_eq!(bus.changes_after(0), (None, vec![]));
        assert_eq!(bus.changes_after(10), (Some(0), vec![]));

        let a = bus.push("event", Some(1), "waiting");
        let b = bus.push("turn", Some(1), "action_recorded");
        let (reset, items) = bus.changes_after(0);
        assert_eq!(reset, None);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["id"], a);
        assert_eq!(items[1]["id"], b);

        // Exceed capacity (3): ids 3, 4, 5 remain; cursor 1 is now expired.
        bus.push("action", Some(1), "pending");
        bus.push("action", Some(1), "in_flight");
        let latest = bus.push("action", Some(1), "succeeded");
        assert_eq!(bus.changes_after(1), (Some(latest), vec![]));
        let (reset, items) = bus.changes_after(2);
        assert_eq!(reset, None);
        assert_eq!(items[0]["id"], 3);
        assert_eq!(bus.changes_after(latest + 5), (Some(latest), vec![]));
    }
}
