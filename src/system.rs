use std::ffi::CStr;
use std::mem::size_of;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
use windows_sys::Win32::System::{
    Memory::{
        MapViewOfFile, OpenFileMappingA, UnmapViewOfFile, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS,
    },
    SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
    Threading::GetSystemTimes,
};

pub struct System {
    previous: Option<Times>,
    hwinfo_retry: Instant,
    core_temp_retry: Instant,
}

#[derive(Default, Clone, Copy, Debug)]
pub struct Temperatures {
    pub cpu: Option<i32>,
    pub ram: Option<i32>,
    pub gpu: Option<i32>,
    pub vram: Option<i32>,
}

impl System {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            previous: Times::read(),
            hwinfo_retry: now,
            core_temp_retry: now,
        }
    }

    pub fn sample(&mut self) -> (Option<u8>, Option<u8>, Temperatures) {
        let current = Times::read();
        let cpu = self
            .previous
            .zip(current)
            .and_then(|(a, b)| b.usage_since(a));
        self.previous = current;

        let mut memory = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        let ram = (unsafe { GlobalMemoryStatusEx(&mut memory) } != 0)
            .then_some(memory.dwMemoryLoad.min(100) as u8);

        let now = Instant::now();
        let mut temps = probe(now, &mut self.hwinfo_retry, hwinfo).unwrap_or_default();
        if temps.cpu.is_none() {
            temps.cpu = probe(now, &mut self.core_temp_retry, core_temp);
        }
        (cpu, ram, temps)
    }
}

fn probe<T>(now: Instant, retry_at: &mut Instant, read: impl FnOnce() -> Option<T>) -> Option<T> {
    if now < *retry_at {
        return None;
    }
    let value = read();
    if value.is_none() {
        *retry_at = now + Duration::from_secs(10);
    }
    value
}

#[derive(Clone, Copy)]
struct Times {
    idle: u64,
    kernel: u64,
    user: u64,
}

impl Times {
    fn read() -> Option<Self> {
        let [mut idle, mut kernel, mut user] = [FILETIME::default(); 3];
        let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
        let ticks = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
        (ok != 0).then_some(Self {
            idle: ticks(idle),
            kernel: ticks(kernel),
            user: ticks(user),
        })
    }

    fn usage_since(self, last: Self) -> Option<u8> {
        // GetSystemTimes includes idle ticks in the kernel count.
        let kernel = self.kernel.checked_sub(last.kernel)?;
        let user = self.user.checked_sub(last.user)?;
        let total = kernel.checked_add(user)?;
        let busy = total.checked_sub(self.idle.checked_sub(last.idle)?)?;
        (total != 0).then(|| (100.0 * busy as f64 / total as f64).round() as u8)
    }
}

// Only open mappings created by an existing sensor application. Drop each view
// after sampling so a stopped provider cannot leave a frozen reading behind.
struct View {
    base: MEMORY_MAPPED_VIEW_ADDRESS,
    len: usize,
}

impl View {
    fn open(name: &CStr, len: usize) -> Option<Self> {
        unsafe {
            let handle = OpenFileMappingA(FILE_MAP_READ, 0, name.as_ptr().cast());
            if handle.is_null() {
                return None;
            }
            let base = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, len);
            CloseHandle(handle);
            if base.Value.is_null() {
                return None;
            }
            Some(Self { base, len })
        }
    }

    fn copy<const N: usize>(&self, offset: usize) -> Option<[u8; N]> {
        if offset.checked_add(N)? > self.len {
            return None;
        }
        // A byte array needs no alignment. Do not borrow another process's live data.
        let ptr = self.base.Value.cast::<u8>();
        Some(unsafe { ptr.add(offset).cast::<[u8; N]>().read_volatile() })
    }
}

impl Drop for View {
    fn drop(&mut self) {
        unsafe { UnmapViewOfFile(self.base) };
    }
}

fn degrees(value: f64, fahrenheit: bool) -> Option<i32> {
    let c = if fahrenheit {
        (value - 32.0) / 1.8
    } else {
        value
    };
    (1.0..=130.0).contains(&c).then(|| c.round() as i32)
}

fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

