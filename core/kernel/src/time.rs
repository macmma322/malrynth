//! Deterministic monotonic time arithmetic, frequency calibration validation, and clamping (M1D).
//!
//! Design rules:
//! 1. Never fabricate a frequency when hardware leaves and reference counters are unavailable;
//!    represent uncalibrated state explicitly via [`CalibrationSource::Uncalibrated`].
//! 2. Convert tick deltas to nanoseconds via exact `u128` fixed-point division so intermediate
//!    multiplication cannot overflow `u64` across multi-century uptimes.
//! 3. Clamp observed monotonic timestamps with non-decreasing state so virtualization jitter or
//!    non-invariant TSC skew never produces backward time steps.
//! 4. Wall-clock RTC/UEFI time is deliberately excluded from monotonic time authority.

/// Exact architectural crystal frequency of the 8254 Programmable Interval Timer (`1,193,182 Hz`).
pub const PIT_CRYSTAL_HZ: u64 = 1_193_182;

/// Minimum plausible calibrated x86-64 TSC frequency (`10 MHz`).
pub const MIN_PLAUSIBLE_TSC_HZ: u64 = 10_000_000;
/// Maximum plausible calibrated x86-64 TSC frequency (`20 GHz`).
pub const MAX_PLAUSIBLE_TSC_HZ: u64 = 20_000_000_000;

/// Minimum plausible calibrated Local APIC timer divided frequency (`500 kHz`).
pub const MIN_PLAUSIBLE_LAPIC_TIMER_HZ: u64 = 500_000;
/// Maximum plausible calibrated Local APIC timer divided frequency (`5 GHz`).
pub const MAX_PLAUSIBLE_LAPIC_TIMER_HZ: u64 = 5_000_000_000;

const NANOS_PER_SEC: u128 = 1_000_000_000;

/// Hardware CPU time capabilities queried via `CPUID`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TimeCapabilities {
    /// `CPUID.01H:EDX[4]`: `RDTSC` instruction supported.
    pub tsc_supported: bool,
    /// `CPUID.80000007H:EDX[8]`: Invariant TSC across P-/C-/T-states.
    pub tsc_invariant: bool,
    /// `CPUID.80000001H:EDX[27]`: `RDTSCP` supported.
    pub rdtscp_supported: bool,
    /// `CPUID.01H:ECX[24]`: `IA32_TSC_DEADLINE` APIC timer mode supported.
    pub tsc_deadline_supported: bool,
}

/// Authoritative source used to calibrate TSC and Local APIC timer frequencies.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CalibrationSource {
    /// `CPUID.15H` nominal core crystal clock + TSC/crystal ratio (`ECX != 0`).
    Cpuid15hCrystal,
    /// `CPUID.15H` ratio paired with `CPUID.16H` nominal processor MHz when `15H:ECX == 0`.
    Cpuid15h16hRatio,
    /// Hypervisor timing leaf `CPUID.40000010H` (`EAX = TSC kHz`, `EBX = APIC bus kHz`).
    Hypervisor40000010h,
    /// Multi-window hardware reference measurement against 8254 PIT Channel 2 (`1,193,182 Hz`).
    PitChannel2,
    /// No reliable frequency source succeeded; calibrated nanosecond conversion is unavailable.
    Uncalibrated,
}

impl CalibrationSource {
    /// Stable diagnostic identifier for serial and framebuffer logs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cpuid15hCrystal => "cpuid-0x15-crystal",
            Self::Cpuid15h16hRatio => "cpuid-0x15-0x16",
            Self::Hypervisor40000010h => "cpuid-0x40000010-hv",
            Self::PitChannel2 => "pit-ch2-1193182hz",
            Self::Uncalibrated => "uncalibrated",
        }
    }
}

/// Validated frequency calibration outcome for M1D.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TimeCalibration {
    /// Authoritative calibration mechanism (or `Uncalibrated`).
    pub source: CalibrationSource,
    /// Calibrated TSC frequency in Hz (`None` when uncalibrated).
    pub tsc_hz: Option<u64>,
    /// Calibrated Local APIC timer tick rate in Hz at the configured divider (`None` if unknown).
    pub lapic_timer_hz: Option<u64>,
    /// Multi-sample window spread in parts-per-million (`0` for architectural CPUID leaves).
    pub spread_ppm: u32,
}

impl TimeCalibration {
    /// Explicit uncalibrated fallback — never invents synthetic Hz numbers.
    pub const UNCALIBRATED: Self = Self {
        source: CalibrationSource::Uncalibrated,
        tsc_hz: None,
        lapic_timer_hz: None,
        spread_ppm: 0,
    };
}

