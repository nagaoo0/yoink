pub fn size_label(bytes: u64) -> String {
    let mut size = bytes as f64;
    for unit in ["B", "KB", "MB", "GB"] {
        if size < 1024.0 {
            let digits = if unit == "B" || size >= 100.0 { 0 } else { 1 };
            return format!("{size:.digits$} {unit}");
        }
        size /= 1024.0;
    }
    format!("{size:.1} TB")
}

pub fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

// std has no local time, so ask windows
#[repr(C)]
#[derive(Default)]
struct SystemTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    millisecond: u16,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn FileTimeToSystemTime(file_time: *const [u32; 2], out: *mut SystemTime) -> i32;
    fn SystemTimeToTzSpecificLocalTime(
        zone: *const u8,
        utc: *const SystemTime,
        local: *mut SystemTime,
    ) -> i32;
}

/// seconds since the unix epoch as local date and time
pub fn date_label(unix: i64) -> String {
    // windows counts 100 ns ticks from 1601
    let ticks = unix.saturating_add(11_644_473_600).max(0) as u64 * 10_000_000;
    let file_time = [ticks as u32, (ticks >> 32) as u32];
    let (mut utc, mut local) = (SystemTime::default(), SystemTime::default());
    // SAFETY: both get pointers to live values of the layout windows expects; a null zone means
    // the current one
    let ok = unsafe {
        FileTimeToSystemTime(&file_time, &mut utc) != 0
            && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) != 0
    };
    let months = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    match months.get(usize::from(local.month).wrapping_sub(1)) {
        Some(month) if ok => format!(
            "{} {month} {}, {:02}:{:02}",
            local.day, local.year, local.hour, local.minute
        ),
        _ => "Unknown".into(),
    }
}