// CoreTempSharedData original prefix, common to both SDK versions.
// https://www.alcpu.com/CoreTemp/developers.html
const CORE_TEMP_SIZE: usize = 2686;

fn core_temp() -> Option<i32> {
    let view = View::open(c"CoreTempMappingObjectEx", CORE_TEMP_SIZE)
        .or_else(|| View::open(c"CoreTempMappingObject", CORE_TEMP_SIZE))?;
    hottest_core(&view.copy(0)?)
}

fn hottest_core(data: &[u8; CORE_TEMP_SIZE]) -> Option<i32> {
    let cores = word(data, 1536) as usize;
    let cpus = word(data, 1540) as usize;
    let count = cores.checked_mul(cpus)?;
    if cpus > 128 || !(1..=256).contains(&count) || data[2684] > 1 || data[2685] > 1 {
        return None;
    }
    (0..count)
        .filter_map(|i| {
            let mut value = f32::from_bits(word(data, 1544 + i * 4)) as f64;
            if data[2685] != 0 {
                let tj_max = word(data, 1024 + (i / cores) * 4);
                value = tj_max as f64 - value;
            }
            degrees(value, data[2684] != 0)
        })
        .max()
}

// HWiNFO SM2 uses packed structures. Version 2 appends UTF-8 labels and units.
// https://www.hwinfo.com/forum/threads/shared-memory-interface-v2.1032/
const HEADER_SIZE: usize = 44;
const READING_V1: usize = 316;
const READING_V2: usize = 460;
const MAX_SENSORS: usize = 1024;

struct Layout {
    sensors: usize,
    sensor_stride: usize,
    sensor_count: usize,
    readings: usize,
    reading_stride: usize,
    end: usize,
    v2: bool,
}

