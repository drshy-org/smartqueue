use std::io;

use super::sys::{host, sysctl, sysctl_number};
use crate::ports::{Memory, MemoryReader};

pub struct MacMemory {
    page: u64,
    total: u64,
}

impl MacMemory {
    pub fn new() -> io::Result<Self> {
        Ok(MacMemory {
            page: sysctl_number("vm.pagesize")?,
            total: sysctl_number("hw.memsize")?,
        })
    }
}

/// `struct xsw_usage` from `<sys/sysctl.h>`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SwapUsage {
    total: u64,
    avail: u64,
    used: u64,
    pagesize: u32,
    encrypted: u32,
}

impl MemoryReader for MacMemory {
    fn read(&self) -> io::Result<Memory> {
        let free = sysctl_number("vm.page_free_count")?;
        let purgeable = sysctl_number("vm.page_purgeable_count")?;
        let external = sysctl_number("vm.page_pageable_external_count")?;
        let stats = vm_statistics()?;
        Ok(Memory {
            total: self.total,
            available: (free + purgeable + external) * self.page,
            speculative: sysctl_number("vm.page_speculative_count")? * self.page,
            wired: u64::from(stats.wire_count) * self.page,
            swap_used: sysctl::<SwapUsage>("vm.swapusage")?.used,
            decompressions: stats.decompressions,
            swapins: stats.swapins,
            pressure: sysctl_number("kern.memorystatus_vm_pressure_level")?,
        })
    }
}

fn vm_statistics() -> io::Result<libc::vm_statistics64> {
    // SAFETY: `count` tells the kernel how many words `stats` can hold.
    unsafe {
        let mut stats: libc::vm_statistics64 = std::mem::zeroed();
        let mut count = libc::HOST_VM_INFO64_COUNT;
        let rc = libc::host_statistics64(
            host(),
            libc::HOST_VM_INFO64,
            (&raw mut stats).cast(),
            &raw mut count,
        );
        if rc == libc::KERN_SUCCESS {
            Ok(stats)
        } else {
            Err(io::Error::other(format!(
                "host_statistics64 failed with {rc}"
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_readings_of_this_machine_make_sense() {
        let m = MacMemory::new().unwrap().read().unwrap();
        assert!(m.total >= 4 << 30, "{m:?}");
        assert!(m.available > 0 && m.available < m.total, "{m:?}");
        assert!(m.wired > 0 && m.wired < m.total, "{m:?}");
        assert!(matches!(m.pressure, 1 | 2 | 4), "{m:?}");
    }
}
