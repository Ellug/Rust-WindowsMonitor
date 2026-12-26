//! Read GPU Engine and GPU Adapter Memory directly through Windows PerfLib V2.

use super::{AdapterId, Engine};
use std::mem::size_of;
use std::ptr::{null, null_mut};
use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{ERROR_NOT_ENOUGH_MEMORY, HANDLE};
use windows_sys::Win32::System::Performance::{
    PerfAddCounters, PerfCloseQueryHandle, PerfOpenQueryHandle, PerfQueryCounterData,
    PERF_COUNTER_DATA, PERF_COUNTER_HEADER, PERF_COUNTER_IDENTIFIER, PERF_DATA_HEADER,
    PERF_INSTANCE_HEADER, PERF_MULTIPLE_INSTANCES, PERF_MULTI_INSTANCES,
};

// PERF_COUNTER_IDENTIFIER followed by the UTF-16 wildcard and padding.
#[repr(C, align(8))]
struct Request {
    id: PERF_COUNTER_IDENTIFIER,
    wildcard: [u16; 4],
}

#[derive(Default)]
struct Snapshot {
    time: i64,
    readings: Vec<Reading>,
}

pub(super) struct EngineCounters {
    engines: Query,
    memory: Option<Query>,
    usage: Vec<(AdapterId, u64)>,
    totals: Vec<(Engine, u64)>,
    buffer: Vec<u64>,
    previous: Snapshot,
    current: Snapshot,
}

impl EngineCounters {
    pub(super) fn open() -> Option<Self> {
        // Both sets use counter ID 2. Keep memory optional, so an unsupported
        // adapter memory counter never prevents sampling GPU load.
        Some(Self {
            engines: Query::open(0x978c167d_4764_4d9c_9824_14747351dc81)?,
            memory: Query::open(0xbe2139c7_ab81_424d_b107_d87f7c9322ac),
            usage: Vec::new(),
            totals: Vec::new(),
            buffer: Vec::new(),
            previous: Snapshot::default(),
            current: Snapshot::default(),
        })
    }

    pub(super) fn sample(&mut self) -> Option<(Engine, u8, Option<u64>)> {
        let packet = self.engines.read(&mut self.buffer)?;
        self.current.parse(packet)?;
        if self.read_usage().is_none() {
            self.usage.clear();
        }
        let result = self
            .current
            .busiest(&self.previous, &self.usage, &mut self.totals);
        std::mem::swap(&mut self.previous, &mut self.current);
        result
    }

    fn read_usage(&mut self) -> Option<()> {
        // Reuse the larger engine buffer for this small raw byte counter.
        let packet = self.memory.as_ref()?.read(&mut self.buffer)?;
        let mut ascii = [0; 128];
        parse_instances(packet, &mut self.usage, |wide, _, bytes| {
            let name = decode_name(wide, &mut ascii)?;
            let adapter = Engine::parse_adapter(name.strip_prefix("luid_")?)?;
            Some((adapter, bytes))
        })?;
        Some(())
    }
}

struct Query(HANDLE);

impl Query {
    fn open(set: u128) -> Option<Self> {
        let mut query = null_mut();
        if unsafe { PerfOpenQueryHandle(null(), &mut query) } != 0 {
            return None;
        }
        let counters = Self(query);
        let bytes = size_of::<Request>() as u32;
        let mut request = Request {
            id: PERF_COUNTER_IDENTIFIER {
                CounterSetGuid: GUID::from_u128(set),
                CounterId: 2,
                InstanceId: u32::MAX,
                Size: bytes,
                ..Default::default()
            },
            wildcard: [b'*' as u16, 0, 0, 0],
        };
        let result =
            unsafe { PerfAddCounters(query, std::ptr::addr_of_mut!(request).cast(), bytes) };
        (result == 0 && request.id.Status == 0).then_some(counters)
    }

