//! Sample the driver in-process. No helper executables or additional timers.

mod perflib;
use perflib::EngineCounters;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null_mut;
use windows_sys::core::s;
use windows_sys::Wdk::Graphics::Direct3D::{
    D3DKMTCloseAdapter, D3DKMTEnumAdapters, D3DKMTOpenAdapterFromLuid, D3DKMTQueryAdapterInfo,
    D3DKMT_ADAPTERADDRESS, D3DKMT_ADAPTER_PERFDATA, D3DKMT_CLOSEADAPTER, D3DKMT_ENUMADAPTERS,
    D3DKMT_OPENADAPTERFROMLUID, D3DKMT_QUERYADAPTERINFO, D3DKMT_SEGMENTSIZEINFO,
    KMTQAITYPE_ADAPTERADDRESS, KMTQAITYPE_ADAPTERPERFDATA, KMTQAITYPE_GETSEGMENTSIZE,
};
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE, LUID};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExA, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

type Device = *mut c_void;
type GpuSample = (Option<u8>, Option<i32>, Option<(u64, u64)>);
type AdapterId = ([u32; 2], u32);

// Keep Windows' multi-GPU selection when there is more than one large
// dedicated framebuffer. Small UMA reservations (e.g. 128 MiB) are common.
pub fn only_discrete_adapter(bus: u32) -> bool {
    let mut list = D3DKMT_ENUMADAPTERS::default();
    if unsafe { D3DKMTEnumAdapters(&mut list) } != 0 {
        return false;
    }
    let mut found = false;
    let mut ambiguous = list.NumAdapters as usize > list.Adapters.len();
    for entry in list.Adapters.iter().take(list.NumAdapters as usize) {
        let engine = Engine {
            luid: [entry.AdapterLuid.LowPart, entry.AdapterLuid.HighPart as u32],
            physical: 0,
            index: 0,
        };
        let info = AdapterInfo::read(engine, entry.hAdapter);
        unsafe {
            D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER {
                hAdapter: entry.hAdapter,
            });
        }
        if info.capacity.is_some_and(|size| size > 512 * 1024 * 1024) {
            ambiguous |= found || info.bus != Some(bus);
            found = true;
        }
    }
    found && !ambiguous
}

pub struct Gpu {
    windows: Option<EngineCounters>,
    nvidia: Option<Nvml>,
    misses: u8,
    adapter: Option<AdapterInfo>,
}

impl Gpu {
    pub fn new() -> Self {
        let windows = EngineCounters::open();
        let nvidia = if windows.is_none() {
            Nvml::open()
        } else {
            None
        };
        Self {
            windows,
            nvidia,
            misses: 0,
            adapter: None,
        }
    }

    /// Utilization percentage, GPU temperature in °C, and dedicated VRAM
    /// (used bytes, total bytes), all for the same adapter.
    pub fn sample(&mut self) -> GpuSample {
        // Prefer the low-memory Windows path. Allow two observations to
        // establish a rate baseline before considering a driver fallback.
        if let Some(counters) = &mut self.windows {
            let data = sample_windows(counters, &mut self.adapter);
            if data.1.is_some() {
                self.misses = 0;
                return data;
            }
            self.misses = self.misses.saturating_add(1);
            if self.misses == 3 {
                if let Some(nvml) = Nvml::open() {
                    let fallback = nvml.sample();
                    if fallback.0.is_some() && (fallback.1.is_some() || data.0.is_none()) {
                        self.windows = None;
                        self.nvidia = Some(nvml);
                        self.adapter = None;
                        return fallback;
                    }
                }
            }
            return data;
        }
        self.nvidia.as_ref().map(Nvml::sample).unwrap_or_default()
    }

    pub fn bus(&self) -> Option<u32> {
        self.adapter.as_ref()?.bus
    }
}

fn sample_windows(counters: &mut EngineCounters, adapter: &mut Option<AdapterInfo>) -> GpuSample {
    let Some((engine, load, used)) = counters.sample() else {
        *adapter = None;
        return GpuSample::default();
    };
    let temperature = engine.temperature(adapter);
    let memory = used
        .zip(adapter.as_ref().and_then(|a| a.capacity))
        .filter(|(used, total)| used <= total);
    (Some(load), temperature, memory)
}

struct AdapterInfo {
    luid: [u32; 2],
    physical: u32,
    bus: Option<u32>,
    capacity: Option<u64>,
}

