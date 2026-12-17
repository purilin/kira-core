-- Drop legacy SQLite triggers that wrote transient UI notifications to admin_events
-- on every message/turn/action mutation. Real-time admin notifications now flow
-- through the in-memory AdminEventBus (ring buffer + broadcast channel), eliminating
-- SQLite write amplification on low-power flash-backed hosts (e.g. ZTE F50).

DROP TRIGGER IF EXISTS admin_event_retention;
DROP TRIGGER IF EXISTS admin_event_received;
DROP TRIGGER IF EXISTS admin_event_turn_started;
DROP TRIGGER IF EXISTS admin_event_turn_changed;
DROP TRIGGER IF EXISTS admin_event_action_queued;
DROP TRIGGER IF EXISTS admin_event_action_changed;