    fn read<'a>(&self, buffer: &'a mut Vec<u64>) -> Option<&'a [u8]> {
        // A process can create extra instances between sizing and collection.
        // Reuse the last allocation and allow bounded retries.
        for _ in 0..4 {
            let capacity = (buffer.len() * 8) as u32;
            let ptr = if capacity == 0 {
                null_mut()
            } else {
                buffer.as_mut_ptr().cast()
            };
            let mut bytes = 0;
            let status = unsafe { PerfQueryCounterData(self.0, ptr, capacity, &mut bytes) };
            if status == ERROR_NOT_ENOUGH_MEMORY && bytes > capacity && bytes <= 16 * 1024 * 1024 {
                // Avoid doubling a large packet buffer for one new process.
                let words = (bytes as usize).div_ceil(4096) * 512;
                buffer.try_reserve_exact(words - buffer.len()).ok()?;
                buffer.resize(words, 0);
                continue;
            }
            if status != 0 || bytes > capacity || bytes == 0 {
                return None;
            }
            // SAFETY: the result fits in our aligned, initialized allocation.
            // No references into this packet survive the next call.
            let data = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), bytes as usize) };
            return Some(data);
        }
        None
    }
}

impl Drop for Query {
    fn drop(&mut self) {
        unsafe { PerfCloseQueryHandle(self.0) };
    }
}

struct Reading {
    engine: Engine,
    pid: u32,
    instance: u32,
    ticks: u64,
}

impl Reading {
    fn key(&self) -> (u32, u32, [u32; 2], u32, u32) {
        let e = self.engine;
        (self.instance, self.pid, e.luid, e.physical, e.index)
    }

    fn from_name(name: &str, instance: u32, ticks: u64) -> Option<Self> {
        let (pid, _) = name.strip_prefix("pid_")?.split_once('_')?;
        Some(Self {
            engine: Engine::parse(name)?,
            pid: pid.parse().ok()?,
            instance,
            ticks,
        })
    }
}

fn decode_name<'a>(name: &[u8], ascii: &'a mut [u8; 128]) -> Option<&'a str> {
    // GPU Engine identifiers are ASCII encoded in UTF-16LE. Decode to a
    // stack buffer to avoid hundreds of string allocations per sample.
    for (i, &pair) in name.as_chunks::<2>().0.iter().enumerate() {
        if pair == [0, 0] {
            return std::str::from_utf8(&ascii[..i]).ok();
        }
        if pair[1] != 0 {
            return None;
        }
        *ascii.get_mut(i)? = pair[0];
    }
    None
}

// Windows typically emits all engines for one process together. Reuse its
// decoded PID and adapter only when every byte through "_eng_" is identical.
struct EnginePrefix<'a> {
    wide: &'a [u8],
    pid: u32,
    engine: Engine,
}

impl EnginePrefix<'_> {
    fn read(&self, name: &[u8], instance: u32, ticks: u64) -> Option<Reading> {
        let suffix = name.strip_prefix(self.wide)?;
        // The terminating NUL precedes at most six bytes of alignment padding.
        if !suffix
            .as_chunks::<2>()
            .0
            .iter()
            .rev()
            .take(4)
            .any(|p| *p == [0, 0])
        {
            return None;
        }
        let mut index = 0u32;
        for (i, &[lo, hi]) in suffix.as_chunks::<2>().0.iter().enumerate() {
            if hi != 0 {
                return None;
            }
            if i > 0 && (lo == b'_' || lo == 0) {
                return Some(Reading {
                    engine: Engine {
                        index,
                        ..self.engine
                    },
                    pid: self.pid,
                    instance,
                    ticks,
                });
            }
            if !lo.is_ascii_digit() {
                return None;
            }
            index = index.checked_mul(10)?.checked_add((lo - b'0') as u32)?;
        }
        None
    }
}

