//! Hardware profiling and plain-English local speech model recommendations.
//!
//! Inspired by `anomalyco/hex`: detects the user's OS, CPU architecture, logical cores, and
//! physical RAM once at runtime so Hephzibah Bible automatically recommends the smoothest local
//! model for Apple Silicon Macs, Intel Macs, Windows PCs, and older low-RAM laptops.

use std::sync::OnceLock;

use super::models::SttModelId;

/// Detected host computer profile (cached once per process).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardwareProfile {
    pub os: &'static str,
    pub arch: &'static str,
    pub is_apple_silicon: bool,
    pub total_ram_gb: u32,
    pub logical_cores: usize,
}

/// Hardware-matched model recommendation with a clear 1-sentence reason for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRecommendation {
    pub model: SttModelId,
    pub reason: String,
    pub computer_summary: String,
}

impl HardwareProfile {
    /// Active inference backend label (`"CoreML"`, `"DirectML"`, or `"CPU"`).
    pub fn accelerator_label(&self) -> &'static str {
        if self.is_apple_silicon && self.total_ram_gb >= 8 {
            "CoreML"
        } else if self.os == "Windows" && self.total_ram_gb >= 8 && self.logical_cores >= 4 {
            "DirectML"
        } else {
            "CPU"
        }
    }

    /// Short human-readable summary of this computer (e.g. `"Apple Silicon Mac · 16 GB RAM · CoreML"`).
    pub fn summary(&self) -> String {
        let accel = self.accelerator_label();
        if self.is_apple_silicon {
            format!("Apple Silicon Mac · {} GB RAM · {accel}", self.total_ram_gb)
        } else if self.os == "macOS" {
            format!("Intel Mac · {} GB RAM · {accel}", self.total_ram_gb)
        } else {
            format!("{} ({}) · {} GB RAM · {accel}", self.os, self.arch, self.total_ram_gb)
        }
    }

    /// Recommends the best local speech model for this machine.
    pub fn recommend(&self) -> ModelRecommendation {
        let computer_summary = self.summary();
        let (model, reason) = if self.is_apple_silicon && self.total_ram_gb >= 8 {
            (
                SttModelId::ParakeetV3Int8,
                format!(
                    "Best accuracy for diverse accents and preaching — runs smoothly on your {computer_summary}."
                ),
            )
        } else if self.total_ram_gb >= 16 && self.logical_cores >= 6 {
            (
                SttModelId::ParakeetV3Int8,
                format!(
                    "Best accuracy for diverse accents and preaching — your {computer_summary} has plenty of headroom."
                ),
            )
        } else if self.total_ram_gb >= 8 && self.logical_cores >= 4 {
            (
                SttModelId::MoonshineMedium,
                format!(
                    "Strong accuracy with lower memory use — the smoothest everyday fit for your {computer_summary}."
                ),
            )
        } else {
            (
                SttModelId::MoonshineTiny,
                format!(
                    "Fastest and lightest option (~60 MB) so your {computer_summary} stays fast and responsive."
                ),
            )
        };
        ModelRecommendation { model, reason, computer_summary }
    }
}

/// Returns the cached hardware profile for the current machine.
pub fn current_profile() -> &'static HardwareProfile {
    static PROFILE: OnceLock<HardwareProfile> = OnceLock::new();
    PROFILE.get_or_init(detect_hardware)
}

/// Returns the cached hardware-matched model recommendation for this computer.
pub fn recommendation() -> &'static ModelRecommendation {
    static REC: OnceLock<ModelRecommendation> = OnceLock::new();
    REC.get_or_init(|| current_profile().recommend())
}

/// Convenience helper returning the recommended [`SttModelId`] for this machine.
pub fn recommended_model() -> SttModelId {
    recommendation().model
}

fn detect_hardware() -> HardwareProfile {
    let os = if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(windows) {
        "Windows"
    } else {
        "Linux"
    };
    let is_apple_silicon = cfg!(all(target_os = "macos", target_arch = "aarch64"));
    let arch = match std::env::consts::ARCH {
        "aarch64" if cfg!(target_os = "macos") => "Apple Silicon",
        "x86_64" if cfg!(target_os = "macos") => "Intel",
        "x86_64" => "x64",
        "aarch64" => "ARM64",
        other => other,
    };
    let logical_cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let total_ram_gb = detect_total_ram_gb().unwrap_or(8);

    HardwareProfile { os, arch, is_apple_silicon, total_ram_gb, logical_cores }
}

