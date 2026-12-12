//! Shared helpers for instant transfers into a portal user's own drive.

use std::time::{SystemTime, UNIX_EPOCH};

/// Millisecond precision keeps two players that start at the same moment from
/// sharing one copy and hitting a concurrency limit on the same file.
pub(crate) fn timestamp_suffix() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or_default();
    let seconds = i64::try_from(millis / 1000).unwrap_or_default();
    let stamp = chrono::DateTime::from_timestamp(seconds, 0)
        .map(|time| time.format("%Y%m%d-%H%M%S").to_string())
        .unwrap_or_else(|| seconds.to_string());
    format!("{stamp}-{:03}", millis % 1000)
}

/// Add a transfer timestamp before the extension of a media file name.
pub(crate) fn timestamped_name(name: &str) -> String {
    let suffix = timestamp_suffix();
    match name.rsplit_once('.') {
        Some((stem, extension))
            if !stem.is_empty()
                && !extension.is_empty()
                && extension.len() <= 16
                && extension.bytes().all(|byte| byte.is_ascii_alphanumeric()) =>
        {
            format!("{stem}-{suffix}.{extension}")
        }
        _ => format!("{name}-{suffix}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_names_are_readable_and_distinct() {
        let first = timestamped_name("movie.mkv");
        assert!(first.starts_with("movie-"));
        assert!(first.ends_with(".mkv"));
        assert_eq!(first.len(), "movie-20260101-000000-000.mkv".len());
        std::thread::sleep(std::time::Duration::from_millis(2));
        assert_ne!(first, timestamped_name("movie.mkv"));
        assert!(timestamped_name("no-extension").starts_with("no-extension-"));
    }
}