impl Layout {
    fn parse(header: &[u8; HEADER_SIZE], now: u64) -> Option<Self> {
        let poll = u64::from_le_bytes(header[12..20].try_into().ok()?);
        if &header[..4] != b"HWiS" || now.abs_diff(poll) > 60 {
            return None;
        }
        let version = word(header, 4);
        let (sensor_min, reading_min) = match version {
            1 => (264, READING_V1),
            2 => (392, READING_V2),
            _ => return None,
        };
        let sensors = word(header, 20) as usize;
        let sensor_stride = word(header, 24) as usize;
        let sensor_count = word(header, 28) as usize;
        let readings = word(header, 32) as usize;
        let reading_stride = word(header, 36) as usize;
        let reading_count = word(header, 40) as usize;
        let sensors_end = sensors.checked_add(sensor_stride.checked_mul(sensor_count)?)?;
        let end = readings.checked_add(reading_stride.checked_mul(reading_count)?)?;
        if sensors < HEADER_SIZE
            || sensor_stride < sensor_min
            || !(1..=MAX_SENSORS).contains(&sensor_count)
            || readings < sensors_end
            || reading_stride < reading_min
            || end > 8 * 1024 * 1024
        {
            return None;
        }
        Some(Self {
            sensors,
            sensor_stride,
            sensor_count,
            readings,
            reading_stride,
            end,
            v2: version == 2,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    Cpu,
    Dimm,
    Gpu,
    Other,
}

fn group(name: &[u8]) -> Group {
    if name.starts_with(b"CPU [#") {
        Group::Cpu
    } else if name.starts_with(b"GPU [#") {
        Group::Gpu
    } else if [
        b"DDR5 DIMM".as_slice(),
        b"DDR4 DIMM",
        b"DDR3 DIMM",
        b"DIMM",
        b"Memory DIMM",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
    {
        Group::Dimm
    } else {
        Group::Other
    }
}

fn hwinfo() -> Option<Temperatures> {
    const NAME: &CStr = c"Global\\HWiNFO_SENS_SM2";
    let header = View::open(NAME, HEADER_SIZE)?.copy::<HEADER_SIZE>(0)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    let layout = Layout::parse(&header, now)?;
    let view = View::open(NAME, layout.end)?;
    let mut groups = [Group::Other; MAX_SENSORS];
    let groups = &mut groups[..layout.sensor_count];
    for (index, slot) in groups.iter_mut().enumerate() {
        let offset = layout.sensors + index * layout.sensor_stride;
        // Use the original English name, independent of UI locale and renames.
        *slot = group(&view.copy::<128>(offset + 8)?);
    }

    let mut temps = Temperatures::default();
    for offset in (layout.readings..layout.end).step_by(layout.reading_stride) {
        let prefix = view.copy::<8>(offset)?;
        if word(&prefix, 0) != 1 {
            // SENSOR_TYPE_TEMP
            continue;
        }
        let Some(&source) = groups.get(word(&prefix, 4) as usize) else {
            continue;
        };
        if source == Group::Other {
            continue;
        }
        if layout.v2 {
            temps.add(source, &view.copy::<READING_V2>(offset)?);
        } else {
            temps.add(source, &view.copy::<READING_V1>(offset)?);
        }
    }
    // Avoid attaching another card's (or an iGPU's) reading to a busy adapter.
    temps.check_gpu(groups);
    // The publisher's mutex may require elevation. Verify a stable poll
    // timestamp and layout without ever waiting on the sensor application.
    (view.copy::<HEADER_SIZE>(0)? == header).then_some(temps)
}

impl Temperatures {
    fn add(&mut self, source: Group, record: &[u8]) {
        let Some(label) = record
            .get(12..140)
            .and_then(|s| CStr::from_bytes_until_nul(s).ok())
        else {
            return;
        };
        let target = match (source, label.to_bytes()) {
            (Group::Cpu, b"CPU Package" | b"CPU (Tctl/Tdie)" | b"CPU (Tdie)") => &mut self.cpu,
            (Group::Dimm, name) if dimm_temperature(name) => &mut self.ram,
            (Group::Gpu, b"GPU Temperature" | b"GPU Global Temperature") => &mut self.gpu,
            (
                Group::Gpu,
                b"GPU Memory Junction Temperature"
                | b"GPU Memory Temperature"
                | b"GPU HBM Temperature",
            ) => &mut self.vram,
            _ => return,
        };
        *target = (*target).max(temperature(record));
    }

    fn check_gpu(&mut self, groups: &[Group]) {
        if groups.iter().filter(|&&g| g == Group::Gpu).count() != 1 {
            self.gpu = None;
            self.vram = None;
        }
    }
}

fn dimm_temperature(name: &[u8]) -> bool {
    if matches!(name, b"SPD Hub Temperature" | b"DIMM Temperature") {
        return true;
    }
    // Older TSOD labels can include an index and an optional slot description,
    // e.g. "DIMM[0] Temperature" or "DIMM2 Temperature (P0 CHANNEL A/DIMM 1)".
    let Some(rest) = name.strip_prefix(b"DIMM") else {
        return false;
    };
    let rest = rest.strip_prefix(b" ").unwrap_or(rest);
    let rest = rest.strip_prefix(b"[").unwrap_or(rest);
    let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    let rest = &rest[digits..];
    let rest = rest.strip_prefix(b"]").unwrap_or(rest);
    digits > 0
        && (rest == b" Temperature"
            || (rest.starts_with(b" Temperature (") && rest.ends_with(b")")))
}

fn temperature(record: &[u8]) -> Option<i32> {
    let unit = record
        .get(444..460)
        .filter(|u| u[0] != 0)
        .or_else(|| record.get(268..284))?;
    let unit = CStr::from_bytes_until_nul(unit).ok()?.to_bytes();
    let fahrenheit = if unit.ends_with(b"F") || unit == "℉".as_bytes() {
        true
    } else if unit.ends_with(b"C") || unit == "℃".as_bytes() {
        false
    } else {
        return None;
    };
    degrees(
        f64::from_le_bytes(record.get(284..292)?.try_into().ok()?),
        fahrenheit,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_busy_time_excludes_idle_and_ignores_invalid_intervals() {
        let a = Times {
            idle: 20,
            kernel: 40,
            user: 10,
        };
        let b = Times {
            idle: 95,
            kernel: 120,
            user: 30,
        };
        assert_eq!(b.usage_since(a), Some(25));
        assert_eq!(a.usage_since(a), None);
        assert_eq!(a.usage_since(b), None);
    }

    #[test]
    fn core_temp_tracks_hottest_core_and_validates_counts() {
        let mut data = [0u8; CORE_TEMP_SIZE];
        data[1536] = 2;
        data[1540] = 1;
        data[1544..1548].copy_from_slice(&55f32.to_le_bytes());
        data[1548..1552].copy_from_slice(&61f32.to_le_bytes());
        assert_eq!(hottest_core(&data), Some(61));
        data[2685] = 1;
        data[1024] = 100;
        assert_eq!(hottest_core(&data), Some(45));
        data[1540] = 255;
        assert_eq!(hottest_core(&data), None);
    }

    #[test]
    fn hwinfo_checks_version_timestamp_and_layout_before_mapping() {
        let mut header = [0; HEADER_SIZE];
        header[..4].copy_from_slice(b"HWiS");
        header[4] = 2;
        header[12] = 100;
        for (index, word) in [48u32, 392, 1, 440, 460, 4].into_iter().enumerate() {
            let offset = 20 + index * 4;
            header[offset..offset + 4].copy_from_slice(&word.to_le_bytes());
        }
        assert_eq!(Layout::parse(&header, 105).unwrap().end, 2280);
        assert!(Layout::parse(&header, 200).is_none());
        header[4] = 3;
        assert!(Layout::parse(&header, 105).is_none());
        header[4] = 1;
        assert!(Layout::parse(&header, 105).is_some());
        header[..4].copy_from_slice(b"DEAD");
        assert!(Layout::parse(&header, 105).is_none());
        header[..4].copy_from_slice(b"HWiS");
        header[32..36].copy_from_slice(&80u32.to_le_bytes());
        assert!(Layout::parse(&header, 105).is_none());
        header[40..44].fill(255);
        assert!(Layout::parse(&header, 105).is_none());
    }

    fn reading(label: &[u8], temp: f64) -> [u8; READING_V2] {
        let mut data = [0u8; READING_V2];
        data[12..12 + label.len()].copy_from_slice(label);
        data[268..270].copy_from_slice(b"\xb0C");
        data[284..292].copy_from_slice(&temp.to_le_bytes());
        data
    }

    #[test]
    fn hwinfo_reads_legacy_and_localized_units() {
        let mut data = reading(b"CPU Package", 122.0);
        data[268..270].copy_from_slice(b"\xb0F");
        assert_eq!(temperature(&data[..READING_V1]), Some(50));
        data[444..447].copy_from_slice("℃".as_bytes());
        assert_eq!(temperature(&data), Some(122));
        assert_eq!(degrees(f64::NAN, false), None);
    }

    #[test]
    fn hwinfo_keeps_devices_separate_and_selects_the_hottest_dimm() {
        let mut temps = Temperatures::default();
        let cpu = group(b"CPU [#0]: Intel Core: DTS");
        let gpu = group(b"GPU [#0]: NVIDIA GeForce");
        let dimm = group(b"DDR5 DIMM [#1]: Module");
        temps.add(cpu, &reading(b"CPU Package", 71.0));
        temps.add(dimm, &reading(b"SPD Hub Temperature", 53.0));
        temps.add(dimm, &reading(b"SPD Hub Temperature", 42.0));
        temps.add(gpu, &reading(b"GPU Temperature", 60.0));
        temps.add(gpu, &reading(b"GPU Hot Spot Temperature", 87.0));
        temps.add(cpu, &reading(b"GPU Memory Junction Temperature", 90.0));
        temps.add(gpu, &reading(b"GPU Memory VRM Temperature", 100.0));
        assert_eq!(temps.vram, None);
        temps.add(gpu, &reading(b"GPU Memory Junction Temperature", 84.0));
        temps.check_gpu(&[cpu, dimm, gpu]);
        assert_eq!((temps.gpu, temps.vram), (Some(60), Some(84)));
        temps.check_gpu(&[gpu, group(b"GPU [#1]: Intel UHD")]);
        assert_eq!((temps.gpu, temps.vram), (None, None));
        assert_eq!((temps.cpu, temps.ram), (Some(71), Some(53)));
        assert!(dimm_temperature(b"DIMM[0] Temperature"));
        assert!(dimm_temperature(b"DIMM2 Temperature (P0 CHANNEL A/DIMM 1)"));
        assert!(!dimm_temperature(b"DIMM PMIC Temperature"));
    }
}
