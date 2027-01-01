//! How busy the processor and the GPU are, straight from macOS: without `sudo`
//! and without another program.
//!
//! Nothing about any single program leaves this file, only sums.

use std::collections::BTreeMap;
use std::ffi::{CStr, c_char};
use std::io;
use std::num::NonZeroU32;

use super::cf::{CfRef, Owned};
use super::clock;
use super::sys::host;
use crate::core::load::{LoadReader, Moment};

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOServiceMatching(class: *const c_char) -> CfRef;
    /// Takes `matching` over.
    fn IOServiceGetMatchingService(port: u32, matching: CfRef) -> u32;
    fn IORegistryEntryCreateCFProperty(
        entry: u32,
        name: CfRef,
        allocator: CfRef,
        options: u32,
    ) -> CfRef;
    fn IORegistryEntryGetChildIterator(entry: u32, plane: *const c_char, all: *mut u32) -> i32;
    fn IORegistryEntryGetRegistryEntryID(entry: u32, id: *mut u64) -> i32;
    fn IOIteratorNext(all: u32) -> u32;
    fn IOIteratorIsValid(all: u32) -> u32;
    fn IOObjectRelease(object: u32) -> i32;
}

const SERVICES: &CStr = c"IOService";
/// Programs come and go while we look, and then we have to begin again.
const TRIES: u32 = 4;

/// Something in the registry of macOS. It belongs to us and is given back at the
/// end.
struct Entry(NonZeroU32);

impl Entry {
    /// 0 stands for nothing.
    fn new(entry: u32) -> Option<Self> {
        NonZeroU32::new(entry).map(Entry)
    }

    fn number(&self) -> u32 {
        self.0.get()
    }

    fn property(&self, name: &Owned) -> Option<Owned> {
        // SAFETY: a valid entry and a valid text. The result belongs to us.
        unsafe {
            Owned::new(IORegistryEntryCreateCFProperty(
                self.number(),
                name.as_ref(),
                std::ptr::null(),
                0,
            ))
        }
    }

    /// Unlike the number of a process, it is never used again until the
    /// machine restarts.
    fn id(&self) -> Option<u64> {
        let mut id = 0;
        // SAFETY: a valid entry.
        let rc = unsafe { IORegistryEntryGetRegistryEntryID(self.number(), &raw mut id) };
        (rc == 0).then_some(id)
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        // SAFETY: ours, and released only here.
        unsafe { IOObjectRelease(self.number()) };
    }
}

/// The names that we ask for.
struct Names {
    statistics: Owned,
    percent: [Owned; 3],
    usage: Owned,
    time: Owned,
}

pub struct MacLoad {
    gpu: Option<Entry>,
    names: Names,
}

impl MacLoad {
    pub fn new() -> io::Result<Self> {
        // SAFETY: a valid C string. What it makes is taken over by the second
        // function, and what that returns belongs to us. 0 is the usual port.
        let gpu = unsafe {
            let matching = IOServiceMatching(c"IOAccelerator".as_ptr());
            if matching.is_null() {
                None
            } else {
                Entry::new(IOServiceGetMatchingService(0, matching))
            }
        };
        Ok(MacLoad {
            gpu,
            names: Names {
                statistics: Owned::text(c"PerformanceStatistics")?,
                percent: [
                    Owned::text(c"Device Utilization %")?,
                    Owned::text(c"Renderer Utilization %")?,
                    Owned::text(c"Tiler Utilization %")?,
                ],
                usage: Owned::text(c"AppUsage")?,
                time: Owned::text(c"accumulatedGPUTime")?,
            },
        })
    }

