//! CPU load, memory and network speed for the PC Stats screen. The GPU's part is in `gpu.rs`.
use std::time::{Duration, Instant};

use windows::core::PWSTR;
use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, FILETIME, NO_ERROR};
use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GetIfEntry2, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
    GAA_FLAG_SKIP_UNICAST, IP_ADAPTER_ADDRESSES_LH, MIB_IF_ROW2,
};
use windows::Win32::NetworkManagement::Ndis::NET_LUID_LH;
use windows::Win32::System::SystemInformation::{
    ComputerNameDnsHostname, GetComputerNameExW, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows::Win32::System::Threading::GetSystemTimes;

const ADAPTERS_FOR: Duration = Duration::from_secs(30);

pub fn hostname() -> String {
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    match unsafe { GetComputerNameExW(ComputerNameDnsHostname, Some(PWSTR(buf.as_mut_ptr())), &mut len) } {
        Ok(()) => String::from_utf16_lossy(&buf[..len as usize]),
        Err(_) => std::env::var("COMPUTERNAME").unwrap_or_default(),
    }
}

/// Memory in use and in total, in bytes.
pub fn memory() -> (u64, u64) {
    let mut status = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    if unsafe { GlobalMemoryStatusEx(&mut status) }.is_err() {
        return (0, 0);
    }
    (status.ullTotalPhys - status.ullAvailPhys, status.ullTotalPhys)
}

/// CPU time so far over all cores, as (idle, total).
fn cpu_times() -> (u64, u64) {
    let ticks = |t: FILETIME| (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64;
    let (mut idle, mut kernel, mut user) = Default::default();
    if unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.is_err() {
        return (0, 0);
    }
    (ticks(idle), ticks(kernel) + ticks(user)) // kernel time includes idle time
}

/// CPU load and network speed, each measured since the previous reading.
pub struct SysStats {
    cpu: (u64, u64),
    net: (u64, u64),
    net_at: Instant,
    adapters: Vec<NET_LUID_LH>,
    adapters_at: Option<Instant>,
}

impl Default for SysStats {
    fn default() -> Self {
        Self::new()
    }
}

impl SysStats {
    pub fn new() -> SysStats {
        let mut stats =
            SysStats { cpu: (0, 0), net: (0, 0), net_at: Instant::now(), adapters: Vec::new(), adapters_at: None };
        stats.reset();
        stats
    }

    /// Starts measuring from now, for after a gap in readings.
    pub fn reset(&mut self) {
        self.cpu = cpu_times();
        self.net = self.net_bytes();
        self.net_at = Instant::now();
    }

    /// Percent of CPU time in use since the last reading.
    pub fn cpu_percent(&mut self) -> f64 {
        let now = cpu_times();
        let (idle, total) = (now.0.saturating_sub(self.cpu.0), now.1.saturating_sub(self.cpu.1));
        self.cpu = now;
        if total == 0 {
            return 0.0;
        }
        100.0 * total.saturating_sub(idle) as f64 / total as f64
    }

    /// Bytes per second down and up since the last reading, over all network adapters.
    pub fn net_speed(&mut self) -> (u64, u64) {
        let (now, at) = (self.net_bytes(), Instant::now());
        let elapsed = at.duration_since(self.net_at).as_secs_f64().max(0.001);
        let speed = |now: u64, before: u64| (now.saturating_sub(before) as f64 / elapsed).round() as u64;
        let out = (speed(now.0, self.net.0), speed(now.1, self.net.1));
        (self.net, self.net_at) = (now, at);
        out
    }

    /// Bytes received and sent so far. Counts each adapter once: Windows'
    /// full interface table also lists every filter layered on top of one.
    fn net_bytes(&mut self) -> (u64, u64) {
        if self.adapters_at.is_none_or(|at| at.elapsed() >= ADAPTERS_FOR) {
            self.adapters = adapters();
            self.adapters_at = Some(Instant::now());
        }
        let (mut received, mut sent) = (0u64, 0u64);
        for luid in &self.adapters {
            let mut row = MIB_IF_ROW2 { InterfaceLuid: *luid, ..Default::default() };
            if unsafe { GetIfEntry2(&mut row) } == NO_ERROR {
                received += row.InOctets;
                sent += row.OutOctets;
            }
        }
        (received, sent)
    }
}

fn adapters() -> Vec<NET_LUID_LH> {
    let flags = GAA_FLAG_SKIP_UNICAST | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size = 16 * 1024u32;
    let mut out = Vec::new();
    for _ in 0..3 {
        // u64s, for a buffer aligned as the list's entries need.
        let mut buf = vec![0u64; size as usize / 8 + 1];
        let first = buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
        let status = unsafe { GetAdaptersAddresses(0, flags, None, Some(first), &mut size) };
        if status == ERROR_BUFFER_OVERFLOW.0 {
            continue; // size now holds what it takes
        }
        let mut adapter = if status == NO_ERROR.0 { first } else { std::ptr::null_mut() };
        while !adapter.is_null() {
            unsafe {
                out.push((*adapter).Luid);
                adapter = (*adapter).Next;
            }
        }
        break;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_this_pc() {
        let (used, total) = memory();
        assert!(used > 0 && used < total);
        assert!(!hostname().is_empty());
        let mut stats = SysStats::new();
        std::thread::sleep(Duration::from_millis(200));
        assert!((0.0..=100.0).contains(&stats.cpu_percent()));
        assert!(!stats.adapters.is_empty());
    }
}
