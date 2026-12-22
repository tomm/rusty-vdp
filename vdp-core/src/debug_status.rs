//! The debug status (`VDU 23, 0, &FD, 0`, a rusty-vdp extension): what
//! the HAL reports of its memory and tasks, printed on screen and on
//! DBGSerial.

use std::time::Duration;

use crate::{Hal, RustyVdp, VERSION};

/// What [`Hal::debug_status`] reports.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DebugStatus {
    /// Time since the VDP started.
    pub uptime: Duration,
    /// Each kind of memory.
    pub memory: Vec<MemoryStats>,
    /// Each task (or thread).
    pub tasks: Vec<TaskStats>,
    /// The time [`TaskStats::cpu_time`] is counted over: since the last
    /// report, or since the VDP started for the first.
    pub cpu_period: Duration,
}

/// One kind of memory, in bytes; `None` where the HAL cannot tell.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MemoryStats {
    pub name: String,
    pub total: Option<usize>,
    pub used: usize,
    pub free: Option<usize>,
    /// The most used at once since the VDP started.
    pub peak: Option<usize>,
    /// The largest block that could be allocated.
    pub largest_free: Option<usize>,
}

/// One task or thread; `None` where the HAL cannot tell.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskStats {
    pub name: String,
    /// The core it is pinned to.
    pub core: Option<u8>,
    pub priority: Option<u32>,
    /// The least stack it has had left, in bytes.
    pub stack_free: Option<usize>,
    pub state: TaskState,
    /// CPU time used in [`DebugStatus::cpu_period`].
    pub cpu_time: Duration,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TaskState {
    Running,
    Ready,
    Blocked,
    Suspended,
    Deleted,
    #[default]
    Unknown,
}

impl TaskState {
    fn label(self) -> &'static str {
        match self {
            TaskState::Running => "run",
            TaskState::Ready => "ready",
            TaskState::Blocked => "block",
            TaskState::Suspended => "susp",
            TaskState::Deleted => "del",
            TaskState::Unknown => "?",
        }
    }
}

/// `n` bytes, in at most 5 characters: KiB, or MiB from 10000 KiB.
fn size(n: usize) -> String {
    let kib = n.div_ceil(1024);
    if kib < 10_000 {
        format!("{kib}K")
    } else {
        format!("{}M", kib.div_ceil(1024))
    }
}

fn or_dash(v: Option<String>) -> String {
    v.unwrap_or_else(|| "-".into())
}

/// `d` as `h:mm:ss`.
fn hms(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// `part` of `whole` as a percentage, in at most 4 characters.
fn percent(part: Duration, whole: Duration) -> String {
    if whole.is_zero() {
        return "-".into();
    }

    let p = part.as_secs_f64() * 100.0 / whole.as_secs_f64();
    if part.is_zero() {
        "0%".into()
    } else if p < 1.0 {
        "<1%".into()
    } else {
        format!("{:.0}%", p.min(999.0))
    }
}

impl DebugStatus {
    /// The report, a line at a time, each under 40 characters so that it
    /// fits a 40-column mode.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = vec![format!("rusty-vdp {VERSION} up {}", hms(self.uptime))];

        if !self.memory.is_empty() {
            lines.push(format!(
                "{:<8}{:>6}{:>6}{:>6}{:>6}{:>7}",
                "Memory", "Total", "Used", "Free", "Peak", "MaxBlk"
            ));

            for m in &self.memory {
                lines.push(format!(
                    "{:<8.8}{:>6}{:>6}{:>6}{:>6}{:>7}",
                    m.name,
                    or_dash(m.total.map(size)),
                    size(m.used),
                    or_dash(m.free.map(size)),
                    or_dash(m.peak.map(size)),
                    or_dash(m.largest_free.map(size)),
                ));
            }
        }

        if !self.tasks.is_empty() {
            let mut tasks: Vec<&TaskStats> = self.tasks.iter().collect();
            tasks.sort_by(|a, b| b.cpu_time.cmp(&a.cpu_time).then(a.name.cmp(&b.name)));

            lines.push(String::new());
            lines.push(format!(
                "{} tasks, CPU over {:.1}s",
                tasks.len(),
                self.cpu_period.as_secs_f64()
            ));

            lines.push(format!(
                "{:<13} {:>4} {:>3} {:>5} {:<5} {:>4}",
                "Task", "Core", "Pri", "Stack", "State", "CPU"
            ));

            for t in tasks {
                let name = if t.name.is_empty() { "<anon>" } else { &t.name };

                lines.push(format!(
                    "{:<13.13} {:>4} {:>3} {:>5} {:<5} {:>4}",
                    name,
                    or_dash(t.core.map(|c| c.to_string())),
                    or_dash(t.priority.map(|p| p.to_string())),
                    or_dash(t.stack_free.map(|s| s.to_string())),
                    t.state.label(),
                    percent(t.cpu_time, self.cpu_period),
                ));
            }
        }

        lines
    }
}

