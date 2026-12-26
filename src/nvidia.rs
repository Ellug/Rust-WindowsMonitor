//! NVAPI readings for supported GeForce cards. The extended sensor table
//! is driver-specific. Only use a known GPU family and a matching PCI bus.
//! Channel references: LibreHardwareMonitor's Hardware/Gpu/NvidiaGpu.cs.
use std::{ffi::c_void, mem::size_of, ptr::null_mut};
use windows_sys::{
    core::s,
    Win32::{
        Foundation::{FreeLibrary, HMODULE},
        System::LibraryLoader::{GetProcAddress, LoadLibraryExA, LOAD_LIBRARY_SEARCH_SYSTEM32},
    },
};

type Handle = *mut c_void;
type Query = unsafe extern "C" fn(u32) -> *mut c_void;
type Init = unsafe extern "C" fn() -> i32;
type Enum = unsafe extern "C" fn(*mut Handle, *mut u32) -> i32;
type Name = unsafe extern "C" fn(Handle, *mut u8) -> i32;
type Bus = unsafe extern "C" fn(Handle, *mut u32) -> i32;
type GetSensors = unsafe extern "C" fn(Handle, *mut Sensors) -> i32;

// NV_GPU_DYNAMIC_PSTATES_INFO_EX v1 and NV_GPU_MEMORY_INFO_EX v1.
#[repr(C)]
#[derive(Default)]
struct Utilization {
    version: u32,
    flags: u32,
    domains: [[u32; 2]; 8],
}

#[repr(C)]
#[derive(Default)]
struct VideoMemory {
    version: u32,
    dedicated: u64,
    available: u64,
    system: u64,
    shared: u64,
    free: u64,
    eviction_and_promotion: [u64; 4],
}

type GetLoad = unsafe extern "C" fn(Handle, *mut Utilization) -> i32;
type GetMemory = unsafe extern "C" fn(Handle, *mut VideoMemory) -> i32;

#[derive(Debug)]
pub struct Sample {
    pub load: u8,
    pub core: i32,
    pub junction: i32,
    pub memory: (u64, u64),
}

fn degrees(raw: i32) -> Option<i32> {
    if !(256..=150 * 256).contains(&raw) {
        return None;
    }
    Some((raw + 128) / 256)
}

impl VideoMemory {
    fn used_total(&self) -> Option<(u64, u64)> {
        // Use the available framebuffer for both terms, excluding the
        // hardware reservation just like the WDDM dedicated memory counter.
        if self.available == 0 || self.available > self.dedicated {
            return None;
        }
        Some((self.available.checked_sub(self.free)?, self.available))
    }
}

#[repr(C)]
#[derive(Default)]
struct Sensors {
    version: u32,
    mask: u32,
    reserved: [i32; 8],
    values: [i32; 32],
}

struct Library(HMODULE);
impl Drop for Library {
    fn drop(&mut self) {
        unsafe {
            FreeLibrary(self.0);
        }
    }
}

pub struct Nvidia {
    _module: Library,
    unload: Init,
    read: GetSensors,
    load: Option<GetLoad>,
    memory: Option<GetMemory>,
    adapters: Vec<(u32, Handle, usize)>,
}

fn channel(name: &str) -> Option<usize> {
    let card = name.strip_prefix("NVIDIA ").unwrap_or(name);
    let suffix = card.strip_prefix("GeForce RTX ")?;
    if suffix.starts_with("50") {
        Some(2)
    } else if suffix.starts_with("40") {
        Some(7)
    } else if suffix.starts_with("30") {
        Some(9)
    } else {
        None
    }
}