impl AdapterInfo {
    fn read(engine: Engine, handle: u32) -> Self {
        let mut sizes = D3DKMT_SEGMENTSIZEINFO::default();
        let mut query = D3DKMT_QUERYADAPTERINFO {
            hAdapter: handle,
            Type: KMTQAITYPE_GETSEGMENTSIZE,
            pPrivateDriverData: std::ptr::addr_of_mut!(sizes).cast(),
            PrivateDriverDataSize: size_of::<D3DKMT_SEGMENTSIZEINFO>() as u32,
        };
        let got_sizes = unsafe { D3DKMTQueryAdapterInfo(&mut query) } == 0;
        let total = sizes.DedicatedVideoMemorySize;
        let mut address = D3DKMT_ADAPTERADDRESS::default();
        let mut query = D3DKMT_QUERYADAPTERINFO {
            hAdapter: handle,
            Type: KMTQAITYPE_ADAPTERADDRESS,
            pPrivateDriverData: std::ptr::addr_of_mut!(address).cast(),
            PrivateDriverDataSize: size_of::<D3DKMT_ADAPTERADDRESS>() as u32,
        };
        let got_address = unsafe { D3DKMTQueryAdapterInfo(&mut query) } == 0;
        Self {
            luid: engine.luid,
            physical: engine.physical,
            bus: (got_address && address.BusNumber <= 255).then_some(address.BusNumber),
            capacity: (got_sizes && total > 0).then_some(total),
        }
    }
}

struct Library(HMODULE);

impl Drop for Library {
    fn drop(&mut self) {
        unsafe { FreeLibrary(self.0) };
    }
}

#[derive(Default)]
#[repr(C)]
struct Utilization {
    gpu: u32,
    memory: u32,
}

#[repr(C)]
#[derive(Default)]
struct Memory {
    total: u64,
    free: u64,
    used: u64,
}

type InitOrShutdown = unsafe extern "C" fn() -> i32;
type Count = unsafe extern "C" fn(*mut u32) -> i32;
type DeviceByIndex = unsafe extern "C" fn(u32, *mut Device) -> i32;
type GetUtilization = unsafe extern "C" fn(Device, *mut Utilization) -> i32;
type GetTemperature = unsafe extern "C" fn(Device, u32, *mut u32) -> i32;
type GetMemory = unsafe extern "C" fn(Device, *mut Memory) -> i32;

struct Nvml {
    _library: Library,
    shutdown: InitOrShutdown,
    utilization: GetUtilization,
    temperature: GetTemperature,
    memory: Option<GetMemory>,
    devices: Vec<Device>,
}

