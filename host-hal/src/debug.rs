//! The debug status (`VDU 23, 0, &FD, 0`) on the host: the process's
//! memory and threads, from Linux's `/proc`. The process is whatever
//! runs the HAL, so it may count more than the VDP. Elsewhere, only the
//! uptime is known.

use std::collections::HashMap;
use std::fs;
use std::time::{Duration, Instant};

use vdp_core::debug_status::{DebugStatus, MemoryStats, TaskState, TaskStats};

/// `/proc`'s CPU times are in clock ticks: USER_HZ, 100 on Linux
/// (`sysconf(_SC_CLK_TCK)`, which needs libc).
const TICKS_PER_SECOND: u64 = 100;

/// When the HAL started, and threads' CPU times at the last report.
pub struct DebugCounters {
    started: Instant,
    last: Instant,
    /// Each thread's CPU time in ticks, by thread id.
    ticks: HashMap<u32, u64>,
}

impl Default for DebugCounters {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            started: now,
            last: now,
            ticks: HashMap::new(),
        }
    }
}

impl DebugCounters {
    pub fn status(&mut self) -> DebugStatus {
        let now = Instant::now();
        let cpu_period = now - self.last;
        self.last = now;

        let mut ticks = HashMap::new();
        let tasks = threads()
            .into_iter()
            .map(|(tid, mut task, t)| {
                let before = self.ticks.get(&tid).copied().unwrap_or(0);
                task.cpu_time = ticks_to_duration(t.saturating_sub(before));
                ticks.insert(tid, t);
                task
            })
            .collect();
        self.ticks = ticks;

        DebugStatus {
            uptime: now - self.started,
            memory: memory(),
            tasks,
            cpu_period,
        }
    }
}

fn ticks_to_duration(ticks: u64) -> Duration {
    Duration::from_millis(ticks * 1000 / TICKS_PER_SECOND)
}

/// A size in `/proc`'s `Name:   123 kB` lines, in bytes.
fn kb_field(text: &str, name: &str) -> Option<usize> {
    text.lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))
        .and_then(|v| v.split_whitespace().next()?.parse::<usize>().ok())
        .map(|kb| kb * 1024)
}

/// Resident memory, with the system's memory as its total and what it
/// has available as free, and virtual memory.
fn memory() -> Vec<MemoryStats> {
    let Ok(status) = fs::read_to_string("/proc/self/status") else {
        return Vec::new();
    };
    let meminfo = fs::read_to_string("/proc/meminfo").unwrap_or_default();

    let mut memory = Vec::new();
    if let Some(used) = kb_field(&status, "VmRSS") {
        memory.push(MemoryStats {
            name: "Resident".into(),
            total: kb_field(&meminfo, "MemTotal"),
            used,
            free: kb_field(&meminfo, "MemAvailable"),
            peak: kb_field(&status, "VmHWM"),
            largest_free: None,
        });
    }

    if let Some(used) = kb_field(&status, "VmSize") {
        memory.push(MemoryStats {
            name: "Virtual".into(),
            total: None,
            used,
            free: None,
            peak: kb_field(&status, "VmPeak"),
            largest_free: None,
        });
    }

    memory
}

/// Each thread of the process: its id, what is known of it, and the CPU
/// time it has used, in ticks.
fn threads() -> Vec<(u32, TaskStats, u64)> {
    let Ok(dir) = fs::read_dir("/proc/self/task") else {
        return Vec::new();
    };

    dir.filter_map(|entry| {
        let entry = entry.ok()?;
        let tid = entry.file_name().to_str()?.parse().ok()?;
        let stat = fs::read_to_string(entry.path().join("stat")).ok()?;

        parse_stat(&stat).map(|(task, ticks)| (tid, task, ticks))
    })
    .collect()
}

/// A thread from its `stat` line: `tid (name) state ...`, with user and
/// system time the 14th and 15th fields, and priority the 18th. The name
/// may hold spaces and parentheses, so fields are counted from the last
/// `)`.
fn parse_stat(stat: &str) -> Option<(TaskStats, u64)> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let name = stat.get(open + 1..close)?.to_string();

    let fields: Vec<&str> = stat.get(close + 1..)?.split_whitespace().collect();
    let field = |n: usize| fields.get(n - 3).copied();
    let ticks = field(14)?.parse::<u64>().ok()? + field(15)?.parse::<u64>().ok()?;

    let state = match field(3)? {
        "R" => TaskState::Running,
        "S" | "D" | "I" => TaskState::Blocked,
        "T" | "t" => TaskState::Suspended,
        "X" | "Z" => TaskState::Deleted,
        _ => TaskState::Unknown,
    };

    let task = TaskStats {
        name,
        core: None,
        priority: field(18).and_then(|p| p.parse().ok()),
        stack_free: None,
        state,
        cpu_time: Duration::ZERO,
    };

    Some((task, ticks))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_lines_are_parsed_past_odd_names() {
        let stat = "1234 (vdp (main) x) S 1 2 3 4 5 6 7 8 9 10 150 50 0 0 20 0 1 0";
        let (task, ticks) = parse_stat(stat).unwrap();
        assert_eq!(task.name, "vdp (main) x");
        assert_eq!(task.state, TaskState::Blocked);
        assert_eq!(task.priority, Some(20));
        assert_eq!(ticks, 200);
    }

    #[test]
    fn kb_fields() {
        let text = "VmPeak:\t  2000 kB\nVmRSS:\t   512 kB\n";
        assert_eq!(kb_field(text, "VmRSS"), Some(512 * 1024));
        assert_eq!(kb_field(text, "VmHWM"), None);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn this_process_is_reported() {
        let status = DebugCounters::default().status();
        assert!(!status.memory.is_empty());
        assert!(!status.tasks.is_empty());
    }
}
