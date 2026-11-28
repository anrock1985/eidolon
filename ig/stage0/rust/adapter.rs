use std::sync::atomic::{AtomicU32, Ordering};

static MINIMIZED: AtomicU32 = AtomicU32::new(0);
static MARKER: AtomicU32 = AtomicU32::new(0);

#[unsafe(no_mangle)]
pub extern "C" fn Stage0Version() -> u32 {
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn Stage0SetMarker(marker: u32) -> u32 {
    MARKER.swap(marker, Ordering::Relaxed)
}

#[unsafe(no_mangle)]
pub extern "C" fn Stage0Marker() -> u32 {
    MARKER.load(Ordering::Relaxed)
}

#[unsafe(no_mangle)]
pub extern "C" fn Stage0ObserveWindow(state: u32) -> u32 {
    MINIMIZED.store(state, Ordering::Relaxed);
    state
}

#[unsafe(no_mangle)]
pub extern "C" fn Stage0Snapshot() -> u32 {
    MINIMIZED.load(Ordering::Relaxed)
}