impl<H: Hal> RustyVdp<H> {
    /// `VDU 23, 0, &FD, n`: with `n` = 0, print the debug status on
    /// screen and on DBGSerial. Other `n` are kept for more debug
    /// commands.
    pub(crate) fn vdu_sys_debug(&mut self) {
        if self.read_byte_t() == Some(0) {
            self.print_debug_status();
        }
    }

    fn print_debug_status(&mut self) {
        let lines = match self.hal.debug_status() {
            Some(status) => status.lines(),
            None => vec![
                format!("rusty-vdp {VERSION}"),
                "No debug status from this HAL".into(),
            ],
        };

        let mut text = String::new();
        for line in lines {
            text += &line;
            text += "\r\n";
        }

        self.hal.dbg_serial_write(text.as_bytes());
        self.print_vdu(&text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{booted_vdp, text};

    fn status() -> DebugStatus {
        DebugStatus {
            uptime: Duration::from_secs(3723),
            memory: vec![MemoryStats {
                name: "Internal".into(),
                total: Some(300 * 1024),
                used: 100 * 1024,
                free: Some(200 * 1024),
                peak: Some(150 * 1024),
                largest_free: Some(64 * 1024),
            }],
            tasks: vec![
                TaskStats {
                    name: "IDLE0".into(),
                    core: Some(0),
                    priority: Some(0),
                    stack_free: Some(812),
                    state: TaskState::Ready,
                    cpu_time: Duration::from_millis(2),
                },
                TaskStats {
                    name: "main".into(),
                    core: Some(0),
                    priority: Some(1),
                    stack_free: Some(5120),
                    state: TaskState::Running,
                    cpu_time: Duration::from_millis(630),
                },
                TaskStats {
                    name: "a-very-long-thread-name".into(),
                    ..Default::default()
                },
            ],
            cpu_period: Duration::from_secs(1),
        }
    }

    #[test]
    fn lines_fit_40_columns_and_sort_by_cpu() {
        let lines = status().lines();
        assert_eq!(
            lines[1..],
            [
                "Memory   Total  Used  Free  Peak MaxBlk",
                "Internal  300K  100K  200K  150K    64K",
                "",
                "3 tasks, CPU over 1.0s",
                "Task          Core Pri Stack State  CPU",
                "main             0   1  5120 run    63%",
                "IDLE0            0   0   812 ready  <1%",
                "a-very-long-t    -   -     - ?       0%",
            ]
        );

        assert!(lines[0].ends_with(" up 1:02:03"), "{lines:?}");
        assert!(lines.iter().all(|l| l.len() < 40), "{lines:?}");
    }

    #[test]
    fn large_sizes_are_in_mib() {
        assert_eq!(size(9999 * 1024), "9999K");
        assert_eq!(size(10_000 * 1024), "10M");
        assert_eq!(size(1), "1K");
    }

    #[test]
    fn printed_on_screen_and_dbg_serial() {
        let mut vdp = booted_vdp(&[]);
        vdp.hal().debug_status = Some(status());
        vdp.hal().dbg_serial.clear();
        vdp.write_vdu(&[23, 0, 0xFD, 0]);

        let serial = String::from_utf8(vdp.hal().dbg_serial.clone()).unwrap();
        assert!(serial.starts_with("rusty-vdp "), "{serial}");
        assert!(serial.contains("\r\nmain             0   1"), "{serial}");

        let screen = text(&mut vdp).join("\n");
        assert!(screen.contains("main             0   1"), "{screen}");
    }

    #[test]
    fn without_a_status_says_so() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[23, 0, 0xFD, 0]);
        let screen = text(&mut vdp).join("\n");
        assert!(screen.contains("No debug status"), "{screen}");
    }

    #[test]
    fn other_subcommands_do_nothing() {
        let mut vdp = booted_vdp(&[]);
        vdp.hal().debug_status = Some(status());
        vdp.hal().dbg_serial.clear();

        vdp.write_vdu(&[23, 0, 0xFD, 1, 23, 0, 0xFD, 0xFF]);
        assert!(vdp.hal().dbg_serial.is_empty());
        assert_eq!(vdp.hal().restarts, 0);
    }
}
