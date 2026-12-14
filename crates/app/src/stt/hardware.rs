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
        if self.total_ram_gb == 0 {
            return format!("{} · RAM unknown", self.os);
        }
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
    let logical_cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    let total_ram_gb = ((memory().total_memory() + (1 << 29)) >> 30) as u32;

    HardwareProfile { os, arch, is_apple_silicon, total_ram_gb, logical_cores }
}

fn memory() -> sysinfo::System {
    let mut system = sysinfo::System::new();
    system.refresh_memory_specifics(sysinfo::MemoryRefreshKind::new().with_ram());
    system
}

// Conservative launch budgets including headroom for the reader, not measured model sizes.
pub fn budget_mib(model: SttModelId) -> u64 {
    match model {
        SttModelId::MoonshineTiny => 512,
        SttModelId::MoonshineMedium => 1536,
        SttModelId::ParakeetV3Int8 => 2560,
    }
}

pub fn available_mib() -> Option<u64> {
    let system = memory();
    // sysinfo 0.31 on macOS subtracts compressed pages from free + inactive,
    // even though those pages are already outside both pools.
    let available = if cfg!(target_os = "macos") {
        system.total_memory().saturating_sub(system.used_memory())
    } else {
        system.available_memory()
    };
    (system.total_memory() > 0).then_some(available >> 20)
}

// Presentation and Settings can redraw at display frequency. Only launch checks need fresh data.
pub fn recent_available_mib() -> Option<u64> {
    use std::time::{Duration, Instant};
    thread_local! {
        static SAMPLE: std::cell::Cell<Option<(Instant, Option<u64>)>> = const { std::cell::Cell::new(None) };
    }
    SAMPLE.with(|sample| {
        if let Some((time, value)) = sample.get()
            && time.elapsed() < Duration::from_secs(3)
        {
            return value;
        }
        let value = available_mib();
        sample.set(Some((Instant::now(), value)));
        value
    })
}

pub fn fits(model: SttModelId, available: Option<u64>) -> bool {
    available.is_none_or(|mib| mib >= budget_mib(model))
}

pub const LOW_MEMORY: &str = "Offline transcription unavailable due to low memory. Close other apps or download Moonshine Tiny in Settings › Present. Reading and recording can continue.";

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
