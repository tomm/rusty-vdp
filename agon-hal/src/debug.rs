//! The debug status (`VDU 23, 0, &FD, 0`): heap figures from ESP-IDF, and
//! FreeRTOS's task list (`uxTaskGetSystemState`, which needs
//! `CONFIG_FREERTOS_USE_TRACE_FACILITY`; CPU time needs
//! `CONFIG_FREERTOS_GENERATE_RUN_TIME_STATS`).

use std::collections::HashMap;
use std::ffi::CStr;
use std::time::Duration;

use esp_idf_svc::sys::{
    MALLOC_CAP_32BIT, MALLOC_CAP_INTERNAL, TaskStatus_t, eTaskState_eBlocked, eTaskState_eDeleted,
    eTaskState_eReady, eTaskState_eRunning, eTaskState_eSuspended, esp_timer_get_time,
    heap_caps_get_free_size, heap_caps_get_total_size, uxTaskGetNumberOfTasks,
    uxTaskGetSystemState, xTaskGetCoreID,
};
use vdp_core::debug_status::{DebugStatus, MemoryStats, TaskState, TaskStats};

use crate::mem::MemRegion;

/// The internal heap that is only 32-bit accessible: IRAM left over from
/// code. No capability picks it out alone, so it is the 32-bit internal
/// heap less the 8-bit (DRAM): exact for the total and free, but there
/// is nothing to take its peak or largest block from.
fn iram() -> MemoryStats {
    let word = MALLOC_CAP_INTERNAL | MALLOC_CAP_32BIT;
    let byte = MemRegion::Internal.caps();
    // SAFETY: these read heap figures.
    let (total, free) = unsafe {
        (
            heap_caps_get_total_size(word).saturating_sub(heap_caps_get_total_size(byte)),
            heap_caps_get_free_size(word).saturating_sub(heap_caps_get_free_size(byte)),
        )
    };

    MemoryStats {
        name: "IRAM".into(),
        total: Some(total),
        used: total.saturating_sub(free),
        free: Some(free),
        peak: None,
        largest_free: None,
    }
}

/// Tasks' run time counters (microseconds, from esp_timer) at the last
/// report, to count CPU time from.
#[derive(Default)]
pub struct DebugCounters {
    /// The total run time: esp_timer's time.
    total: u64,
    /// Each task's, by task number.
    tasks: HashMap<u32, u64>,
}

impl DebugCounters {
    pub fn status(&mut self) -> DebugStatus {
        // SAFETY: reads esp_timer's clock.
        let uptime = Duration::from_micros(unsafe { esp_timer_get_time() }.max(0) as u64);

        let heap = |name: &str, region: MemRegion| {
            let total = region.total_bytes();
            MemoryStats {
                name: name.into(),
                total: Some(total),
                used: total - region.free_bytes(),
                free: Some(region.free_bytes()),
                peak: Some(total - region.min_free_bytes()),
                largest_free: Some(region.largest_free_block()),
            }
        };

        let memory = vec![
            heap("DRAM", MemRegion::Internal),
            iram(),
            heap("PSRAM", MemRegion::Psram),
        ];

        // A few spare entries, for tasks started meanwhile.
        // SAFETY: reads a count.
        let capacity = unsafe { uxTaskGetNumberOfTasks() } as usize + 4;
        let mut raw = vec![TaskStatus_t::default(); capacity];
        let mut total = Default::default();
        // SAFETY: `raw` has room for `capacity` entries, which FreeRTOS
        // fills at most.
        let n = unsafe { uxTaskGetSystemState(raw.as_mut_ptr(), capacity as u32, &mut total) };
        raw.truncate(n as usize);

        let total = u64::from(total);
        let cpu_period = Duration::from_micros(total.wrapping_sub(self.total));

        let mut counters = HashMap::with_capacity(raw.len());
        let tasks = raw
            .iter()
            .map(|t| {
                let run_time = u64::from(t.ulRunTimeCounter);
                counters.insert(t.xTaskNumber, run_time);
                let before = self.tasks.get(&t.xTaskNumber).copied().unwrap_or(0);

                // SAFETY: the name is a NUL-terminated string in the task's
                // control block. That is freed if the task was deleted since
                // the snapshot, a moment ago: the VDP's own tasks run for
                // good, and a finished thread's is freed by an idle task,
                // which this one (on core 0, at a higher priority) holds off.
                let name = unsafe { CStr::from_ptr(t.pcTaskName) }
                    .to_string_lossy()
                    .into_owned();

                // SAFETY: the handle is of a task in the snapshot.
                let core = unsafe { xTaskGetCoreID(t.xHandle) };

                TaskStats {
                    name,
                    core: u8::try_from(core).ok().filter(|&c| c < 2),
                    priority: Some(t.uxCurrentPriority),
                    stack_free: Some(t.usStackHighWaterMark as usize),
                    state: match t.eCurrentState {
                        s if s == eTaskState_eRunning => TaskState::Running,
                        s if s == eTaskState_eReady => TaskState::Ready,
                        s if s == eTaskState_eBlocked => TaskState::Blocked,
                        s if s == eTaskState_eSuspended => TaskState::Suspended,
                        s if s == eTaskState_eDeleted => TaskState::Deleted,
                        _ => TaskState::Unknown,
                    },
                    cpu_time: Duration::from_micros(run_time.wrapping_sub(before)),
                }
            })
            .collect();

        *self = Self {
            total,
            tasks: counters,
        };

        DebugStatus {
            uptime,
            memory,
            tasks,
            cpu_period,
        }
    }
}
