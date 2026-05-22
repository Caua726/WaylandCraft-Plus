// Raw mouse input reader.
//
// Reads relative motion (REL_X/REL_Y) straight from the kernel evdev nodes
// (/dev/input/event*) on background threads, bypassing Minecraft's per-frame
// GLFW deltas. Those GLFW deltas are coarse and, routed through the X bridge,
// prone to pointer-warp feedback (the wild spinning). The evdev delta is the
// true physical movement, so forwarding it as Wayland relative-pointer motion
// gives FPS games (CS2) native-feeling mouse-look.
//
// Reading evdev requires read access to the nodes, normally granted by the
// `input` group. Opens are O_RDONLY and non-exclusive, so this coexists with
// the host compositor reading the same devices.

use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::thread;
use std::time::Duration;

static ACCUM_DX: AtomicI32 = AtomicI32::new(0);
static ACCUM_DY: AtomicI32 = AtomicI32::new(0);
static STARTED: AtomicBool = AtomicBool::new(false);

// struct input_event on 64-bit Linux: timeval(16) + type(2) + code(2) + value(4)
const EVENT_SIZE: usize = 24;
const EV_REL: u16 = 0x02;
const REL_X: u16 = 0x00;
const REL_Y: u16 = 0x01;

/// Start the background reader threads. Idempotent.
pub fn start() {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let devices = find_mouse_devices();
    eprintln!("[WLC-DBG] rawinput: starting, mouse devices = {devices:?}");
    for path in devices {
        thread::Builder::new()
            .name(format!("wlc-rawinput {path}"))
            .spawn(move || {
                loop {
                    if let Err(e) = read_loop(&path) {
                        eprintln!("[WLC-DBG] rawinput: {path} read ended: {e}");
                    }
                    // Device gone (unplug) or transient error: retry.
                    thread::sleep(Duration::from_millis(1000));
                }
            })
            .ok();
    }
}

/// Take the relative motion accumulated since the last poll, resetting it.
/// Packed as: dx in the high 32 bits, dy in the low 32 bits.
pub fn poll() -> i64 {
    let dx = ACCUM_DX.swap(0, Ordering::Relaxed);
    let dy = ACCUM_DY.swap(0, Ordering::Relaxed);
    ((dx as i64) << 32) | (dy as i64 & 0xffff_ffff)
}

fn read_loop(path: &str) -> std::io::Result<()> {
    let mut file = File::open(path)?;
    let mut buf = [0u8; EVENT_SIZE * 32];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        let mut off = 0;
        while off + EVENT_SIZE <= n {
            let etype = u16::from_ne_bytes([buf[off + 16], buf[off + 17]]);
            let code = u16::from_ne_bytes([buf[off + 18], buf[off + 19]]);
            let val = i32::from_ne_bytes([
                buf[off + 20],
                buf[off + 21],
                buf[off + 22],
                buf[off + 23],
            ]);
            if etype == EV_REL {
                match code {
                    REL_X => {
                        ACCUM_DX.fetch_add(val, Ordering::Relaxed);
                    }
                    REL_Y => {
                        ACCUM_DY.fetch_add(val, Ordering::Relaxed);
                    }
                    _ => {}
                }
            }
            off += EVENT_SIZE;
        }
    }
}

/// Discover pointing devices via /proc/bus/input/devices: any device whose
/// kernel handlers include a `mouseN` node (created for relative pointers).
///
/// Virtual devices (Sysfs under /devices/virtual/) are skipped: things like
/// "Mouse passthrough" or ydotool mirror the real mouse's motion, so reading
/// them too would double-count every movement.
fn find_mouse_devices() -> Vec<String> {
    let mut devices = Vec::new();
    let content =
        std::fs::read_to_string("/proc/bus/input/devices").unwrap_or_default();
    for block in content.split("\n\n") {
        let mut event: Option<String> = None;
        let mut is_mouse = false;
        let mut is_virtual = false;
        for line in block.lines() {
            if let Some(sysfs) = line.strip_prefix("S: Sysfs=") {
                if sysfs.contains("/virtual/") {
                    is_virtual = true;
                }
            }
            if let Some(handlers) = line.strip_prefix("H: Handlers=") {
                if handlers
                    .split_whitespace()
                    .any(|h| h.starts_with("mouse"))
                {
                    is_mouse = true;
                }
                for tok in handlers.split_whitespace() {
                    if let Some(num) = tok.strip_prefix("event") {
                        if !num.is_empty()
                            && num.bytes().all(|b| b.is_ascii_digit())
                        {
                            event = Some(format!("/dev/input/event{num}"));
                        }
                    }
                }
            }
        }
        if is_mouse && !is_virtual {
            if let Some(ev) = event {
                devices.push(ev);
            }
        }
    }
    devices
}