fn parse_instances<'a, T>(
    packet: &'a [u8],
    out: &mut Vec<T>,
    mut parse: impl FnMut(&'a [u8], u32, u64) -> Option<T>,
) -> Option<i64> {
    // All five PerfLib headers below contain only fixed-width integers.
    // Check each header and the full declared block before advancing.
    macro_rules! header {
        ($data:expr, $ty:ty) => {{
            let bytes = $data.get(..size_of::<$ty>())?;
            unsafe { bytes.as_ptr().cast::<$ty>().read_unaligned() }
        }};
    }
    let data = header!(packet, PERF_DATA_HEADER);
    if data.dwNumCounters != 1
        || data.dwTotalSize as usize != packet.len()
        || data.PerfTime100NSec <= 0
    {
        return None;
    }
    let packet = &packet[size_of::<PERF_DATA_HEADER>()..];
    let counter = header!(packet, PERF_COUNTER_HEADER);
    if counter.dwType != PERF_MULTIPLE_INSTANCES
        || counter.dwStatus != 0
        || counter.dwSize as usize != packet.len()
    {
        return None;
    }
    let packet = &packet[size_of::<PERF_COUNTER_HEADER>()..];
    let multi = header!(packet, PERF_MULTI_INSTANCES);
    if multi.dwTotalSize as usize != packet.len() {
        return None;
    }
    let mut rest = &packet[size_of::<PERF_MULTI_INSTANCES>()..];
    let count = multi.dwInstances as usize;
    let min_size = size_of::<PERF_INSTANCE_HEADER>() + size_of::<PERF_COUNTER_DATA>();
    if count > rest.len() / min_size {
        return None;
    }
    out.clear();
    out.try_reserve_exact(count).ok()?;
    for _ in 0..count {
        let instance = header!(rest, PERF_INSTANCE_HEADER);
        let (block, tail) = rest.split_at_checked(instance.Size as usize)?;
        let name = block.get(size_of::<PERF_INSTANCE_HEADER>()..)?;
        let value = header!(tail, PERF_COUNTER_DATA);
        let (block, tail) = tail.split_at_checked(value.dwSize as usize)?;
        let raw = block.get(size_of::<PERF_COUNTER_DATA>()..)?;
        rest = tail;
        if value.dwDataSize != 8 {
            continue;
        }
        let value = u64::from_le_bytes(raw.get(..8)?.try_into().ok()?);
        if let Some(item) = parse(name, instance.InstanceId, value) {
            out.push(item);
        }
    }
    if !rest.is_empty() {
        return None;
    }
    Some(data.PerfTime100NSec)
}

impl Snapshot {
    fn parse(&mut self, packet: &[u8]) -> Option<()> {
        let mut ascii = [0; 128];
        let mut prior: Option<EnginePrefix<'_>> = None;
        self.time = parse_instances(packet, &mut self.readings, |wide, instance, ticks| {
            if let Some(reading) = prior.as_ref().and_then(|p| p.read(wide, instance, ticks)) {
                return Some(reading);
            }
            let name = decode_name(wide, &mut ascii)?;
            let reading = Reading::from_name(name, instance, ticks)?;
            let end = name.find("_eng_")? + "_eng_".len();
            prior = Some(EnginePrefix {
                wide: wide.get(..2 * end)?,
                pid: reading.pid,
                engine: reading.engine,
            });
            Some(reading)
        })?;
        // The provider normally returns monotonic instance IDs, a linear
        // fast path for sort_unstable. The rest of the key handles ID reuse.
        self.readings.sort_unstable_by_key(Reading::key);
        Some(())
    }

