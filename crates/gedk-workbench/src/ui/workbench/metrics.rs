//! Host utilization and Workbench redraw rate for the spare space in the strip.
#[cfg(test)]
use super::{css, DeskPalette, LABEL};
#[cfg(test)]
use gedk::prelude::*;
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Default, PartialEq)]
struct Usage {
    cpu: Option<u32>,
    gpu: Option<u32>,
    ram: Option<u32>,
}

#[cfg(target_os = "linux")]
fn gpu_reader() -> impl Fn() -> Option<u32> {
    let nvml = nvml_wrapper::Nvml::init().ok();
    let busy_files: Vec<_> = std::fs::read_dir("/sys/class/drm")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("card"))
        .map(|e| e.path().join("device/gpu_busy_percent"))
        .filter(|p| p.exists())
        .collect();
    move || {
        let nvidia = nvml.as_ref().into_iter().flat_map(|api| {
            (0..api.device_count().unwrap_or(0))
                .filter_map(|i| Some(api.device_by_index(i).ok()?.utilization_rates().ok()?.gpu))
        });
        let drm = busy_files.iter().filter_map(|path| {
            std::fs::read_to_string(path)
                .ok()?
                .trim()
                .parse::<u32>()
                .ok()
        });
        nvidia.chain(drm).filter(|&v| v <= 100).max()
    }
}

// Keep driver calls off the event loop. Join before a hot reload unloads the session.
struct Sampler {
    latest: Arc<Mutex<Usage>>,
    stop: mpsc::Sender<()>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Sampler {
    fn start() -> Self {
        let (stop, rx) = mpsc::channel();
        let latest = Arc::new(Mutex::new(Usage::default()));
        let output = latest.clone();
        let worker = thread::Builder::new()
            .name("workbench-usage".into())
            .spawn(move || {
                let mut system = sysinfo::System::new();
                system.refresh_cpu_usage();
                #[cfg(target_os = "linux")]
                let gpu = gpu_reader();
                #[cfg(not(target_os = "linux"))]
                let gpu = || None;
                while let Err(mpsc::RecvTimeoutError::Timeout) = rx.recv_timeout(INTERVAL) {
                    system.refresh_cpu_usage();
                    system.refresh_memory();
                    let total = system.total_memory();
                    let usage = Usage {
                        cpu: (!system.cpus().is_empty())
                            .then(|| system.global_cpu_usage().round() as u32),
                        gpu: gpu(),
                        ram: (total > 0).then(|| {
                            (100. * system.used_memory() as f64 / total as f64).round() as u32
                        }),
                    };
                    *output.lock().unwrap() = usage;
                }
            })
            .ok();
        Self {
            latest,
            stop,
            worker,
        }
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[derive(Default)]
pub(in crate::ui) struct Metrics {
    visible: bool,
    sampler: Option<Sampler>,
    baseline: Option<(Instant, u64)>,
    usage: Usage,
    fps: Option<u64>,
}

impl Metrics {
    pub(in crate::ui) fn tick(
        &mut self,
        now: Instant,
        frames: Option<u64>,
    ) -> (bool, Option<Instant>) {
        let Some(frames) = frames.filter(|_| self.visible) else {
            self.sampler = None;
            self.baseline = None;
            self.usage = Usage::default();
            self.fps = None;
            return (false, None);
        };
        let sampler = self.sampler.get_or_insert_with(Sampler::start);
        let (start, before) = *self.baseline.get_or_insert((now, frames));
        if now < start + INTERVAL {
            return (false, Some(start + INTERVAL));
        }
        let fps =
            (frames.saturating_sub(before) as f64 / (now - start).as_secs_f64()).round() as u64;
        let usage = *sampler.latest.lock().unwrap();
        let changed = self.usage != usage || self.fps != Some(fps);
        self.usage = usage;
        self.fps = Some(fps);
        self.baseline = Some((now, frames));
        (changed, Some(now + INTERVAL))
    }

    pub(super) fn snapshot(
        &mut self,
        width: f32,
        selected: bool,
        status: bool,
    ) -> Option<super::protocol::MetricsSnapshot> {
        let controls = if selected {
            super::SINGLE_ROW_WIDTH
        } else {
            560.
        };
        self.visible = selected && width >= controls + 320. + if status { 320. } else { 0. };
        if !self.visible || (self.fps.is_none() && self.usage == Usage::default()) {
            return None;
        }
        Some(super::protocol::MetricsSnapshot {
            cpu: self.usage.cpu,
            gpu: self.usage.gpu,
            ram: self.usage.ram,
            fps: self.fps.map(|n| n.min(9999) as u32),
        })
    }

    #[cfg(test)]
    pub(super) fn strip(
        &mut self,
        width: f32,
        selected: bool,
        status: bool,
        p: DeskPalette,
    ) -> Option<Div> {
        // Reserve room for both button banks, the counters and a readable status.
        let controls = if selected {
            super::SINGLE_ROW_WIDTH
        } else {
            560.
        };
        self.visible = width >= controls + 320. + if status { 320. } else { 0. };
        if !self.visible {
            return None;
        }
        let mut row = div()
            .id("workbench-metrics")
            .flex()
            .items_center()
            .flex_shrink_0()
            .gap(px(16.))
            .a11y_tooltip("System CPU, busiest GPU, RAM in use and Workbench frames per second");
        for (label, value) in [
            ("CPU", self.usage.cpu),
            ("GPU", self.usage.gpu),
            ("RAM", self.usage.ram),
            ("FPS", self.fps.map(|n| n.min(9999) as u32)),
        ] {
            let text = match value {
                None => "—".to_owned(),
                Some(n) if label == "FPS" => n.to_string(),
                Some(n) => format!("{n}%"),
            };
            row = row.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(css::line(LABEL, p.ink_dim, label))
                    .child(
                        div()
                            .w(px(32.))
                            .flex()
                            .justify_end()
                            .child(css::line(LABEL, p.ink, text)),
                    ),
            );
        }
        Some(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_leave_room_for_controls_and_status() {
        let p = crate::ui::theme::current().desk;
        let mut metrics = Metrics::default();
        assert!(metrics.strip(1024., false, false, p).is_some());
        assert!(metrics.strip(1024., true, false, p).is_none());
        assert!(metrics.strip(1360., true, false, p).is_some());
        assert!(metrics.strip(1360., true, true, p).is_none());
        assert!(metrics.strip(1896., true, true, p).is_some());
    }

    #[test]
    fn redraw_rate_uses_elapsed_time_and_resets_when_hidden() {
        let mut metrics = Metrics {
            visible: true,
            ..Default::default()
        };
        let start = Instant::now();
        assert_eq!(
            metrics.tick(start, Some(5)),
            (false, Some(start + INTERVAL))
        );
        let later = start + Duration::from_millis(1500);
        assert!(metrics.tick(later, Some(95)).0);
        assert_eq!(metrics.fps, Some(60));
        metrics.tick(later + INTERVAL, Some(95));
        assert_eq!(metrics.fps, Some(0));
        assert_eq!(metrics.tick(later + INTERVAL, None), (false, None));
        assert!(metrics.sampler.is_none());
        assert_eq!(metrics.fps, None);
    }
}
