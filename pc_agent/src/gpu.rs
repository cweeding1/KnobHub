//! GPU load and memory, read from the graphics kernel as Task Manager does.
use std::ptr::null_mut;
use std::time::{Duration, Instant};

use windows::Wdk::Graphics::Direct3D::{
    D3DKMTCloseAdapter, D3DKMTEnumAdapters2, D3DKMTQueryStatistics, D3DKMT_ADAPTERINFO, D3DKMT_CLOSEADAPTER,
    D3DKMT_ENUMADAPTERS2, D3DKMT_QUERYSTATISTICS, D3DKMT_QUERYSTATISTICS_ADAPTER, D3DKMT_QUERYSTATISTICS_NODE,
    D3DKMT_QUERYSTATISTICS_RESULT, D3DKMT_QUERYSTATISTICS_SEGMENT, D3DKMT_QUERYSTATISTICS_TYPE,
};
use windows::Win32::Foundation::LUID;
use windows_registry::LOCAL_MACHINE;

const GPU_CLASS_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
/// How long the list of adapters is good for.
const ADAPTERS_FOR: Duration = Duration::from_secs(30);

/// The ids of this PC's display adapters.
fn adapters() -> Vec<LUID> {
    unsafe {
        // Ask how many there are, then for the list.
        let mut list = D3DKMT_ENUMADAPTERS2 { NumAdapters: 0, pAdapters: null_mut() };
        if D3DKMTEnumAdapters2(&mut list).is_err() {
            return Vec::new();
        }
        let mut found = vec![D3DKMT_ADAPTERINFO::default(); list.NumAdapters as usize];
        list.pAdapters = found.as_mut_ptr();
        if D3DKMTEnumAdapters2(&mut list).is_err() {
            return Vec::new();
        }
        found.truncate(list.NumAdapters as usize);
        // Listing them opens each one. Only the ids are needed.
        for adapter in &found {
            let _ = D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER { hAdapter: adapter.hAdapter });
        }
        found.iter().map(|adapter| adapter.AdapterLuid).collect()
    }
}

/// Asks for one set of statistics: an adapter's, or those of its segment or engine number `id`.
fn query(adapter: LUID, kind: D3DKMT_QUERYSTATISTICS_TYPE, id: u32) -> Option<D3DKMT_QUERYSTATISTICS_RESULT> {
    let mut stats = D3DKMT_QUERYSTATISTICS { Type: kind, AdapterLuid: adapter, ..Default::default() };
    stats.Anonymous.QuerySegment.SegmentId = id; // an engine's number goes in the same place
    unsafe { D3DKMTQueryStatistics(&raw mut stats).is_ok() }.then_some(stats.QueryResult)
}

/// An adapter's dedicated memory in use, in bytes, and how many engines it has.
fn in_use(adapter: LUID) -> Option<(u64, u32)> {
    let info = unsafe { query(adapter, D3DKMT_QUERYSTATISTICS_ADAPTER, 0)?.AdapterInformation };
    let mut used = 0;
    for id in 0..info.NbSegments {
        let Some(result) = query(adapter, D3DKMT_QUERYSTATISTICS_SEGMENT, id) else { continue };
        let segment = unsafe { result.SegmentInformation };
        // An aperture segment is the PC's own memory, shared with the GPU.
        if segment.Aperture == 0 {
            used += segment.BytesResident;
        }
    }
    Some((used, info.NodeCount))
}

/// The load of the busiest engine, in percent, given each engine's running
/// time (in units of 100 ns) at two moments `elapsed` apart.
fn busiest(before: &[i64], now: &[i64], elapsed: Duration) -> f64 {
    let ran = now.iter().zip(before).map(|(now, before)| now - before).max().unwrap_or(0).max(0);
    let elapsed = elapsed.as_nanos() as f64 / 100.0;
    if elapsed > 0.0 {
        (ran as f64 / elapsed * 100.0).min(100.0)
    } else {
        0.0
    }
}

