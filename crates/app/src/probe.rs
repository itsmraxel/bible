//! Pure-Rust benchmark probes (`BIBLE_RS_STARTUP_PROBE`, `BIBLE_RS_SCROLL_PROBE`,
//! `BIBLE_RS_SIDEBAR_PROBE`) printing JSON timing metrics for GPUI verification.

use std::collections::HashSet;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const WINDOW: Duration = Duration::from_millis(450);
const PERIOD: Duration = Duration::from_millis(900);
const SETTLE: Duration = Duration::from_millis(400);

fn epoch_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

/// Measures startup latency (window open, background init, next frame callback) and emits JSON.
pub struct StartupProbe {
    started_at: Instant,
    window_ready_ms: Option<f64>,
    init_work_ms: f64,
    init_applied_ms: Option<f64>,
    first_frame_built_ms: Option<f64>,
    printed: bool,
}

impl StartupProbe {
    pub fn from_env(started_at: Instant) -> Option<Self> {
        std::env::var_os("BIBLE_RS_STARTUP_PROBE")?;
        Some(Self {
            started_at,
            window_ready_ms: None,
            init_work_ms: 0.,
            init_applied_ms: None,
            first_frame_built_ms: None,
            printed: false,
        })
    }

    pub fn mark_window_ready(&mut self) {
        if self.window_ready_ms.is_none() {
            self.window_ready_ms = Some(self.started_at.elapsed().as_secs_f64() * 1000.0);
        }
    }

    pub fn mark_init_applied(&mut self, work: Duration) {
        self.init_work_ms = work.as_secs_f64() * 1000.;
        if self.init_applied_ms.is_none() {
            self.init_applied_ms = Some(self.started_at.elapsed().as_secs_f64() * 1000.0);
        }
    }

    pub fn mark_frame_built(&mut self) {
        if self.init_applied_ms.is_some() && self.first_frame_built_ms.is_none() {
            self.first_frame_built_ms = Some(self.started_at.elapsed().as_secs_f64() * 1000.0);
        }
    }

    /// Returns JSON report once both background init and the next frame callback have completed.
    pub fn try_finish(&mut self) -> Option<String> {
        if self.printed {
            return None;
        }
        let work = self.init_work_ms;
        let init_ms = self.init_applied_ms?;
        let built_ms = self.first_frame_built_ms?;
        let win_ms = self.window_ready_ms.unwrap_or(0.0);
        let presented_ms = self.started_at.elapsed().as_secs_f64() * 1000.0;
        let now_epoch = epoch_ms();
        self.printed = true;
        Some(format!(
            "{{\"engine\":\"gpui\",\"window_ready_ms\":{win_ms:.2},\"init_work_ms\":{work:.2},\"init_ms\":{init_ms:.2},\"first_frame_built_ms\":{built_ms:.2},\"next_frame_callback_ms\":{presented_ms:.2},\"first_frame_ms\":{presented_ms:.2},\"epoch_ms\":{now_epoch:.2}}}"
        ))
    }
}

/// Measures continuous scrolling across consecutive chapters (`BIBLE_RS_SCROLL_PROBE`).
pub struct ScrollProbe {
    redraw_retries: u32,
    target_frames: u32,
    frames_done: u32,
    last_frame: Option<Instant>,
    previous_top: Option<usize>,
    shell_build_ms: Vec<f64>,
    intervals_ms: Vec<f64>,
    chapters: HashSet<u16>,
}

impl ScrollProbe {
    pub fn from_env() -> Option<Self> {
        let raw = std::env::var("BIBLE_RS_SCROLL_PROBE").ok()?;
        let target_frames = raw.parse::<u32>().ok().filter(|&n| n >= 10).unwrap_or(900);
        Some(Self {
            redraw_retries: 0,
            target_frames,
            frames_done: 0,
            last_frame: None,
            previous_top: None,
            shell_build_ms: Vec::with_capacity(target_frames as usize),
            intervals_ms: Vec::with_capacity(target_frames as usize),
            chapters: HashSet::new(),
        })
    }

    /// A missed platform callback can otherwise strand the probe. Keep the gap in the report.
    pub fn retry_if_stalled(&mut self) -> bool {
        let stalled = self.last_frame.is_some_and(|t| t.elapsed() >= Duration::from_millis(250));
        if stalled {
            self.redraw_retries += 1;
        }
        stalled
    }

