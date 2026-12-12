//! A small grammar, deliberately independent of the host shell.
use super::{Error, Result};
use crate::workspace::components;

pub(super) fn pipeline(line: &str) -> Result<Vec<Vec<String>>> {
    if line.is_empty() || line.len() > 2048 {
        return Err(Error::Invalid);
    }
    let mut stages = Vec::new();
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    for c in line.chars().chain(['|']) {
        if c.is_control() || "$`\\;<>&".contains(c) {
            return Err(Error::Invalid);
        }
        if let Some(mark) = quote {
            if c == mark {
                quote = None
            } else {
                word.push(c)
            }
        } else if matches!(c, '\'' | '"') {
            if !word.is_empty() {
                return Err(Error::Invalid);
            }
            quote = Some(c);
        } else if c.is_whitespace() || c == '|' {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            if c == '|' {
                if words.is_empty() || words.len() > 12 || stages.len() >= 5 {
                    return Err(Error::Invalid);
                }
                stages.push(std::mem::take(&mut words));
            }
        } else {
            word.push(c);
        }
    }
    if quote.is_some() {
        return Err(Error::Invalid);
    }
    Ok(stages)
}

// Absolute names start at the virtual root. Never pass them to host path APIs.
pub(super) fn path(raw: &str) -> Result<&str> {
    let raw = raw.strip_prefix('/').unwrap_or(raw);
    let raw = raw.strip_prefix("./").unwrap_or(raw);
    if raw.starts_with('/') || raw.starts_with('-') || raw.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    let raw = raw.strip_suffix('/').unwrap_or(raw);
    let parts = components(raw)?;
    if parts.len() > 32 {
        return Err(Error::Limit);
    }
    Ok(if parts.is_empty() { "" } else { raw })
}

pub(super) fn matches_name(pattern: &str, name: &str) -> bool {
    if let Some((prefix, suffix)) = pattern.split_once('*') {
        name.len() >= prefix.len() + suffix.len()
            && name.starts_with(prefix)
            && name.ends_with(suffix)
    } else {
        pattern == name
    }
}