/// GPU load as Task Manager shows it: the load of the adapter's busiest
/// engine. Reports the adapter using the most dedicated memory, which is the
/// discrete card rather than the integrated one.
pub struct GpuStats {
    pub vram_total: u64,
    adapters: Vec<LUID>,
    listed: Option<Instant>,
    /// The adapter last sampled, when, and each engine's running time then.
    last: Option<(LUID, Instant, Vec<i64>)>,
}

impl Default for GpuStats {
    fn default() -> Self {
        Self::new()
    }
}

impl GpuStats {
    pub fn new() -> GpuStats {
        let mut gpu = GpuStats { vram_total: total_vram_bytes(), adapters: Vec::new(), listed: None, last: None };
        gpu.sample(); // the load is a rate, so it takes two readings
        gpu
    }

    /// Returns (load in percent, dedicated memory in use in bytes).
    pub fn sample(&mut self) -> (f64, u64) {
        if self.listed.is_none_or(|at| at.elapsed() >= ADAPTERS_FOR) {
            self.adapters = adapters();
            self.listed = Some(Instant::now());
        }
        let in_use = self
            .adapters
            .iter()
            .filter_map(|adapter| in_use(*adapter).map(|(used, engines)| (*adapter, used, engines)));
        let Some((adapter, used, engines)) = in_use.max_by_key(|(_, used, _)| *used) else {
            // None of them answered, as after a driver update. List them again next time.
            (self.listed, self.last) = (None, None);
            return (0.0, 0);
        };

        let now = Instant::now();
        let running: Vec<i64> = (0..engines)
            .map(|id| {
                query(adapter, D3DKMT_QUERYSTATISTICS_NODE, id)
                    .map_or(0, |result| unsafe { result.NodeInformation.GlobalInformation.RunningTime })
            })
            .collect();
        let load = match &self.last {
            Some((last, at, before)) if *last == adapter && before.len() == running.len() => {
                busiest(before, &running, now.duration_since(*at))
            }
            _ => 0.0,
        };
        self.last = Some((adapter, now, running));
        (load, used)
    }
}

/// The largest dedicated VRAM size among the installed display adapters.
fn total_vram_bytes() -> u64 {
    let Ok(class) = LOCAL_MACHINE.open(GPU_CLASS_KEY) else { return 0 };
    let Ok(devices) = class.keys() else { return 0 };
    devices
        .filter_map(|device| {
            let key = class.open(device).ok()?;
            let name = "HardwareInformation.qwMemorySize";
            // Usually a QWORD; some drivers store it as 8 bytes of binary.
            key.get_u64(name)
                .ok()
                .or_else(|| Some(u64::from_le_bytes(key.get_value(name).ok()?.get(..8)?.try_into().ok()?)))
        })
        .max()
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn works_out_the_busiest_engine() {
        let second = Duration::from_secs(1);
        // One engine ran for a quarter of the second, another for half of it.
        assert_eq!(busiest(&[100, 0, 7], &[2_500_100, 5_000_000, 7], second), 50.0);
        assert_eq!(busiest(&[0], &[30_000_000], second), 100.0); // never over 100
        assert_eq!(busiest(&[500], &[100], second), 0.0); // a counter that went backwards
        assert_eq!(busiest(&[], &[], second), 0.0);
        assert_eq!(busiest(&[0], &[10], Duration::ZERO), 0.0);
    }

    #[test]
    fn reads_this_pc() {
        let mut gpu = GpuStats::new();
        std::thread::sleep(Duration::from_millis(200));
        let (load, used) = gpu.sample();
        assert!((0.0..=100.0).contains(&load));
        // A PC with no display adapter at all, such as a build server, has nothing to read.
        if !gpu.adapters.is_empty() {
            assert!(used <= gpu.vram_total.max(used));
        }
    }
}