impl Nvml {
    fn open() -> Option<Self> {
        // SAFETY: resolve the matching NVML C ABI for each export. The Library
        // guard outlives all function pointers and drops after nvmlShutdown.
        unsafe {
            let module = LoadLibraryExA(s!("nvml.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if module.is_null() {
                return None;
            }
            let library = Library(module);
            macro_rules! symbol {
                ($name:literal, $ty:ty) => {{
                    let address = GetProcAddress(module, s!($name))?;
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(address)
                }};
            }
            let init = symbol!("nvmlInit_v2", InitOrShutdown);
            let shutdown = symbol!("nvmlShutdown", InitOrShutdown);
            let count = symbol!("nvmlDeviceGetCount_v2", Count);
            let device_by_index = symbol!("nvmlDeviceGetHandleByIndex_v2", DeviceByIndex);
            let utilization = symbol!("nvmlDeviceGetUtilizationRates", GetUtilization);
            let temperature = symbol!("nvmlDeviceGetTemperature", GetTemperature);
            let memory = GetProcAddress(module, s!("nvmlDeviceGetMemoryInfo")).map(|address| {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, GetMemory>(address)
            });
            if init() != 0 {
                return None;
            }
            let mut nvml = Self {
                _library: library,
                shutdown,
                utilization,
                temperature,
                memory,
                devices: Vec::new(),
            };
            let mut n = 0;
            if count(&mut n) != 0 {
                return None;
            }
            for i in 0..n {
                let mut handle = null_mut();
                if device_by_index(i, &mut handle) == 0 && !handle.is_null() {
                    nvml.devices.push(handle);
                }
            }
            (!nvml.devices.is_empty()).then_some(nvml)
        }
    }

    fn sample(&self) -> GpuSample {
        // Keep all readings on the same device, preferring the busiest GPU.
        let mut selected = self.devices[0];
        let mut usage = None;
        for &device in &self.devices {
            let mut rates = Utilization::default();
            if unsafe { (self.utilization)(device, &mut rates) } == 0
                && rates.gpu <= 100
                && Some(rates.gpu as u8) > usage
            {
                selected = device;
                usage = Some(rates.gpu as u8);
            }
        }
        let mut celsius = 0;
        let ok = unsafe { (self.temperature)(selected, 0, &mut celsius) } == 0;
        let temperature = (ok && (1..=150).contains(&celsius)).then_some(celsius as i32);
        let memory = self.memory.and_then(|get_memory| {
            let mut data = Memory::default();
            let ok = unsafe { get_memory(selected, &mut data) } == 0;
            (ok && data.total > 0 && data.used <= data.total).then_some((data.used, data.total))
        });
        (usage, temperature, memory)
    }
}

impl Drop for Nvml {
    fn drop(&mut self) {
        unsafe { (self.shutdown)() };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Engine {
    luid: [u32; 2],
    physical: u32,
    index: u32,
}

impl Engine {
    fn parse(name: &str) -> Option<Self> {
        let (_, suffix) = name.split_once("_luid_")?;
        let (adapter, suffix) = suffix.split_once("_eng_")?;
        let (luid, physical) = Self::parse_adapter(adapter)?;
        let index = suffix.split('_').next()?.parse().ok()?;
        Some(Self {
            luid,
            physical,
            index,
        })
    }

    fn parse_adapter(suffix: &str) -> Option<AdapterId> {
        let (high, suffix) = suffix.split_once('_')?;
        let (low, physical) = suffix.split_once("_phys_")?;
        let hex = |s: &str| u32::from_str_radix(s.strip_prefix("0x")?, 16).ok();
        Some(([hex(low)?, hex(high)?], physical.parse().ok()?))
    }

    fn adapter(self) -> AdapterId {
        (self.luid, self.physical)
    }

    // Query static adapter information only when switching GPUs.
    fn temperature(self, cached: &mut Option<AdapterInfo>) -> Option<i32> {
        let mut adapter = D3DKMT_OPENADAPTERFROMLUID {
            AdapterLuid: LUID {
                LowPart: self.luid[0],
                HighPart: self.luid[1] as i32,
            },
            hAdapter: 0,
        };
        if unsafe { D3DKMTOpenAdapterFromLuid(&mut adapter) } != 0 {
            *cached = None;
            return None;
        }
        if cached
            .as_ref()
            .is_none_or(|a| a.luid != self.luid || a.physical != self.physical)
        {
            *cached = Some(AdapterInfo::read(self, adapter.hAdapter));
        }
        let mut data = D3DKMT_ADAPTER_PERFDATA {
            PhysicalAdapterIndex: self.physical,
            ..Default::default()
        };
        let mut query = D3DKMT_QUERYADAPTERINFO {
            hAdapter: adapter.hAdapter,
            Type: KMTQAITYPE_ADAPTERPERFDATA,
            pPrivateDriverData: std::ptr::addr_of_mut!(data).cast(),
            PrivateDriverDataSize: size_of::<D3DKMT_ADAPTER_PERFDATA>() as u32,
        };
        let got_temperature = unsafe { D3DKMTQueryAdapterInfo(&mut query) } == 0;
        unsafe {
            D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER {
                hAdapter: adapter.hAdapter,
            })
        };
        if got_temperature && (1..=1500).contains(&data.Temperature) {
            Some(((data.Temperature + 5) / 10) as i32)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_processes_on_same_engine_and_adapter() {
        let name = "pid_44_luid_0x00000001_0x0000ABCD_phys_0_eng_2_engtype_3D";
        let id = Engine::parse(name).unwrap();
        assert_eq!(id.luid, [0xabcd, 1]);
        assert_eq!(
            Engine::parse_adapter("0x00000001_0x0000ABCD_phys_0"),
            Some(id.adapter())
        );
        assert_ne!(
            Engine::parse_adapter("0x00000001_0x0000ABCD_phys_1"),
            Some(id.adapter())
        );
        assert_ne!(
            Engine::parse_adapter("0x00000000_0x0000ABCD_phys_0"),
            Some(id.adapter())
        );
        assert_eq!(Engine::parse(&name.replace("44", "123")), Some(id));
        assert_ne!(Engine::parse(&name.replace("eng_2", "eng_3")), Some(id));
        assert_ne!(Engine::parse(&name.replace("phys_0", "phys_1")), Some(id));
        assert_eq!(Engine::parse("_Total"), None);
    }

    #[test]
    #[ignore = "requires live Windows GPU counters and/or an NVIDIA driver"]
    fn live_readings() {
        let nvml = Nvml::open().map(|nvml| nvml.sample());
        let mut adapter = None;
        let windows = EngineCounters::open().map(|mut counters| {
            counters.sample();
            std::thread::sleep(std::time::Duration::from_secs(1));
            sample_windows(&mut counters, &mut adapter)
        });
        if let Some(bus) = adapter.and_then(|a| a.bus) {
            println!(
                "Windows GPU bus {bus}, single discrete {}",
                only_discrete_adapter(bus)
            );
        }
        println!("GPU %, °C, VRAM (used bytes, total bytes): NVML {nvml:?}, Windows {windows:?}");
        assert!(nvml.and_then(|s| s.0).is_some() || windows.and_then(|s| s.0).is_some());
    }
}
