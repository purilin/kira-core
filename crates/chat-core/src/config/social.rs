//! Explicit private-chat destinations for occasional unsolicited contact.
use crate::catalog::Scope;
use jiff::{Timestamp, tz::TimeZone};
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Debug, Copy, Clone, Default, Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ContactPace {
    Quiet,
    #[default]
    Adaptive,
    Frequent,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SocialContact {
    pub timezone: String,
    pub relationship_mode: Option<bool>,
    pub pace: ContactPace,
    pub quiet_start_hour: u8,
    pub quiet_end_hour: u8,
    pub routes: Vec<ContactRoute>,
}

impl Default for SocialContact {
    fn default() -> Self {
        Self {
            timezone: "system".into(),
            relationship_mode: None,
            pace: ContactPace::default(),
            quiet_start_hour: 22,
            quiet_end_hour: 9,
            routes: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ContactRoute {
    pub person: String,
    #[serde(flatten)]
    pub scope: Scope,
}

impl SocialContact {
    fn zone(&self) -> Result<TimeZone, jiff::Error> {
        if self.timezone == "system" {
            TimeZone::try_system()
        } else {
            TimeZone::get(&self.timezone)
        }
    }

    pub fn uses_relationships(&self) -> bool {
        self.relationship_mode.unwrap_or(self.routes.is_empty())
    }

    pub fn person(&self, scope: &Scope) -> Option<&str> {
        self.routes
            .iter()
            .find(|r| &r.scope == scope)
            .map(|r| r.person.as_str())
    }

    pub fn allows_time(&self, epoch_ms: i64) -> bool {
        let (Ok(zone), Ok(now)) = (self.zone(), Timestamp::from_millisecond(epoch_ms)) else {
            return false;
        };
        let hour = zone.to_datetime(now).hour() as u8;
        let (start, end) = (self.quiet_start_hour, self.quiet_end_hour);
        if start > end {
            hour >= end && hour < start
        } else {
            hour < start || hour >= end
        }
    }

    pub(super) fn validate(&self) -> Result<(), String> {
        if self.quiet_start_hour > 23 || self.quiet_end_hour > 23 {
            return Err("social_contact: quiet hours must be in 0..=23".into());
        }
        if (!self.routes.is_empty() || self.timezone != "system") && self.zone().is_err() {
            return Err("social_contact.timezone: specify an installed IANA time zone".into());
        }
        let mut people = BTreeSet::new();
        let mut scopes = BTreeSet::new();
        for route in &self.routes {
            let s = &route.scope;
            if [&route.person, &s.client_id, &s.account, &s.conversation]
                .iter()
                .any(|v| v.trim().is_empty() || v.trim() != **v)
                || !people.insert(&route.person)
                || !scopes.insert((&s.client_id, &s.account, &s.conversation))
            {
                return Err("social_contact.routes: expected unique people, unique destinations and nonempty identifiers".into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn uses_local_civil_time_across_dst() {
        let policy = SocialContact {
            timezone: "America/New_York".into(),
            ..Default::default()
        };
        for (utc, allowed) in [
            ("2026-03-07T13:00Z", false),
            ("2026-03-08T13:00Z", true),
            ("2026-03-09T02:00Z", false),
            ("2026-03-09T01:59Z", true),
        ] {
            assert_eq!(
                policy.allows_time(utc.parse::<Timestamp>().unwrap().as_millisecond()),
                allowed
            );
        }
    }

    #[test]
    fn prevents_duplicate_or_ambiguous_routes() {
        let route = "[[social_contact.routes]]\nperson='me'\nclient_id='a'\naccount='b'\nconversation='c'\n";
        assert!(Config::parse(route).is_ok());
        assert!(Config::parse(&format!("{route}{route}")).is_err());
        assert!(Config::parse(&format!("{route}{}", route.replace("'a'", "'second'"))).is_err());
        assert!(Config::parse(&route.replace("'c'", "''")).is_err());
        assert!(Config::parse("[social_contact]\ntimezone='missing/zone'").is_err());
    }
}
