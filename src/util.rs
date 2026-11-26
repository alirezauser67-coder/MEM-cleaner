//! Small helpers shared across modules.

/// Convert a Rust string to a NUL-terminated UTF-16 string for Win32 APIs.
pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Copy a Rust string into a fixed-size UTF-16 buffer (e.g. a tray tooltip).
pub fn fill_wide(buf: &mut [u16], s: &str) {
    let encoded = s.encode_utf16();
    for (slot, unit) in buf.iter_mut().zip(encoded) {
        *slot = unit;
    }
    // NUL terminate within the available space.
    let used = s.encode_utf16().count().min(buf.len().saturating_sub(1));
    buf[used] = 0;
}

/// Current Unix timestamp in seconds (`_r_unixtime_now`).
pub fn unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// System uptime as `Xd HH:MM:SS`.
pub fn uptime_string() -> String {
    let seconds = unsafe { crate::ffi::GetTickCount64() } / 1000;
    format!(
        "{}d {:02}:{:02}:{:02}",
        seconds / 86_400,
        (seconds / 3600) % 24,
        (seconds / 60) % 60,
        seconds % 60
    )
}

/// Current local time as `HH:MM:SS`, used for live snapshot timestamps.
pub fn clock_string() -> String {
    let secs = unix_seconds() % 86_400;
    format!("{:02}:{:02}:{:02}", secs / 3600, (secs / 60) % 60, secs % 60)
}

/// Human readable byte size, mirroring `_r_format_bytesize64`.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes == 0 {
        return "0 B".to_string();
    }

    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }

    if unit == 0 {
        format!("{} {}", bytes, UNITS[unit])
    } else {
        format!("{:.2} {}", value, UNITS[unit])
    }
}
