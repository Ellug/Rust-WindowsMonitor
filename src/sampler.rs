use crate::{
    gpu::{self, Gpu},
    nvidia::Nvidia,
    panel::Readings,
    settings::Settings,
    system::System,
};
use std::{
    sync::{Arc, Condvar, Mutex},
    thread,
    time::Duration,
};
use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging::PostMessageW};

#[derive(Clone, Copy, PartialEq)]
struct Config {
    seconds: u32,
    read_nv: bool,
    windows_gpu: bool,
}

impl Config {
    fn new(settings: &Settings, active: bool) -> Self {
        Self {
            seconds: if active { settings.seconds } else { 0 },
            read_nv: settings.direct_vram_temp,
            windows_gpu: settings.windows_gpu,
        }
    }
}

struct Sources {
    system: System,
    windows: Option<Gpu>,
    nvidia: Option<Nvidia>,
}

impl Sources {
    fn new(config: Config) -> Self {
        let nvidia = config.read_nv.then(Nvidia::open).flatten();
        let direct = !config.windows_gpu
            && nvidia
                .as_ref()
                .and_then(Nvidia::direct_bus)
                .is_some_and(gpu::only_discrete_adapter);
        Self {
            system: System::new(),
            windows: (!direct).then(Gpu::new),
            nvidia,
        }
    }

    fn sample(&mut self, first: bool) -> Readings {
        let (cpu, ram, temps) = self.system.sample();
        let mut result = Readings {
            cpu: if first { None } else { cpu },
            ram,
            cpu_temp: temps.cpu,
            ram_temp: temps.ram,
            ..Default::default()
        };
        if self.windows.is_none() {
            if let Some(sample) = self.nvidia.as_ref().and_then(Nvidia::sample) {
                result.gpu = Some(sample.load);
                result.gpu_temp = Some(sample.core);
                result.vram_temp = Some(sample.junction);
                result.vram = Some(display_memory(sample.memory));
                return result;
            }
        }
        // Unsupported GPU, user-selected Windows utilization or a failed
        // driver read. Stay on Windows for this session instead of retrying
        // a broken path and discarding the rate-counter baseline each tick.
        let gpu = self.windows.get_or_insert_with(Gpu::new);
        let (load, core, memory) = gpu.sample();
        result.gpu = load;
        result.gpu_temp = core.or(temps.gpu);
        result.vram = memory.map(display_memory);
        result.vram_temp = gpu
            .bus()
            .and_then(|bus| self.nvidia.as_ref()?.temperature(bus))
            .or(temps.vram);
        result
    }
}

fn display_memory((used, total): (u64, u64)) -> (u32, u32) {
    (tenths_gib(used), tenths_gib(total))
}

struct State {
    config: Config,
    latest: Readings,
    stop: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

pub struct Sampler(Arc<Shared>);

impl Sampler {
    pub fn start(window: HWND, settings: &Settings) -> Self {
        let hwnd = window as usize;
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                config: Config::new(settings, true),
                latest: Readings::default(),
                stop: false,
            }),
            wake: Condvar::new(),
        });
        let worker = shared.clone();

        // One overwriteable configuration and one sample. No queued work,
        // and no locks held across driver calls or resource destruction.
        thread::spawn(move || {
            let Shared { state: mutex, wake } = &*worker;
            let mut state = mutex.lock().unwrap();
            while !state.stop {
                state = wake
                    .wait_while(state, |s| s.config.seconds == 0 && !s.stop)
                    .unwrap();
                if state.stop {
                    break;
                }
                let config = state.config;
                drop(state);
                let mut sources = Sources::new(config);
                let mut first = true;
                loop {
                    let next = sources.sample(first);
                    let mut current = mutex.lock().unwrap();
                    if current.stop || current.config != config {
                        break;
                    }
                    current.latest = next;
                    unsafe {
                        PostMessageW(hwnd as HWND, super::SAMPLE, 0, 0);
                    }
                    // Establish the CPU and GPU rate baselines promptly.
                    let delay = if first {
                        Duration::from_millis(450)
                    } else {
                        Duration::from_secs(config.seconds.into())
                    };
                    first = false;
                    let (current, _) = wake
                        .wait_timeout_while(current, delay, |s| !s.stop && s.config == config)
                        .unwrap();
                    if current.stop || current.config != config {
                        break;
                    }
                }
                drop(sources);
                state = mutex.lock().unwrap();
            }
        });
        Self(shared)
    }

    pub fn configure(&self, settings: &Settings, active: bool) {
        self.0.state.lock().unwrap().config = Config::new(settings, active);
        self.0.wake.notify_one();
    }

    pub fn latest(&self) -> Readings {
        self.0.state.lock().unwrap().latest
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().stop = true;
        self.0.wake.notify_one();
    }
}

fn tenths_gib(bytes: u64) -> u32 {
    (bytes as f64 * 10.0 / 1_073_741_824.0).round() as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn memory_units_match_display_precision() {
        assert_eq!(tenths_gib(16_771_973_120), 156);
        assert_eq!(tenths_gib(1 << 30), 10);
        assert_eq!(tenths_gib(0), 0);
    }
}