    /// `Err` if something has changed meanwhile.
    fn try_gpu_times(&self, gpu: &Entry) -> Result<Option<BTreeMap<u64, u64>>, ()> {
        let mut all = 0;
        // SAFETY: a valid entry and a valid C string. The result belongs to us.
        let rc = unsafe {
            IORegistryEntryGetChildIterator(gpu.number(), SERVICES.as_ptr(), &raw mut all)
        };
        let Some(all) = Entry::new(all).filter(|_| rc == 0) else {
            return Ok(None);
        };
        let mut times = BTreeMap::new();
        // SAFETY: a valid iterator. Whatever it returns belongs to us.
        while let Some(one) = Entry::new(unsafe { IOIteratorNext(all.number()) }) {
            // Not all of them are connections of programs. If a program is just
            // ending, its own is still listed for a few milliseconds, but
            // without this, and does not come back.
            let Some(usage) = one.property(&self.names.usage) else {
                continue;
            };
            let Some(list) = usage.borrow().all() else {
                return Ok(None);
            };
            let mut sum = 0u64;
            for used in list {
                let Some(ns) = used.get(&self.names.time).and_then(|t| t.number()) else {
                    return Ok(None);
                };
                sum = sum.saturating_add(ns);
            }
            let Some(id) = one.id() else {
                return Err(());
            };
            times.insert(id, sum);
        }
        // SAFETY: a valid iterator.
        if unsafe { IOIteratorIsValid(all.number()) } == 0 {
            return Err(());
        }
        // At least the one that draws the screen is always there. If not, this
        // macOS keeps it somewhere else.
        Ok((!times.is_empty()).then_some(times))
    }
}

impl LoadReader for MacLoad {
    fn now(&self) -> Moment {
        clock::moment()
    }

    fn processors(&self) -> Option<[u32; 4]> {
        let mut ticks = [0u32; libc::CPU_STATE_MAX as usize];
        let mut count = ticks.len() as u32;
        // SAFETY: `count` tells the kernel how many words there are.
        let rc = unsafe {
            libc::host_statistics(
                host(),
                libc::HOST_CPU_LOAD_INFO,
                ticks.as_mut_ptr().cast(),
                &raw mut count,
            )
        };
        let [user, system, idle, nice] = ticks;
        (rc == libc::KERN_SUCCESS && count as usize == ticks.len())
            .then_some([user, system, idle, nice])
    }

    fn gpu_times(&self) -> Option<BTreeMap<u64, u64>> {
        let gpu = self.gpu.as_ref()?;
        (0..TRIES)
            .find_map(|_| self.try_gpu_times(gpu).ok())
            .flatten()
    }

    fn gpu_percent(&self) -> Option<[u64; 3]> {
        let statistics = self.gpu.as_ref()?.property(&self.names.statistics)?;
        let [all, one, other] = &self.names.percent;
        let number = |name| statistics.borrow().get(name)?.number();
        // The first one is what counts, and the others only help to doubt it.
        Some([
            number(all)?,
            number(one).unwrap_or(0),
            number(other).unwrap_or(0),
        ])
    }
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::Duration;

    use super::*;
    use crate::core::load::{GpuBy, Meter};

    /// A program that is just ending is still listed for a moment, but what it
    /// has used is not there any more. That happens too rarely to wait for it,
    /// and this is the same for the function that is asked.
    #[test]
    fn what_macos_does_not_say_is_not_there() {
        let reader = MacLoad::new().unwrap();
        let gpu = reader.gpu.as_ref().unwrap();
        let unheard_of = Owned::text(c"nobody has ever heard of this").unwrap();
        for _ in 0..100 {
            assert!(gpu.property(&unheard_of).is_none());
        }
        assert!(gpu.property(&reader.names.statistics).is_some());
    }

    #[test]
    fn nothing_is_not_an_entry() {
        assert!(Entry::new(0).is_none());
    }

    #[test]
    fn the_load_of_this_machine_makes_sense() {
        let reader = MacLoad::new().unwrap();
        let mut meter = Meter::default();
        meter.next(&reader);
        thread::sleep(Duration::from_millis(1_100));
        let sample = meter.next(&reader);
        assert!((1_000..5_000).contains(&sample.ms), "{sample:?}");
        let in_range = |pct: Option<f64>| pct.is_some_and(|p| (0.0..=100.0).contains(&p));
        assert!(in_range(sample.cpu_pct), "{sample:?}");
        assert!(sample.cpu_pct > Some(0.0), "at least this test runs");
        assert!(in_range(sample.gpu_pct), "{sample:?}");
        assert_eq!(sample.gpu_by, Some(GpuBy::Programs));
        // The other way works as well.
        let percent = reader.gpu_percent().unwrap();
        assert!(percent.iter().all(|&pct| pct <= 200), "{percent:?}");
    }
}