#[cfg(target_os = "macos")]
fn detect_total_ram_gb() -> Option<u32> {
    let mut mem_bytes: u64 = 0;
    let mut size = std::mem::size_of::<u64>();
    let name = b"hw.memsize\0";
    // SAFETY: `sysctlbyname` writes a single `u64` into `mem_bytes` when given its exact byte size.
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr().cast::<libc::c_char>(),
            (&mut mem_bytes as *mut u64).cast::<libc::c_void>(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc == 0 && mem_bytes > 0 {
        Some(((mem_bytes as f64 / (1024.0 * 1024.0 * 1024.0)).round() as u32).max(1))
    } else {
        None
    }
}

#[cfg(target_os = "linux")]
fn detect_total_ram_gb() -> Option<u32> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(((kb as f64 / (1024.0 * 1024.0)).round() as u32).max(1));
        }
    }
    None
}

#[cfg(windows)]
fn detect_total_ram_gb() -> Option<u32> {
    // Query physical RAM via `GlobalMemoryStatusEx` using a tiny local FFI declaration so we
    // don't need extra `windows-sys` features.
    #[repr(C)]
    struct MemoryStatusEx {
        dw_length: u32,
        dw_memory_load: u32,
        ull_total_phys: u64,
        ull_avail_phys: u64,
        ull_total_page_file: u64,
        ull_avail_page_file: u64,
        ull_total_virtual: u64,
        ull_avail_virtual: u64,
        ull_avail_extended_virtual: u64,
    }
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
    }
    let mut st = MemoryStatusEx {
        dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
        dw_memory_load: 0,
        ull_total_phys: 0,
        ull_avail_phys: 0,
        ull_total_page_file: 0,
        ull_avail_page_file: 0,
        ull_total_virtual: 0,
        ull_avail_virtual: 0,
        ull_avail_extended_virtual: 0,
    };
    // SAFETY: `st.dw_length` is initialized to the exact struct size as required by Win32.
    let ok = unsafe { GlobalMemoryStatusEx(&mut st) };
    if ok != 0 && st.ull_total_phys > 0 {
        Some(((st.ull_total_phys as f64 / (1024.0 * 1024.0 * 1024.0)).round() as u32).max(1))
    } else {
        None
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn detect_total_ram_gb() -> Option<u32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recommends_best_tier_for_each_hardware_class() {
        let apple_m = HardwareProfile {
            os: "macOS",
            arch: "Apple Silicon",
            is_apple_silicon: true,
            total_ram_gb: 16,
            logical_cores: 10,
        };
        assert_eq!(apple_m.accelerator_label(), "CoreML");
        assert_eq!(apple_m.recommend().model, SttModelId::ParakeetV3Int8);

        let intel_mac = HardwareProfile {
            os: "macOS",
            arch: "Intel",
            is_apple_silicon: false,
            total_ram_gb: 8,
            logical_cores: 4,
        };
        assert_eq!(intel_mac.accelerator_label(), "CPU");
        assert_eq!(intel_mac.recommend().model, SttModelId::MoonshineMedium);

        let modern_win = HardwareProfile {
            os: "Windows",
            arch: "x64",
            is_apple_silicon: false,
            total_ram_gb: 16,
            logical_cores: 8,
        };
        assert_eq!(modern_win.recommend().model, SttModelId::ParakeetV3Int8);

        let mid_win = HardwareProfile {
            os: "Windows",
            arch: "x64",
            is_apple_silicon: false,
            total_ram_gb: 8,
            logical_cores: 4,
        };
        assert_eq!(mid_win.recommend().model, SttModelId::MoonshineMedium);

        let old_laptop = HardwareProfile {
            os: "Windows",
            arch: "x64",
            is_apple_silicon: false,
            total_ram_gb: 4,
            logical_cores: 2,
        };
        assert_eq!(old_laptop.recommend().model, SttModelId::MoonshineTiny);
    }
}