/// Computes `tsc_hz` from `CPUID.15H` (`denom`, `numer`, `crystal_hz`) and optional `CPUID.16H`
/// (`base_mhz`), returning `None` if fields are zero or out of plausible bounds.
#[must_use]
pub const fn decode_cpuid_15h_16h(
    denom: u32,
    numer: u32,
    crystal_hz: u32,
    base_mhz_16h: Option<u32>,
) -> Option<(CalibrationSource, u64, Option<u64>)> {
    if denom == 0 || numer == 0 {
        return None;
    }
    if crystal_hz != 0 {
        let tsc_u128 = (crystal_hz as u128) * (numer as u128) / (denom as u128);
        if tsc_u128 < MIN_PLAUSIBLE_TSC_HZ as u128 || tsc_u128 > MAX_PLAUSIBLE_TSC_HZ as u128 {
            return None;
        }
        // Per Intel SDM Vol. 3A §10.5.4, when `CPUID.15H:ECX` reports the nominal core crystal
        // clock, the Local APIC timer runs at `crystal_hz / divider` (`16`). Callers still prefer
        // direct PIT measurement when available and use `crystal_lapic` when legacy PIT is absent.
        let raw_lapic = (crystal_hz as u64) / 16;
        let crystal_lapic = if raw_lapic >= MIN_PLAUSIBLE_LAPIC_TIMER_HZ
            && raw_lapic <= MAX_PLAUSIBLE_LAPIC_TIMER_HZ
        {
            Some(raw_lapic)
        } else {
            None
        };
        return Some((
            CalibrationSource::Cpuid15hCrystal,
            tsc_u128 as u64,
            crystal_lapic,
        ));
    }
    if let Some(mhz) = base_mhz_16h
        && mhz > 0
    {
        let tsc_hz = (mhz as u64).saturating_mul(1_000_000);
        if tsc_hz >= MIN_PLAUSIBLE_TSC_HZ && tsc_hz <= MAX_PLAUSIBLE_TSC_HZ {
            return Some((CalibrationSource::Cpuid15h16hRatio, tsc_hz, None));
        }
    }
    None
}

/// Decodes hypervisor timing leaf `CPUID.40000010H` (`eax = tsc_khz`, `ebx = apic_bus_khz`),
/// computing divided Local APIC timer Hz for `lapic_divider` (e.g. `16`).
#[must_use]
pub const fn decode_hypervisor_freq_leaf(
    tsc_khz: u32,
    apic_bus_khz: u32,
    lapic_divider: u32,
) -> Option<TimeCalibration> {
    if tsc_khz == 0 || lapic_divider == 0 {
        return None;
    }
    let tsc_hz = (tsc_khz as u64).saturating_mul(1_000);
    if tsc_hz < MIN_PLAUSIBLE_TSC_HZ || tsc_hz > MAX_PLAUSIBLE_TSC_HZ {
        return None;
    }
    let lapic_timer_hz = if apic_bus_khz > 0 {
        let raw = (apic_bus_khz as u64).saturating_mul(1_000) / (lapic_divider as u64);
        if raw >= MIN_PLAUSIBLE_LAPIC_TIMER_HZ && raw <= MAX_PLAUSIBLE_LAPIC_TIMER_HZ {
            Some(raw)
        } else {
            None
        }
    } else {
        None
    };
    Some(TimeCalibration {
        source: CalibrationSource::Hypervisor40000010h,
        tsc_hz: Some(tsc_hz),
        lapic_timer_hz,
        spread_ppm: 0,
    })
}

/// Converts a measured tick count elapsed over `pit_reload` ticks of the `1,193,182 Hz` PIT into
/// a frequency in Hz using overflow-free `u128` arithmetic.
#[must_use]
pub const fn pit_window_ticks_to_hz(measured_ticks: u64, pit_reload: u16) -> Option<u64> {
    if measured_ticks == 0 || pit_reload == 0 {
        return None;
    }
    let hz = (measured_ticks as u128) * (PIT_CRYSTAL_HZ as u128) / (pit_reload as u128);
    if hz == 0 || hz > u64::MAX as u128 {
        return None;
    }
    Some(hz as u64)
}