    pub fn record_frame(&mut self, frame_start: Instant, chapter_idx: u16, top: usize) -> Option<String> {
        if self.frames_done >= self.target_frames {
            return None;
        }
        let shell_build_ms = frame_start.elapsed().as_secs_f64() * 1000.0;
        // GPUI clamps the top row before the final item to fill the viewport.
        if self.previous_top.replace(top) == Some(top) && chapter_idx == bible_core::books::ChapterIdx::LAST.0
        {
            self.target_frames = self.frames_done;
            return Some(self.report(true));
        }
        self.shell_build_ms.push(shell_build_ms);
        if let Some(prev) = self.last_frame {
            self.intervals_ms.push(frame_start.duration_since(prev).as_secs_f64() * 1000.0);
        }
        self.last_frame = Some(frame_start);
        self.chapters.insert(chapter_idx);
        self.frames_done += 1;
        (self.frames_done == self.target_frames).then(|| self.report(false))
    }

    fn report(&mut self, reached_end: bool) -> String {
        let (mean, p50, p95, p99, max) = stats(&mut self.shell_build_ms);
        let (imean, ip50, ip95, _, imax) = stats(&mut self.intervals_ms);
        format!(
            "{{\"engine\":\"gpui\",\"frames\":{},\"reached_end\":{reached_end},\"redraw_retries\":{},\"chapters_crossed\":{},\"shell_build_ms\":{{\"mean\":{mean:.3},\"p50\":{p50:.3},\"p95\":{p95:.3},\"p99\":{p99:.3},\"max\":{max:.3}}},\"frame_interval_ms\":{{\"mean\":{imean:.3},\"p50\":{ip50:.3},\"p95\":{ip95:.3},\"max\":{imax:.3}}}}}",
            self.frames_done,
            self.redraw_retries,
            self.chapters.len(),
        )
    }
}

/// Measures sidebar toggle pacing and frame costs (`BIBLE_RS_SIDEBAR_PROBE=<n>`).
pub struct SidebarProbe {
    toggles_left: u32,
    next: Instant,
    toggled: Option<Instant>,
    last: Option<Instant>,
    renders_seen: u64,
    shell_build_ms: Vec<f64>,
    intervals: Vec<f64>,
    frames_per_toggle: Vec<u32>,
    renders_per_toggle: Vec<u64>,
    idle_frames: u32,
    trace: bool,
}

impl SidebarProbe {
    pub fn from_env() -> Option<Self> {
        let toggles = std::env::var("BIBLE_RS_SIDEBAR_PROBE").ok()?.parse().unwrap_or(8);
        Some(Self::new(toggles))
    }

    fn new(toggles: u32) -> Self {
        Self {
            toggles_left: toggles,
            next: Instant::now() + SETTLE,
            toggled: None,
            last: None,
            renders_seen: 0,
            shell_build_ms: Vec::new(),
            intervals: Vec::new(),
            frames_per_toggle: Vec::new(),
            renders_per_toggle: Vec::new(),
            idle_frames: 0,
            trace: std::env::var("BIBLE_RS_SIDEBAR_PROBE_TRACE").is_ok_and(|v| v == "1"),
        }
    }

    /// Returns `(should_toggle_now, delay_until_next_wake)`.
    pub fn begin(&mut self, now: Instant, renders: u64) -> (bool, Duration) {
        // Item layout follows Render::render. Charge it to the previous measured frame.
        if self.last.is_some()
            && let Some(total) = self.renders_per_toggle.last_mut()
        {
            *total += renders.saturating_sub(self.renders_seen);
        }
        self.renders_seen = renders;
        let toggle = self.toggles_left > 0 && now >= self.next;
        if toggle {
            self.toggles_left -= 1;
            self.next = now + PERIOD;
            self.toggled = Some(now);
            self.last = None;
            self.frames_per_toggle.push(0);
            self.renders_per_toggle.push(0);
        }
        (toggle, self.next.saturating_duration_since(now))
    }

