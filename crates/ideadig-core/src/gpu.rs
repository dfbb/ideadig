//! Native macOS IOKit `IOAccelerator` GPU utilization sampler with caching.
//!
//! Reads `"PerformanceStatistics"` -> `"Device Utilization %"` (falling back to
//! `max("Renderer Utilization %", "Tiler Utilization %")`) in-process without
//! spawning external subprocesses like `ioreg`.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Default cache TTL for system GPU utilization samples (2 seconds).
pub const DEFAULT_GPU_SAMPLE_CACHE_TTL: Duration = Duration::from_secs(2);

/// Injectable GPU utilization sampler returning `0..=100`, or `None` if unavailable.
pub type GpuSampler = Arc<dyn Fn() -> Option<u8> + Send + Sync>;

/// Samples the current host GPU utilization percentage (`0..=100`).
///
/// Returns `None` on non-macOS platforms or when no `IOAccelerator` utilization
/// statistic is available.
pub fn sample_local_gpu_utilization_pct() -> Option<u8> {
    #[cfg(target_os = "macos")]
    {
        macos_iokit::sample_gpu_utilization_pct()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// TTL-cached wrapper around a [`GpuSampler`].
#[derive(Clone)]
pub struct CachedGpuSampler {
    ttl: Duration,
    sampler: GpuSampler,
    cache: Arc<Mutex<Option<(Instant, Option<u8>)>>>,
}

impl std::fmt::Debug for CachedGpuSampler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let cached = self
            .cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .map(|(_, val)| val);
        f.debug_struct("CachedGpuSampler")
            .field("ttl", &self.ttl)
            .field("cached", &cached)
            .finish()
    }
}

impl CachedGpuSampler {
    /// Creates a cached sampler backed by [`sample_local_gpu_utilization_pct`] with a 2s TTL.
    pub fn system() -> Self {
        Self::from_sampler(
            DEFAULT_GPU_SAMPLE_CACHE_TTL,
            Arc::new(sample_local_gpu_utilization_pct),
        )
    }

    /// Creates a cached sampler from a closure with the provided TTL (`Duration::ZERO` disables caching).
    pub fn with_fn<F>(ttl: Duration, f: F) -> Self
    where
        F: Fn() -> Option<u8> + Send + Sync + 'static,
    {
        Self::from_sampler(ttl, Arc::new(f))
    }

    /// Creates a cached sampler from an existing [`GpuSampler`] with the provided TTL.
    pub fn from_sampler(ttl: Duration, sampler: GpuSampler) -> Self {
        Self {
            ttl,
            sampler,
            cache: Arc::new(Mutex::new(None)),
        }
    }

    /// Returns a cached sample when within TTL, otherwise invokes the underlying sampler.
    pub fn sample(&self) -> Option<u8> {
        if self.ttl.is_zero() {
            return (self.sampler)();
        }
        let now = Instant::now();
        {
            let guard = self.cache.lock().unwrap_or_else(|p| p.into_inner());
            if let Some((sampled_at, val)) = *guard
                && now.saturating_duration_since(sampled_at) < self.ttl
            {
                return val;
            }
        }
        let fresh = (self.sampler)();
        let mut guard = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        *guard = Some((Instant::now(), fresh));
        fresh
    }
}

#[cfg(target_os = "macos")]
mod macos_iokit {
    use std::ffi::{CStr, c_char, c_void};
    use std::ptr;

    use core_foundation_sys::base::{
        CFAllocatorRef, CFGetTypeID, CFRelease, CFTypeRef, kCFAllocatorDefault,
    };
    use core_foundation_sys::dictionary::{
        CFDictionaryGetTypeID, CFDictionaryGetValueIfPresent, CFDictionaryRef,
    };
    use core_foundation_sys::number::{
        CFNumberGetTypeID, CFNumberGetValue, CFNumberRef, kCFNumberSInt64Type,
    };
    use core_foundation_sys::string::{
        CFStringCreateWithCString, CFStringRef, kCFStringEncodingUTF8,
    };

    #[allow(non_camel_case_types)]
    type io_object_t = u32;
    #[allow(non_camel_case_types)]
    type io_iterator_t = u32;
    #[allow(non_camel_case_types)]
    type io_registry_entry_t = u32;
    #[allow(non_camel_case_types)]
    type kern_return_t = i32;
    #[allow(non_camel_case_types)]
    type mach_port_t = u32;
    #[allow(non_camel_case_types)]
    type IOOptionBits = u32;