/// Computes `(median, spread_ppm)` across three positive calibration samples `(a, b, c)`.
#[must_use]
pub const fn median_and_spread_ppm(a: u64, b: u64, c: u64) -> (u64, u32) {
    let min = if a < b {
        if a < c { a } else { c }
    } else if b < c {
        b
    } else {
        c
    };
    let max = if a > b {
        if a > c { a } else { c }
    } else if b > c {
        b
    } else {
        c
    };
    let median = a
        .saturating_add(b)
        .saturating_add(c)
        .saturating_sub(min)
        .saturating_sub(max);
    if median == 0 {
        return (0, u32::MAX);
    }
    let spread = max - min;
    let ppm = (spread as u128 * 1_000_000u128) / (median as u128);
    let ppm_u32 = if ppm > u32::MAX as u128 {
        u32::MAX
    } else {
        ppm as u32
    };
    (median, ppm_u32)
}

/// Converts a monotonic tick delta at `freq_hz` to nanoseconds using `u128` intermediate math,
/// saturating at `u64::MAX` (~584.9 years) instead of wrapping.
#[must_use]
pub const fn ticks_to_nanos_saturating(delta_ticks: u64, freq_hz: u64) -> Option<u64> {
    if freq_hz == 0 {
        return None;
    }
    let ns = (delta_ticks as u128) * NANOS_PER_SEC / (freq_hz as u128);
    if ns > u64::MAX as u128 {
        Some(u64::MAX)
    } else {
        Some(ns as u64)
    }
}

/// Computes the 32-bit Local APIC Timer Initial Count for `target_hz` periodic ticks.
#[must_use]
pub const fn compute_periodic_initial_count(lapic_timer_hz: u64, target_hz: u32) -> Option<u32> {
    if lapic_timer_hz == 0 || target_hz == 0 {
        return None;
    }
    let count = lapic_timer_hz / (target_hz as u64);
    if count == 0 || count > u32::MAX as u64 {
        return None;
    }
    Some(count as u32)
}

/// Monotonic timestamp observation returned by [`MonotonicClockState::observe_tsc`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MonotonicObservation {
    /// Non-decreasing TSC ticks elapsed since clock anchor.
    pub delta_ticks: u64,
    /// Non-decreasing nanoseconds elapsed since clock anchor (`None` if uncalibrated).
    pub elapsed_nanos: Option<u64>,
}

/// Bounds a boot-time interrupt poll independently of whether that interrupt arrives.
#[must_use]
pub const fn irq_validation_wait_expired(
    start: MonotonicObservation,
    now: MonotonicObservation,
    polls: u32,
) -> bool {
    const MAX_WAIT_NANOS: u64 = 500_000_000;
    const MAX_WAIT_TSC_CYCLES: u64 = 1_500_000_000;
    const MAX_POLLS: u32 = 2_000_000;

    if polls >= MAX_POLLS {
        return true;
    }
    match (start.elapsed_nanos, now.elapsed_nanos) {
        (Some(start), Some(now)) => now.saturating_sub(start) >= MAX_WAIT_NANOS,
        _ => now.delta_ticks.saturating_sub(start.delta_ticks) >= MAX_WAIT_TSC_CYCLES,
    }
}

/// Pure, deterministic monotonic clock clamping state machine.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MonotonicClockState {
    anchor_tsc: u64,
    last_delta_ticks: u64,
    last_nanos: u64,
    tsc_hz: Option<u64>,
}

impl MonotonicClockState {
    /// Initializes a monotonic clock anchored at `anchor_tsc` with optional calibrated `tsc_hz`.
    #[must_use]
    pub const fn new(anchor_tsc: u64, tsc_hz: Option<u64>) -> Self {
        Self {
            anchor_tsc,
            last_delta_ticks: 0,
            last_nanos: 0,
            tsc_hz,
        }
    }

