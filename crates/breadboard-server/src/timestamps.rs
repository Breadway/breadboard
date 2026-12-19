//! Canonical storage format for RFC3339 timestamps.
//!
//! SQLite stores timestamps as TEXT and several queries order or range-compare
//! those strings lexically. Mixed `Z` and `+00:00` suffixes with variable
//! fractional digits misorder same-second values, so every write uses one
//! fixed-width UTC format: nanosecond precision with a trailing `Z`.

use chrono::{DateTime, SecondsFormat, Utc};

/// Format a timestamp in the canonical stored form, e.g.
/// `2026-12-19T04:08:33.958000000Z`.
pub fn format(ts: DateTime<Utc>) -> String {
    ts.to_rfc3339_opts(SecondsFormat::Nanos, true)
}

/// Current time in the canonical stored form.
pub fn now() -> String {
    format(Utc::now())
}

/// Normalize an external RFC3339 timestamp to the canonical stored form.
/// Returns `None` when the input is not valid RFC3339.
pub fn normalize(raw: &str) -> Option<String> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| format(dt.with_timezone(&Utc)))
}

/// Normalize an external timestamp at a write boundary. Invalid input is
/// logged and preserved verbatim so it is visible instead of silently
/// replaced.
pub fn normalize_or_warn(raw: &str, field: &str) -> String {
    match normalize(raw) {
        Some(normalized) => normalized,
        None => {
            tracing::warn!(
                field,
                value = %raw,
                "invalid RFC3339 timestamp; storing raw value"
            );
            raw.to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_format_is_fixed_width_utc_z() {
        let ts = DateTime::parse_from_rfc3339("2026-12-19T04:08:33.9+00:00")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(format(ts), "2026-12-19T04:08:33.900000000Z");
        let ts = DateTime::parse_from_rfc3339("2026-12-19T04:08:33Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(format(ts), "2026-12-19T04:08:33.000000000Z");
    }

    #[test]
    fn normalize_accepts_z_and_offset_and_rejects_garbage() {
        assert_eq!(
            normalize("2026-12-19T04:08:33Z").as_deref(),
            Some("2026-12-19T04:08:33.000000000Z")
        );
        assert_eq!(
            normalize("2026-12-19T04:08:33.123456+00:00").as_deref(),
            Some("2026-12-19T04:08:33.123456000Z")
        );
        assert_eq!(normalize("not-a-timestamp"), None);
    }

    #[test]
    fn canonical_strings_sort_chronologically_within_a_second() {
        let earlier = format(
            DateTime::parse_from_rfc3339("2026-12-19T04:08:33.100Z")
                .unwrap()
                .with_timezone(&Utc),
        );
        let later = format(
            DateTime::parse_from_rfc3339("2026-12-19T04:08:33.9Z")
                .unwrap()
                .with_timezone(&Utc),
        );
        assert!(earlier < later);
    }
}
