//! Zero-extra-dependency host system info, performance metrics, and uptime collector.

use serde_json::{Value, json};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuSample {
    pub total: u64,
    pub idle: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoadAvg {
    pub one: f64,
    pub five: f64,
    pub fifteen: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MemoryMetrics {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
    pub used_pct: f64,
}

#[derive(Clone, Debug)]
pub struct SysInfoSnapshot {
    pub os: &'static str,
    pub distro: Option<String>,
    pub kernel: Option<String>,
    pub arch: &'static str,
    pub cpu_model: Option<String>,
    pub cpu_cores: Option<usize>,
    pub kira_version: &'static str,
    pub loadavg: Option<LoadAvg>,
    pub cpu_usage_pct: Option<f64>,
    pub memory: Option<MemoryMetrics>,
    pub process_rss_bytes: Option<u64>,
    pub adapters_online: usize,
    pub host_uptime_secs: Option<u64>,
    pub process_uptime_secs: u64,
    pub degraded_fields: Vec<&'static str>,
}

impl SysInfoSnapshot {
    pub fn to_json(&self) -> Value {
        let host_human = self.host_uptime_secs.map(format_duration);
        let process_human = format_duration(self.process_uptime_secs);
        json!({
            "system": {
                "os": self.os,
                "distro": self.distro,
                "kernel": self.kernel,
                "arch": self.arch,
                "cpu_model": self.cpu_model,
                "cpu_cores": self.cpu_cores,
                "kira_version": self.kira_version,
            },
            "metrics": {
                "loadavg": self.loadavg.map(|l| json!({
                    "one": round2(l.one),
                    "five": round2(l.five),
                    "fifteen": round2(l.fifteen),
                })),
                "cpu_usage_pct": self.cpu_usage_pct.map(round1),
                "memory": self.memory.map(|m| json!({
                    "total_bytes": m.total_bytes,
                    "used_bytes": m.used_bytes,
                    "available_bytes": m.available_bytes,
                    "used_pct": round1(m.used_pct),
                })),
                "process_rss_bytes": self.process_rss_bytes,
                "adapters_online": self.adapters_online,
            },
            "uptime": {
                "host_secs": self.host_uptime_secs,
                "host_human": host_human,
                "process_secs": self.process_uptime_secs,
                "process_human": process_human,
            },
            "degraded_fields": self.degraded_fields,
        })
    }

    pub fn render_summary(&self) -> String {
        let mut lines = Vec::with_capacity(7);
        lines.push(format!("[sysinfo] kira-core v{}", self.kira_version));

        let os_label = self
            .distro
            .as_deref()
            .map(|d| format!("{d} ({}/{})", self.os, self.arch))
            .unwrap_or_else(|| format!("{}/{}", self.os, self.arch));
        lines.push(format!("系统: {os_label}"));

        if let Some(kernel) = &self.kernel {
            lines.push(format!("内核: {kernel}"));
        }

        let mut cpu_parts = Vec::new();
        match (&self.cpu_model, self.cpu_cores) {
            (Some(model), Some(cores)) => cpu_parts.push(format!("{model} ({cores}核)")),
            (Some(model), None) => cpu_parts.push(model.clone()),
            (None, Some(cores)) => cpu_parts.push(format!("{cores}核")),
            (None, None) => {}
        }
        if let Some(load) = self.loadavg {
            cpu_parts.push(format!(
                "负载: {:.2} / {:.2} / {:.2}",
                load.one, load.five, load.fifteen
            ));
        }
        if let Some(pct) = self.cpu_usage_pct {
            cpu_parts.push(format!("占用: {:.1}%", pct));
        }
        if !cpu_parts.is_empty() {
            lines.push(format!("CPU: {}", cpu_parts.join(" | ")));
        }

        let mut mem_parts = Vec::new();
        if let Some(mem) = self.memory {
            mem_parts.push(format!(
                "{} / {} ({:.1}%)",
                format_bytes(mem.used_bytes),
                format_bytes(mem.total_bytes),
                mem.used_pct
            ));
        }
        if let Some(rss) = self.process_rss_bytes {
            mem_parts.push(format!("进程 RSS: {}", format_bytes(rss)));
        }
        if !mem_parts.is_empty() {
            lines.push(format!("内存: {}", mem_parts.join(" | ")));
        }

        lines.push(format!("在线适配器: {}", self.adapters_online));

        let process_human = format_duration(self.process_uptime_secs);
        match self.host_uptime_secs {
            Some(host_secs) => lines.push(format!(
                "运行: 系统 {} | chatd {}",
                format_duration(host_secs),
                process_human
            )),
            None => lines.push(format!("运行: chatd {process_human}")),
        }

        lines.join("\n")
    }
}

/// Collects host system info, performance metrics, and process/host uptime without blocking the async runtime.
pub async fn collect(
    started_at: Instant,
    cpu_cache: &Mutex<Option<CpuSample>>,
    adapters_online: usize,
) -> SysInfoSnapshot {
    let cpu_usage_pct = sample_cpu_usage_pct(cpu_cache).await;
    let process_uptime_secs = started_at.elapsed().as_secs();

    let mut degraded = Vec::new();
    let distro = read_distro();
    if distro.is_none() {
        degraded.push("distro");
    }
    let kernel = read_kernel();
    if kernel.is_none() {
        degraded.push("kernel");
    }
    let cpu_model = read_cpu_model();
    if cpu_model.is_none() {
        degraded.push("cpu_model");
    }
    let cpu_cores = std::thread::available_parallelism().ok().map(|n| n.get());
    if cpu_cores.is_none() {
        degraded.push("cpu_cores");
    }
    let loadavg = read_loadavg();
    if loadavg.is_none() {
        degraded.push("loadavg");
    }
    if cpu_usage_pct.is_none() {
        degraded.push("cpu_usage_pct");
    }
    let memory = read_memory();
    if memory.is_none() {
        degraded.push("memory");
    }
    let process_rss_bytes = read_process_rss_bytes();
    if process_rss_bytes.is_none() {
        degraded.push("process_rss_bytes");
    }
    let host_uptime_secs = read_host_uptime_secs();
    if host_uptime_secs.is_none() {
        degraded.push("host_uptime_secs");
    }

    SysInfoSnapshot {
        os: std::env::consts::OS,
        distro,
        kernel,
        arch: std::env::consts::ARCH,
        cpu_model,
        cpu_cores,
        kira_version: env!("CARGO_PKG_VERSION"),
        loadavg,
        cpu_usage_pct,
        memory,
        process_rss_bytes,
        adapters_online,
        host_uptime_secs,
        process_uptime_secs,
        degraded_fields: degraded,
    }
}

async fn sample_cpu_usage_pct(cpu_cache: &Mutex<Option<CpuSample>>) -> Option<f64> {
    let first = read_cpu_sample()?;
    let previous = {
        let mut guard = cpu_cache.lock().unwrap_or_else(|e| e.into_inner());
        let prev = *guard;
        *guard = Some(first);
        prev
    };
    if let Some(prev) = previous
        && let Some(pct) = compute_cpu_usage_pct(prev, first)
    {
        return Some(pct);
    }
    // Cold start (or zero delta): take a short non-blocking async sample so the first /sysinfo still reports CPU %.
    tokio::time::sleep(Duration::from_millis(120)).await;
    let second = read_cpu_sample()?;
    {
        let mut guard = cpu_cache.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none_or(|cur| second.total >= cur.total) {
            *guard = Some(second);
        }
    }
    compute_cpu_usage_pct(first, second)
}

pub fn compute_cpu_usage_pct(prev: CpuSample, curr: CpuSample) -> Option<f64> {
    let delta_total = curr.total.checked_sub(prev.total)?;
    if delta_total == 0 {
        return None;
    }
    let delta_idle = curr.idle.saturating_sub(prev.idle).min(delta_total);
    let busy = delta_total - delta_idle;
    Some((busy as f64 / delta_total as f64) * 100.0)
}

pub fn format_duration(secs: u64) -> String {
    if secs < 60 {
        return format!("{secs}秒");
    }
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    let rem_secs = secs % 60;
    if days > 0 {
        format!("{days}天 {hours}小时 {mins}分")
    } else if hours > 0 {
        format!("{hours}小时 {mins}分")
    } else {
        format!("{mins}分 {rem_secs}秒")
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn read_kernel() -> Option<String> {
    #[cfg(unix)]
    {
        let u = rustix::system::uname();
        let rel = u.release().to_string_lossy().trim().to_owned();
        (!rel.is_empty()).then_some(rel)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

fn read_distro() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let content = std::fs::read_to_string("/etc/os-release")
            .or_else(|_| std::fs::read_to_string("/usr/lib/os-release"))
            .ok()?;
        parse_os_release(&content)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

fn read_cpu_model() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let content = std::fs::read_to_string("/proc/cpuinfo").ok()?;
        parse_cpu_model(&content)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

fn read_loadavg() -> Option<LoadAvg> {
    #[cfg(target_os = "linux")]
    {
        let content = std::fs::read_to_string("/proc/loadavg").ok()?;
        parse_loadavg(&content)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

fn read_cpu_sample() -> Option<CpuSample> {
    #[cfg(target_os = "linux")]
    {
        let content = std::fs::read_to_string("/proc/stat").ok()?;
        parse_proc_stat_cpu(&content)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

fn read_memory() -> Option<MemoryMetrics> {
    #[cfg(target_os = "linux")]
    {
        let content = std::fs::read_to_string("/proc/meminfo").ok()?;
        parse_meminfo(&content)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

fn read_process_rss_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let content = std::fs::read_to_string("/proc/self/status").ok()?;
        parse_proc_self_rss(&content)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

fn read_host_uptime_secs() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let content = std::fs::read_to_string("/proc/uptime").ok()?;
        parse_proc_uptime(&content)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

fn parse_os_release(content: &str) -> Option<String> {
    let mut pretty = None;
    let mut name = None;
    let mut version = None;
    for line in content.lines() {
        let line = line.trim();
        if let Some(val) = line.strip_prefix("PRETTY_NAME=") {
            pretty = Some(unquote(val));
        } else if let Some(val) = line.strip_prefix("NAME=") {
            name = Some(unquote(val));
        } else if let Some(val) = line.strip_prefix("VERSION=") {
            version = Some(unquote(val));
        }
    }
    if let Some(p) = pretty.filter(|s| !s.is_empty()) {
        return Some(p);
    }
    match (name.filter(|s| !s.is_empty()), version.filter(|s| !s.is_empty())) {
        (Some(n), Some(v)) => Some(format!("{n} {v}")),
        (Some(n), None) => Some(n),
        _ => None,
    }
}

fn unquote(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn parse_cpu_model(content: &str) -> Option<String> {
    for key in ["model name", "Model", "Hardware"] {
        for line in content.lines() {
            if let Some((k, v)) = line.split_once(':')
                && k.trim() == key
            {
                let model = v.trim();
                if !model.is_empty() {
                    return Some(model.to_owned());
                }
            }
        }
    }
    None
}

fn parse_loadavg(content: &str) -> Option<LoadAvg> {
    let mut parts = content.split_whitespace();
    let one = parts.next()?.parse::<f64>().ok()?;
    let five = parts.next()?.parse::<f64>().ok()?;
    let fifteen = parts.next()?.parse::<f64>().ok()?;
    if ![one, five, fifteen]
        .into_iter()
        .all(|v| v.is_finite() && v >= 0.0)
    {
        return None;
    }
    Some(LoadAvg { one, five, fifteen })
}

fn parse_proc_stat_cpu(content: &str) -> Option<CpuSample> {
    let line = content.lines().find(|l| l.starts_with("cpu "))?;
    let fields: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .map(|f| f.parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    if fields.len() < 4 {
        return None;
    }
    let total = fields.iter().copied().fold(0u64, u64::saturating_add);
    let idle = fields[3].saturating_add(*fields.get(4).unwrap_or(&0));
    Some(CpuSample { total, idle })
}

fn parse_meminfo(content: &str) -> Option<MemoryMetrics> {
    let mut total_kb = None;
    let mut avail_kb = None;
    let mut free_kb = 0u64;
    let mut buffers_kb = 0u64;
    let mut cached_kb = 0u64;

    for line in content.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let Some(val) = rest
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<u64>().ok())
        else {
            continue;
        };
        match key.trim() {
            "MemTotal" => total_kb = Some(val),
            "MemAvailable" => avail_kb = Some(val),
            "MemFree" => free_kb = val,
            "Buffers" => buffers_kb = val,
            "Cached" => cached_kb = val,
            _ => {}
        }
    }

    let total_kb = total_kb.filter(|&v| v > 0)?;
    let avail_kb = avail_kb
        .unwrap_or_else(|| free_kb.saturating_add(buffers_kb).saturating_add(cached_kb))
        .min(total_kb);
    let total_bytes = total_kb.saturating_mul(1024);
    let available_bytes = avail_kb.saturating_mul(1024);
    let used_bytes = total_bytes.saturating_sub(available_bytes);
    let used_pct = (used_bytes as f64 / total_bytes as f64) * 100.0;
    Some(MemoryMetrics {
        total_bytes,
        used_bytes,
        available_bytes,
        used_pct,
    })
}

fn parse_proc_self_rss(content: &str) -> Option<u64> {
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb = rest.split_whitespace().next()?.parse::<u64>().ok()?;
            return Some(kb.saturating_mul(1024));
        }
    }
    None
}

fn parse_proc_uptime(content: &str) -> Option<u64> {
    let first = content.split_whitespace().next()?;
    let secs = first.parse::<f64>().ok()?;
    if secs.is_finite() && secs >= 0.0 {
        Some(secs as u64)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_linux_proc_and_os_release_cleanly() {
        assert_eq!(
            parse_os_release("NAME=\"NixOS\"\nPRETTY_NAME=\"NixOS 25.05 (Warbler)\"\n"),
            Some("NixOS 25.05 (Warbler)".into())
        );
        assert_eq!(
            parse_os_release("NAME=\"Ubuntu\"\nVERSION=\"24.04\"\n"),
            Some("Ubuntu 24.04".into())
        );
        assert_eq!(
            parse_cpu_model("processor\t: 0\nmodel name\t: AMD Ryzen 9 7950X\n"),
            Some("AMD Ryzen 9 7950X".into())
        );
        assert_eq!(
            parse_loadavg("0.42 0.38 0.31 1/512 12345\n"),
            Some(LoadAvg {
                one: 0.42,
                five: 0.38,
                fifteen: 0.31,
            })
        );
        let s1 = parse_proc_stat_cpu("cpu  100 0 100 800 0 0 0 0\n").unwrap();
        let s2 = parse_proc_stat_cpu("cpu  150 0 150 900 0 0 0 0\n").unwrap();
        assert_eq!(compute_cpu_usage_pct(s1, s2), Some(50.0));

        let mem = parse_meminfo(
            "MemTotal:        8388608 kB\nMemFree:         1048576 kB\nMemAvailable:    5242880 kB\n",
        )
        .unwrap();
        assert_eq!(mem.total_bytes, 8 * 1024 * 1024 * 1024);
        assert_eq!(mem.used_bytes, 3 * 1024 * 1024 * 1024);
        assert!((mem.used_pct - 37.5).abs() < 0.01);

        assert_eq!(parse_proc_self_rss("Name:\tchatd\nVmRSS:\t   47104 kB\n"), Some(47104 * 1024));
        assert_eq!(parse_proc_uptime("188100.75 720000.10\n"), Some(188100));
        assert_eq!(parse_loadavg("NaN inf -1.0 1/2 3\n"), None);
        assert_eq!(parse_proc_stat_cpu("cpu  100 bad 100 800 0\n"), None);
    }

    #[test]
    fn formats_durations_and_summary() {
        assert_eq!(format_duration(45), "45秒");
        assert_eq!(format_duration(125), "2分 5秒");
        assert_eq!(format_duration(7325), "2小时 2分");
        assert_eq!(format_duration(188100), "2天 4小时 15分");

        let snap = SysInfoSnapshot {
            os: "linux",
            distro: Some("NixOS 25.05".into()),
            kernel: Some("6.12.0".into()),
            arch: "x86_64",
            cpu_model: Some("Ryzen 9".into()),
            cpu_cores: Some(16),
            kira_version: "0.1.0",
            loadavg: Some(LoadAvg {
                one: 0.5,
                five: 0.4,
                fifteen: 0.3,
            }),
            cpu_usage_pct: Some(12.3),
            memory: Some(MemoryMetrics {
                total_bytes: 8 * 1024 * 1024 * 1024,
                used_bytes: 2 * 1024 * 1024 * 1024,
                available_bytes: 6 * 1024 * 1024 * 1024,
                used_pct: 25.0,
            }),
            process_rss_bytes: Some(48 * 1024 * 1024),
            adapters_online: 2,
            host_uptime_secs: Some(188100),
            process_uptime_secs: 7325,
            degraded_fields: vec![],
        };
        let summary = snap.render_summary();
        assert!(summary.contains("kira-core v0.1.0"));
        assert!(summary.contains("NixOS 25.05"));
        assert!(summary.contains("2天 4小时 15分"));
        assert!(summary.contains("2小时 2分"));
        assert!(summary.contains("在线适配器: 2"));
    }
}