    pub fn end(&mut self, start: Instant) -> Option<String> {
        match self.toggled.filter(|t| start.duration_since(*t) < WINDOW) {
            Some(_) => {
                let shell_build_ms = start.elapsed().as_secs_f64() * 1000.0;
                self.shell_build_ms.push(shell_build_ms);
                let interval = self.last.map(|last| start.duration_since(last).as_secs_f64() * 1000.0);
                if self.trace {
                    eprintln!(
                        "toggle={} interval_ms={:.3} build_ms={shell_build_ms:.3}",
                        self.frames_per_toggle.len(),
                        interval.unwrap_or_default()
                    );
                }
                self.intervals.extend(interval);
                self.last = Some(start);
                if let Some(f) = self.frames_per_toggle.last_mut() {
                    *f += 1;
                }
            }
            None if self.toggled.is_some() => {
                self.last = None;
                self.idle_frames += 1;
            }
            None => {}
        }
        let done = self.toggles_left == 0 && self.toggled.is_none_or(|t| start.duration_since(t) >= WINDOW);
        done.then(|| self.report())
    }

    fn report(&mut self) -> String {
        let (mean, p50, p95, p99, max) = stats(&mut self.shell_build_ms);
        let (imean, ip50, ip95, _, imax) = stats(&mut self.intervals);
        let samples = self.intervals.len();
        let long = self.intervals.iter().filter(|i| **i > ip50 * 1.5).count();
        format!(
            "{{\"engine\":\"gpui\",\"toggles\":{},\"frames_per_toggle\":{:?},\"block_renders_per_toggle\":{:?},\"shell_build_ms\":{{\"mean\":{mean:.3},\"p50\":{p50:.3},\"p95\":{p95:.3},\"p99\":{p99:.3},\"max\":{max:.3}}},\"frame_interval_ms\":{{\"mean\":{imean:.3},\"p50\":{ip50:.3},\"p95\":{ip95:.3},\"max\":{imax:.3}}},\"interval_samples\":{samples},\"long_intervals\":{long},\"idle_frames\":{}}}",
            self.frames_per_toggle.len(),
            self.frames_per_toggle,
            self.renders_per_toggle,
            self.idle_frames,
        )
    }
}

/// Mean, median, 95th and 99th percentiles and maximum (zeros when empty).
pub fn stats(v: &mut [f64]) -> (f64, f64, f64, f64, f64) {
    if v.is_empty() {
        return (0.0, 0.0, 0.0, 0.0, 0.0);
    }
    v.sort_by(f64::total_cmp);
    let pct = |p: f64| v[((v.len() as f64 - 1.0) * p).round() as usize];
    (v.iter().sum::<f64>() / v.len() as f64, pct(0.5), pct(0.95), pct(0.99), v[v.len() - 1])
}

#[test]
fn scroll_report_is_emitted_once() {
    let mut probe = ScrollProbe {
        redraw_retries: 0,
        target_frames: 2,
        frames_done: 0,
        last_frame: None,
        previous_top: None,
        shell_build_ms: vec![],
        intervals_ms: vec![],
        chapters: HashSet::new(),
    };
    assert!(probe.record_frame(Instant::now(), 0, 0).is_none());
    let json = probe.record_frame(Instant::now(), 1, 1).unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&json).unwrap()["frames"], 2);
    assert!(probe.record_frame(Instant::now(), 1, 1).is_none());

    probe.target_frames = 4500;
    let last = bible_core::books::ChapterIdx::LAST.0;
    assert!(probe.record_frame(Instant::now(), last, 5000).is_none());
    let end = probe.record_frame(Instant::now(), last, 5000).unwrap();
    let report: serde_json::Value = serde_json::from_str(&end).unwrap();
    assert_eq!(report["reached_end"], true);
    assert_eq!(report["frames"], 3);
    assert!(probe.record_frame(Instant::now(), last, 5000).is_none());
}

#[test]
fn sidebar_counts_layout_after_each_toggle() {
    let mut probe = SidebarProbe::new(2);
    let start = probe.next;
    for (i, count) in [4756, 4766, 4787].into_iter().enumerate() {
        let time = start + PERIOD * i as u32;
        probe.begin(time, count);
        if let Some(json) = probe.end(time) {
            let report = serde_json::from_str::<serde_json::Value>(&json).unwrap();
            assert_eq!(report["block_renders_per_toggle"], serde_json::json!([10, 21]));
            assert_eq!(report["interval_samples"], 0);
            return;
        }
    }
    panic!("missing report");
}