    fn busiest(
        &self,
        previous: &Self,
        usage: &[(AdapterId, u64)],
        totals: &mut Vec<(Engine, u64)>,
    ) -> Option<(Engine, u8, Option<u64>)> {
        let elapsed = self.time.checked_sub(previous.time)?;
        if elapsed <= 0 {
            return None;
        }
        // Take deltas per process first. New instances have no baseline.
        // Exited processes and resets cannot subtract from the other processes
        // still using the engine.
        let mut old = previous.readings.iter().peekable();
        totals.clear();
        for current in &self.readings {
            let key = current.key();
            while old.peek().is_some_and(|r| r.key() < key) {
                old.next();
            }
            let Some(prior) = old.next_if(|r| r.key() == key) else {
                continue;
            };
            let Some(delta) = current.ticks.checked_sub(prior.ticks) else {
                continue;
            };
            if let Some((_, total)) = totals.iter_mut().find(|t| t.0 == current.engine) {
                *total = total.saturating_add(delta);
            } else {
                totals.push((current.engine, delta));
            }
        }
        // Keep tie-breaking independent of process launch order.
        totals.sort_unstable_by_key(|(e, _)| (e.adapter(), e.index));
        let mut best = None;
        let mut peak = (0, 0);
        for &(engine, total) in totals.iter() {
            // Prefer the adapter with the most dedicated memory in use so
            // video decoding on an integrated GPU won't displace it.
            let used = usage
                .iter()
                .find(|(id, _)| *id == engine.adapter())
                .map(|&(_, bytes)| bytes);
            let score = (used.unwrap_or(0), total);
            if best.is_none() || score > peak {
                best = Some((engine, used));
                peak = score;
            }
        }
        // Both the counter value and PerfTime100NSec are in 100 ns units.
        let (engine, used) = best?;
        let percent = (peak.1 as f64 * 100.0 / elapsed as f64).round().min(100.0);
        Some((engine, percent as u8, used))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(index: u32, pid: u32, instance: u32, ticks: u64) -> Reading {
        let name = format!("pid_{pid}_luid_0x0_0xAB_phys_0_eng_{index}_engtype_3D\0");
        let wide: Vec<_> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut ascii = [0u8; 128];
        Reading::from_name(decode_name(&wide, &mut ascii).unwrap(), instance, ticks).unwrap()
    }

    #[test]
    fn subtracts_per_process_before_comparing_engine_totals() {
        let previous = Snapshot {
            time: 100,
            readings: vec![
                read(0, 1, 1, 400),
                read(0, 2, 2, 30),
                read(0, 3, 3, 100),
                read(0, 4, 4, 600),
                read(0, 5, 5, 0),
                read(1, 1, 6, 90),
            ],
        };
        let current = Snapshot {
            time: 200,
            readings: vec![
                read(0, 2, 2, 55),  // +25, process 1 exited
                read(0, 3, 3, 140), // +40
                read(0, 4, 4, 0),   // reset
                read(1, 1, 6, 150), // +60 on an independent engine
                read(0, 5, 7, 800), // reused PID, new instance
            ],
        };
        assert_eq!(
            current.busiest(&previous, &[], &mut Vec::new()),
            Some((read(0, 0, 0, 0).engine, 65, None))
        );
        assert_eq!(
            current.busiest(&Snapshot::default(), &[], &mut Vec::new()),
            None
        );
        assert_eq!(previous.busiest(&current, &[], &mut Vec::new()), None);
    }

    #[test]
    fn prefers_valid_adapter_with_highest_dedicated_usage() {
        let sample = |time, load_a, load_b| {
            let mut second = read(0, 1, 2, load_b);
            second.engine.luid[0] += 1;
            Snapshot {
                time,
                readings: vec![read(0, 1, 1, load_a), second],
            }
        };
        let previous = sample(100, 0, 0);
        let now = sample(200, 15, 99);
        let a = now.readings[0].engine;
        let b = now.readings[1].engine;
        let usage = [(a.adapter(), 500), (b.adapter(), 0), (([123, 0], 0), 999)];
        assert_eq!(
            now.busiest(&previous, &usage, &mut Vec::new()),
            Some((a, 15, Some(500)))
        );
        assert_eq!(
            now.busiest(&previous, &[], &mut Vec::new()),
            Some((b, 99, None))
        );
    }

    #[test]
    fn cached_prefix_requires_same_process_and_adapter() {
        let wide = |s: &str| {
            s.encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>()
        };
        let prefix = wide("pid_76_luid_0x0_0xAB_phys_0_eng_");
        let cache = EnginePrefix {
            wide: &prefix,
            pid: 76,
            engine: read(0, 76, 1, 0).engine,
        };
        let name = "pid_76_luid_0x0_0xAB_phys_0_eng_13_engtype_Copy\0";
        let r = cache.read(&wide(name), 4, 123).unwrap();
        assert_eq!(
            (r.pid, r.engine.index, r.instance, r.ticks),
            (76, 13, 4, 123)
        );
        for invalid in [
            name.replace("76", "67"),
            name.replace("0xAB", "0xCD"),
            name.replace("phys_0", "phys_1"),
            name.replace("13", "4294967296"),
            name.replace("13", ""),
            name.trim_end_matches('\0').to_owned(),
        ] {
            assert!(cache.read(&wide(&invalid), 4, 123).is_none());
        }
    }

    #[test]
    fn rejects_incomplete_packets_and_oversized_instance_records() {
        // PerfLib packet containing one instance header and no counter data.
        let fields: [u64; 10] = [
            80 | 1 << 32,
            0,
            100,
            0,
            0,
            0, // PERF_DATA_HEADER
            (PERF_MULTIPLE_INSTANCES as u64) << 32,
            32,           // PERF_COUNTER_HEADER
            16 | 1 << 32, // PERF_MULTI_INSTANCES
            8,            // PERF_INSTANCE_HEADER
        ];
        let mut packet: Vec<_> = fields.into_iter().flat_map(u64::to_le_bytes).collect();
        let mut snapshot = Snapshot::default();
        for n in 0..=packet.len() {
            assert!(snapshot.parse(&packet[..n]).is_none());
        }
        packet[72..76].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(snapshot.parse(&packet).is_none());
    }
}
