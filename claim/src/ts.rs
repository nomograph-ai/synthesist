//! Timestamp conversions shared by the substrate modules.
//!
//! The substrate pins two timestamp encodings, and both live here so no
//! other module hand-rolls them:
//!
//! - the canonical `xsd:dateTime` string, `YYYY-MM-DDTHH:MM:SS.mmmZ`
//!   (UTC, exactly three fractional digits, trailing `Z`), whose lexical
//!   order equals chronological order;
//! - integer milliseconds since the Unix epoch, which the v2 Automerge
//!   shim stores and the legacy claim id hashes.

use time::macros::format_description;
use time::{OffsetDateTime, UtcOffset};

/// Format `dt` as the canonical `YYYY-MM-DDTHH:MM:SS.mmmZ` string.
///
/// The instant is converted to UTC first and sub-millisecond digits are
/// truncated, never rounded.
pub(crate) fn iso_millis(dt: OffsetDateTime) -> String {
    let fmt =
        format_description!("[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z");
    // Formatting a calendar date-time with a literal-only description
    // cannot fail: every component is present and nothing is fallible.
    dt.to_offset(UtcOffset::UTC)
        .format(fmt)
        .expect("canonical timestamp format is infallible")
}

/// Milliseconds since the Unix epoch, rounded toward negative infinity.
pub(crate) fn unix_millis(dt: OffsetDateTime) -> i64 {
    // The supported `OffsetDateTime` range is years -9999..=9999, about
    // 3.2e14 ms either side of the epoch, far inside `i64`.
    dt.unix_timestamp_nanos().div_euclid(1_000_000) as i64
}

/// The UTC instant `ms` milliseconds after the Unix epoch, or `None`
/// when it falls outside the representable range.
pub(crate) fn from_unix_millis(ms: i64) -> Option<OffsetDateTime> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[test]
    fn iso_millis_pads_and_truncates_to_three_digits() {
        assert_eq!(
            iso_millis(datetime!(2026-05-29 04:30:00 UTC)),
            "2026-05-29T04:30:00.000Z"
        );
        assert_eq!(
            iso_millis(datetime!(2026-05-29 04:30:00.123_999_999 UTC)),
            "2026-05-29T04:30:00.123Z"
        );
    }

    #[test]
    fn iso_millis_converts_to_utc() {
        assert_eq!(
            iso_millis(datetime!(2026-05-29 06:30:00 +02:00)),
            "2026-05-29T04:30:00.000Z"
        );
    }

    #[test]
    fn unix_millis_round_trips() {
        for ms in [0_i64, 1, -1, 1_700_000_000_000, -1_700_000_000_123] {
            let dt = from_unix_millis(ms).unwrap();
            assert_eq!(unix_millis(dt), ms);
        }
    }

    #[test]
    fn unix_millis_floors_sub_millisecond_digits() {
        assert_eq!(
            unix_millis(datetime!(1970-01-01 00:00:00.001_999_999 UTC)),
            1
        );
        assert_eq!(unix_millis(datetime!(1969-12-31 23:59:59.999_500 UTC)), -1);
    }

    #[test]
    fn from_unix_millis_rejects_out_of_range() {
        assert!(from_unix_millis(i64::MAX).is_none());
        assert!(from_unix_millis(i64::MIN).is_none());
    }
}