impl Nvidia {
    pub fn open() -> Option<Self> {
        // Resolve only read-only entry points in the installed system driver.
        unsafe {
            let dll = LoadLibraryExA(s!("nvapi64.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if dll.is_null() {
                return None;
            }
            let library = Library(dll);
            let query: Query =
                std::mem::transmute(GetProcAddress(dll, s!("nvapi_QueryInterface"))?);
            macro_rules! get {
                ($id:expr,$ty:ty) => {{
                    let ptr = query($id);
                    if ptr.is_null() {
                        return None;
                    }
                    std::mem::transmute::<*mut c_void, $ty>(ptr)
                }};
            }
            let init = get!(0x0150e828, Init);
            let unload = get!(0xd22bdd7e, Init);
            let list = get!(0xe5ac921f, Enum);
            let name = get!(0xceee8e9f, Name);
            let bus = get!(0x1be0b8e5, Bus);
            let read = get!(0x65fe3aad, GetSensors);
            let load = query(0x60ded2ed);
            let memory = query(0xc0599498);
            if init() != 0 {
                return None;
            }
            let mut this = Self {
                _module: library,
                unload,
                read,
                load: (!load.is_null()).then(|| std::mem::transmute::<*mut c_void, GetLoad>(load)),
                memory: (!memory.is_null())
                    .then(|| std::mem::transmute::<*mut c_void, GetMemory>(memory)),
                adapters: Vec::new(),
            };
            let mut handles = [null_mut(); 64];
            let mut count = 0;
            if list(handles.as_mut_ptr(), &mut count) != 0 {
                return None;
            }
            for &device in handles.get(..count as usize)? {
                let mut text = [0u8; 64];
                let mut id = 0;
                if device.is_null()
                    || name(device, text.as_mut_ptr()) != 0
                    || bus(device, &mut id) != 0
                {
                    continue;
                }
                if let Some(index) = std::str::from_utf8(&text).ok().and_then(channel) {
                    this.adapters.push((id, device, index));
                }
            }
            (!this.adapters.is_empty()).then_some(this)
        }
    }

    // Only select the direct path for a single known RTX 50 adapter. On other
    // generations the core channel in this extended sensor table differs.
    pub fn direct_bus(&self) -> Option<u32> {
        match self.adapters.as_slice() {
            [(bus, _, 2)] if self.load.is_some() && self.memory.is_some() => Some(*bus),
            _ => None,
        }
    }

    pub fn sample(&self) -> Option<Sample> {
        let &(_, device, 2) = self.adapters.first()? else {
            return None;
        };
        let mut usage = Utilization {
            version: (1 << 16) | size_of::<Utilization>() as u32,
            ..Default::default()
        };
        let mut video = VideoMemory {
            version: (1 << 16) | size_of::<VideoMemory>() as u32,
            ..Default::default()
        };
        if unsafe { (self.load?)(device, &mut usage) } != 0
            || unsafe { (self.memory?)(device, &mut video) } != 0
        {
            return None;
        }
        // Domain zero reports GPU activity over the last second. Other
        // domains include bus traffic and must not be counted as GPU time.
        let [flags, percent] = usage.domains[0];
        if flags & 1 == 0 || percent > 100 {
            return None;
        }
        let table = self.sensors(device, 2)?;
        Some(Sample {
            load: percent as u8,
            core: degrees(table.values[1])?,
            junction: degrees(table.values[2])?,
            memory: video.used_total()?,
        })
    }

    pub fn temperature(&self, bus: u32) -> Option<i32> {
        let mut matching = self.adapters.iter().filter(|a| a.0 == bus);
        let &(_, device, index) = matching.next()?;
        if matching.next().is_some() {
            return None;
        }
        degrees(self.sensors(device, index)?.values[index])
    }

    fn sensors(&self, device: Handle, index: usize) -> Option<Sensors> {
        let mut table = Sensors {
            version: (2 << 16) | size_of::<Sensors>() as u32,
            mask: (1 << (index + 1)) - 1,
            ..Default::default()
        };
        if unsafe { (self.read)(device, &mut table) } != 0 {
            return None;
        }
        Some(table)
    }
}

impl Drop for Nvidia {
    fn drop(&mut self) {
        unsafe {
            (self.unload)();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_unsupported_cards() {
        assert_eq!(channel("NVIDIA GeForce RTX 5070 Ti"), Some(2));
        assert_eq!(channel("GeForce GTX 1080"), None);
        assert_eq!(channel("GeForce RTX 6090"), None);
        assert_eq!(size_of::<Sensors>(), 168);
        assert_eq!(size_of::<Utilization>(), 72);
        assert_eq!(size_of::<VideoMemory>(), 80);
    }

    #[test]
    fn excludes_the_reserved_framebuffer_and_rejects_bad_sensors() {
        let mut memory = VideoMemory {
            dedicated: 1000,
            available: 950,
            free: 200,
            ..Default::default()
        };
        assert_eq!(memory.used_total(), Some((750, 950)));
        memory.free = 960;
        assert_eq!(memory.used_total(), None);
        assert_eq!(degrees(0), None);
        assert_eq!(degrees(255 * 256), None);
        assert_eq!(degrees(51 * 256 + 128), Some(52));
    }

    #[test]
    #[ignore = "requires a compatible RTX driver"]
    fn live_memory_temperature() {
        let sensor = Nvidia::open().expect("No compatible adapter");
        if sensor.direct_bus().is_some() {
            let sample = sensor.sample().expect("failed to read RTX directly");
            println!("NVAPI {sample:?}");
        }
        for (bus, _, _) in &sensor.adapters {
            println!(
                "PCI bus {} VRAM temperature {:?}",
                bus,
                sensor.temperature(*bus)
            );
        }
    }
}
