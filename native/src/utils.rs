use smithay::utils::SERIAL_COUNTER;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn new_serial() -> u32 {
    SERIAL_COUNTER.next_serial().into()
}

pub fn get_time() -> u32 {
    let time: u128 = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis();
    time as u32
}

// Monotonic clock time as (seconds, nanoseconds), matching the CLOCK_MONOTONIC
// clock id advertised to wp_presentation clients (e.g. gamescope).
pub fn get_monotonic() -> (u64, u32) {
    unsafe {
        let mut ts: libc::timespec = std::mem::zeroed();
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
        (ts.tv_sec as u64, ts.tv_nsec as u32)
    }
}

// Monotonic time in milliseconds (u32), for wl_pointer/wl_keyboard event
// timestamps. Input timestamps MUST be in the CLOCK_MONOTONIC domain or
// Xwayland mis-processes them (this is what wlroots/Hyprland use).
pub fn get_monotonic_ms() -> u32 {
    let (sec, nsec) = get_monotonic();
    (sec.wrapping_mul(1000).wrapping_add((nsec / 1_000_000) as u64)) as u32
}

// Monotonic time in microseconds (u64), for the relative-pointer protocol.
pub fn get_monotonic_us() -> u64 {
    let (sec, nsec) = get_monotonic();
    sec.wrapping_mul(1_000_000)
        .wrapping_add((nsec / 1000) as u64)
}

pub fn to_fixed(v: f64) -> i32 {
    (v * 256.0) as i32
}

pub fn to_fixed2(v1: f64, v2: f64) -> (i32, i32) {
    (to_fixed(v1), to_fixed(v2))
}
