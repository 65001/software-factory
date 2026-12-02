use anyhow::Result;
use factory_traits::{AwakeGuard, KeepAwake};
use tracing::debug;

/// Cross-platform AC-power-gated KeepAwake guard.
/// Returns `Ok(None)` when running on battery so the factory never drains a laptop.
pub struct OsKeepAwake;

impl OsKeepAwake {
    pub fn new() -> Self {
        Self
    }

    pub fn is_on_ac_power() -> bool {
        #[cfg(target_os = "windows")]
        {
            #[repr(C)]
            struct SystemPowerStatus {
                ac_line_status: u8,
                battery_flag: u8,
                battery_life_percent: u8,
                system_status_flag: u8,
                battery_life_time: u32,
                battery_full_life_time: u32,
            }
            unsafe extern "system" {
                fn GetSystemPowerStatus(lp_system_power_status: *mut SystemPowerStatus) -> i32;
            }
            let mut status = SystemPowerStatus {
                ac_line_status: 255,
                battery_flag: 0,
                battery_life_percent: 255,
                system_status_flag: 0,
                battery_life_time: 0,
                battery_full_life_time: 0,
            };
            let ok = unsafe { GetSystemPowerStatus(&mut status) };
            // 1 = online (AC), 255 = desktop/unknown (assume AC), 0 = battery
            ok == 0 || status.ac_line_status != 0
        }
        #[cfg(target_os = "linux")]
        {
            if let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") {
                let mut saw_ac = false;
                for entry in entries.flatten() {
                    let path = entry.path();
                    if let Ok(kind) = std::fs::read_to_string(path.join("type")) {
                        if kind.trim().eq_ignore_ascii_case("Mains") {
                            saw_ac = true;
                            if let Ok(online) = std::fs::read_to_string(path.join("online")) {
                                if online.trim() == "1" {
                                    return true;
                                }
                            }
                        }
                    }
                }
                if saw_ac {
                    return false;
                }
            }
            true
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        {
            true
        }
    }
}

impl Default for OsKeepAwake {
    fn default() -> Self {
        Self::new()
    }
}

impl KeepAwake for OsKeepAwake {
    fn acquire(&self, reason: &str) -> Result<Option<AwakeGuard>> {
        if !Self::is_on_ac_power() {
            debug!(reason, "host is on battery; skipping keep-awake hold");
            return Ok(None);
        }

        #[cfg(target_os = "windows")]
        {
            const ES_CONTINUOUS: u32 = 0x8000_0000;
            const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
            unsafe extern "system" {
                fn SetThreadExecutionState(es_flags: u32) -> u32;
            }
            unsafe {
                SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
            }
            debug!(reason, "acquired Windows keep-awake execution state");
            Ok(Some(AwakeGuard::new(|| {
                unsafe {
                    SetThreadExecutionState(ES_CONTINUOUS);
                }
                debug!("released Windows keep-awake execution state");
            })))
        }

        #[cfg(not(target_os = "windows"))]
        {
            debug!(reason, "acquired no-op keep-awake guard");
            Ok(Some(AwakeGuard::new(|| {
                debug!("released keep-awake guard");
            })))
        }
    }
}
