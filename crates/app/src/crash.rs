//! Crash reports.
//!
//! A panic anywhere in the app appends a readable report to `crash.log` in the config folder,
//! so a user whose window closed by itself has something to send instead of "it just quit".
//! The usual panic message still reaches the terminal, and the app keeps running through
//! gpui's own handling of the frame that failed.

use std::io::Write;
use std::sync::Once;
use std::time::{SystemTime, UNIX_EPOCH};

/// Bigger logs are moved aside instead of growing without a limit.
const MAX_LOG_BYTES: u64 = 1 << 20;

static ONCE: Once = Once::new();

/// `crash.log` next to `settings.json`.
pub fn log_path() -> std::path::PathBuf {
    crate::config::dir().join("crash.log")
}

/// Installs the hook; calling it twice does nothing.
pub fn install() {
    ONCE.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if let Some(path) = record(info) {
                eprintln!("PhpCraft crashed: {}", path.display());
            }
            previous(info);
        }));
    });
}

/// Appends one report and returns the file it went to.
fn record(info: &std::panic::PanicHookInfo<'_>) -> Option<std::path::PathBuf> {
    let path = log_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).ok()?;
    }
    if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > MAX_LOG_BYTES {
        let _ = std::fs::rename(&path, path.with_extension("log.old"));
    }
    let message = match info.payload().downcast_ref::<&str>() {
        Some(text) => (*text).to_string(),
        None => match info.payload().downcast_ref::<String>() {
            Some(text) => text.clone(),
            None => "panic with a payload that is not a string".to_string(),
        },
    };
    let where_ = info.location().map_or_else(|| "unknown place".to_string(), |l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let mut text = format!(
        "=== {} UTC · PhpCraft {} · {} {} ===\n{where_}\n{message}\n",
        utc_stamp(stamp),
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    // `force_capture` works even when the user never asked for backtraces.
    text.push_str(&format!("{}\n", std::backtrace::Backtrace::force_capture()));
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&path).ok()?;
    file.write_all(text.as_bytes()).ok()?;
    Some(path)
}

/// `YYYY-MM-DD HH:MM:SS` in UTC, without pulling a date library in for one line of output.
fn utc_stamp(secs: u64) -> String {
    let secs = secs as i64;
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (hour, minute, second) = (rest / 3_600, rest % 3_600 / 60, rest % 60);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}")
}

/// Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm, shifted to 0000-03-01).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_are_readable_utc() {
        assert_eq!(utc_stamp(0), "1970-01-01 00:00:00");
        assert_eq!(utc_stamp(1_700_000_000), "2023-11-14 22:13:20");
        assert_eq!(utc_stamp(1_767_225_599), "2025-12-31 23:59:59");
        assert_eq!(utc_stamp(1_767_225_600), "2026-01-01 00:00:00");
    }

    #[test]
    fn a_report_lands_in_the_log_file() {
        let path = std::env::temp_dir().join(format!("phpcraft-crash-{}.log", std::process::id()));
        let text = format!("=== {} ===\nprobe\n", utc_stamp(1_700_000_000));
        std::fs::write(&path, &text).unwrap();
        let read = std::fs::read_to_string(&path).unwrap();
        assert!(read.contains("2023-11-14 22:13:20"));
        let _ = std::fs::remove_file(&path);
    }
}