    const KERN_SUCCESS: kern_return_t = 0;

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOServiceMatching(name: *const c_char) -> CFDictionaryRef;
        fn IOServiceGetMatchingServices(
            main_port: mach_port_t,
            matching: CFDictionaryRef,
            existing: *mut io_iterator_t,
        ) -> kern_return_t;
        fn IOIteratorNext(iterator: io_iterator_t) -> io_object_t;
        fn IORegistryEntryCreateCFProperty(
            entry: io_registry_entry_t,
            key: CFStringRef,
            allocator: CFAllocatorRef,
            options: IOOptionBits,
        ) -> CFTypeRef;
        fn IOObjectRelease(object: io_object_t) -> kern_return_t;
    }

    struct CfOwned(CFTypeRef);

    impl Drop for CfOwned {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `CfOwned` only wraps owned `+1` CF references.
                unsafe { CFRelease(self.0) };
            }
        }
    }

    struct IoOwned(io_object_t);

    impl Drop for IoOwned {
        fn drop(&mut self) {
            if self.0 != 0 {
                // SAFETY: `IoOwned` only wraps non-zero owned IOKit handles.
                unsafe { IOObjectRelease(self.0) };
            }
        }
    }

    fn make_cf_string(cstr: &CStr) -> Option<CfOwned> {
        // SAFETY: `cstr` is a valid NUL-terminated UTF-8 string literal.
        let raw = unsafe {
            CFStringCreateWithCString(kCFAllocatorDefault, cstr.as_ptr(), kCFStringEncodingUTF8)
        };
        if raw.is_null() {
            None
        } else {
            Some(CfOwned(raw as CFTypeRef))
        }
    }

    fn dict_get_i64(dict: CFDictionaryRef, key: &CStr) -> Option<i64> {
        let cf_key = make_cf_string(key)?;
        let mut raw_val: *const c_void = ptr::null();
        // SAFETY: `dict` is verified to be a valid CFDictionaryRef and `cf_key` is valid for this call.
        let present = unsafe {
            CFDictionaryGetValueIfPresent(dict, cf_key.0 as *const c_void, &mut raw_val)
        };
        if present == 0 || raw_val.is_null() {
            return None;
        }
        // SAFETY: `raw_val` is a borrowed non-null CF object owned by `dict`.
        if unsafe { CFGetTypeID(raw_val as CFTypeRef) } != unsafe { CFNumberGetTypeID() } {
            return None;
        }
        let mut out: i64 = 0;
        // SAFETY: `raw_val` is verified to be a CFNumberRef and `out` is valid writable storage.
        let ok = unsafe {
            CFNumberGetValue(
                raw_val as CFNumberRef,
                kCFNumberSInt64Type,
                (&mut out as *mut i64).cast::<c_void>(),
            )
        };
        if ok { Some(out) } else { None }
    }

    pub fn sample_gpu_utilization_pct() -> Option<u8> {
        // SAFETY: `IOServiceMatching` returns an owned dictionary consumed by `IOServiceGetMatchingServices`.
        let matching = unsafe { IOServiceMatching(c"IOAccelerator".as_ptr()) };
        if matching.is_null() {
            return None;
        }

        let mut iter_raw: io_iterator_t = 0;
        // SAFETY: `matching` ownership transfers to `IOServiceGetMatchingServices` even on error.
        let kr = unsafe { IOServiceGetMatchingServices(0, matching, &mut iter_raw) };
        if kr != KERN_SUCCESS || iter_raw == 0 {
            return None;
        }
        let iter = IoOwned(iter_raw);
        let perf_key = make_cf_string(c"PerformanceStatistics")?;

        let mut max_util: Option<u8> = None;
        loop {
            // SAFETY: `iter.0` is a valid live `io_iterator_t`.
            let entry_raw = unsafe { IOIteratorNext(iter.0) };
            if entry_raw == 0 {
                break;
            }
            let entry = IoOwned(entry_raw);

            // SAFETY: `entry.0` and `perf_key.0` are valid; returns a `+1` owned CFTypeRef or null.
            let prop_raw = unsafe {
                IORegistryEntryCreateCFProperty(
                    entry.0,
                    perf_key.0 as CFStringRef,
                    kCFAllocatorDefault,
                    0,
                )
            };
            if prop_raw.is_null() {
                continue;
            }
            let prop = CfOwned(prop_raw);

            // SAFETY: `prop.0` is a valid non-null CFTypeRef.
            if unsafe { CFGetTypeID(prop.0) } != unsafe { CFDictionaryGetTypeID() } {
                continue;
            }
            let stats_dict = prop.0 as CFDictionaryRef;
            let raw_pct = dict_get_i64(stats_dict, c"Device Utilization %").or_else(|| {
                let renderer = dict_get_i64(stats_dict, c"Renderer Utilization %");
                let tiler = dict_get_i64(stats_dict, c"Tiler Utilization %");
                renderer.into_iter().chain(tiler).max()
            });
            if let Some(pct) = raw_pct {
                let clamped = pct.clamp(0, 100) as u8;
                max_util = Some(max_util.map_or(clamped, |prev| prev.max(clamped)));
            }
        }
        max_util
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn test_sample_local_gpu_utilization_within_bounds() {
        let sample = sample_local_gpu_utilization_pct();
        #[cfg(target_os = "macos")]
        {
            let pct = sample.expect("macOS IOAccelerator must report GPU utilization");
            assert!(pct <= 100, "GPU utilization must be <= 100, got {pct}");
        }
        #[cfg(not(target_os = "macos"))]
        {
            assert_eq!(sample, None);
        }
    }

    #[test]
    fn test_cached_gpu_sampler_caches_within_ttl() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);
        let cached = CachedGpuSampler::with_fn(Duration::from_secs(60), move || {
            let n = calls_ref.fetch_add(1, Ordering::SeqCst);
            Some((n as u8) * 10)
        });
        assert_eq!(cached.sample(), Some(0));
        assert_eq!(cached.sample(), Some(0));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let calls_zero = Arc::new(AtomicUsize::new(0));
        let calls_zero_ref = Arc::clone(&calls_zero);
        let uncached = CachedGpuSampler::with_fn(Duration::ZERO, move || {
            let n = calls_zero_ref.fetch_add(1, Ordering::SeqCst);
            Some((n as u8) * 10)
        });
        assert_eq!(uncached.sample(), Some(0));
        assert_eq!(uncached.sample(), Some(10));
        assert_eq!(calls_zero.load(Ordering::SeqCst), 2);
    }
}