    /// Observes a raw TSC sample, clamping any backward skew so both `delta_ticks` and
    /// `elapsed_nanos` are strictly non-decreasing.
    pub fn observe_tsc(&mut self, raw_tsc: u64) -> MonotonicObservation {
        let candidate_delta = raw_tsc.saturating_sub(self.anchor_tsc);
        if candidate_delta > self.last_delta_ticks {
            self.last_delta_ticks = candidate_delta;
        }
        let elapsed_nanos = if let Some(hz) = self.tsc_hz {
            let ns =
                ticks_to_nanos_saturating(self.last_delta_ticks, hz).unwrap_or(self.last_nanos);
            if ns > self.last_nanos {
                self.last_nanos = ns;
            }
            Some(self.last_nanos)
        } else {
            None
        };
        MonotonicObservation {
            delta_ticks: self.last_delta_ticks,
            elapsed_nanos,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overflow_safe_nanosecond_conversion_handles_multi_year_deltas() {
        assert_eq!(ticks_to_nanos_saturating(100, 0), None);
        // Exactly 1 second at 4.0 GHz (i7-4790K base clock):
        assert_eq!(
            ticks_to_nanos_saturating(4_000_000_000, 4_000_000_000),
            Some(1_000_000_000)
        );
        // 100 years of ticks at 4 GHz (`~1.26e19` ticks, near `u64::MAX`) would instantly overflow
        // `u64 * 1_000_000_000` without `u128` intermediate precision:
        let hundred_years_ticks: u64 = 100 * 365 * 86_400 * 4_000_000_000;
        let expected_ns: u64 = 100 * 365 * 86_400 * 1_000_000_000;
        assert_eq!(
            ticks_to_nanos_saturating(hundred_years_ticks, 4_000_000_000),
            Some(expected_ns)
        );
        // 600+ years saturates cleanly at `u64::MAX` rather than wrapping.
        assert_eq!(
            ticks_to_nanos_saturating(u64::MAX, 500_000_000),
            Some(u64::MAX)
        );
    }

    #[test]
    fn monotonic_clock_clamps_backward_jitter_and_handles_uncalibrated_mode() {
        let mut clock = MonotonicClockState::new(1_000_000, Some(2_000_000_000));
        let t1 = clock.observe_tsc(1_002_000);
        assert_eq!(t1.delta_ticks, 2_000);
        assert_eq!(t1.elapsed_nanos, Some(1_000));

        // Simulated backward VM/core TSC skew must NOT move monotonic time backward!
        let t2 = clock.observe_tsc(1_001_500);
        assert_eq!(t2.delta_ticks, 2_000);
        assert_eq!(t2.elapsed_nanos, Some(1_000));

        let t3 = clock.observe_tsc(1_004_000);
        assert_eq!(t3.delta_ticks, 4_000);
        assert_eq!(t3.elapsed_nanos, Some(2_000));

        // Uncalibrated mode advances raw ticks monotonically and never fabricates nanoseconds.
        let mut uncal = MonotonicClockState::new(500, None);
        let u1 = uncal.observe_tsc(900);
        assert_eq!(u1.delta_ticks, 400);
        assert_eq!(u1.elapsed_nanos, None);
    }

    #[test]
    fn irq_validation_budget_bounds_calibrated_and_uncalibrated_waits() {
        let start = MonotonicObservation {
            delta_ticks: 100,
            elapsed_nanos: Some(200),
        };
        let within = MonotonicObservation {
            delta_ticks: 150,
            elapsed_nanos: Some(500_000_199),
        };
        let deadline = MonotonicObservation {
            elapsed_nanos: Some(500_000_200),
            ..within
        };
        assert!(!irq_validation_wait_expired(start, within, 42));
        assert!(irq_validation_wait_expired(start, deadline, 42));
        assert!(irq_validation_wait_expired(start, within, 2_000_000));

        let uncalibrated = MonotonicObservation {
            delta_ticks: 1_500_000_100,
            elapsed_nanos: None,
        };
        assert!(irq_validation_wait_expired(start, uncalibrated, 42));
    }

    #[test]
    fn cpuid_and_pit_calibration_helpers_reject_zero_and_compute_exact_rates() {
        assert_eq!(decode_cpuid_15h_16h(0, 100, 24_000_000, None), None);
        let (src, hz, lapic_hz) = decode_cpuid_15h_16h(2, 250, 24_000_000, None).unwrap();
        assert_eq!(src, CalibrationSource::Cpuid15hCrystal);
        assert_eq!(hz, 3_000_000_000);
        assert_eq!(lapic_hz, Some(1_500_000));

        let hv = decode_hypervisor_freq_leaf(3_600_000, 1_000_000, 16).unwrap();
        assert_eq!(hv.tsc_hz, Some(3_600_000_000));
        assert_eq!(hv.lapic_timer_hz, Some(62_500_000));

        // 11,932 PIT ticks (~10.00015 ms): 40,000,604 TSC cycles -> ~4.0 GHz
        let pit_hz = pit_window_ticks_to_hz(40_000_604, 11_932).unwrap();
        assert!((3_999_999_000..=4_000_001_000).contains(&pit_hz));

        let (med, ppm) = median_and_spread_ppm(3_999_000_000, 4_000_000_000, 4_001_000_000);
        assert_eq!(med, 4_000_000_000);
        assert_eq!(ppm, 500);

        assert_eq!(
            compute_periodic_initial_count(62_500_000, 100),
            Some(625_000)
        );
        assert_eq!(compute_periodic_initial_count(0, 100), None);
    }
}
