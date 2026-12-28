use time::format_description::well_known::{Iso8601, Rfc3339};
use time::{Date, OffsetDateTime, UtcOffset};

fn offset(secs: i32) -> UtcOffset {
    UtcOffset::from_whole_seconds(secs).unwrap_or(UtcOffset::UTC)
}

/// The unix second `ts` as local time with its offset, such as `2026-12-28T09:15:00+09:00`.
pub(super) fn local(ts: i64, offset_secs: i32) -> Option<String> {
    let utc = OffsetDateTime::from_unix_timestamp(ts).ok()?;
    utc.checked_to_offset(offset(offset_secs))?.format(&Rfc3339).ok()
}

/// Reads what [`local`] writes, or a date alone as the start of that local day.
pub(super) fn parse(text: &str, offset_secs: i32) -> Result<i64, String> {
    let day = |date: Date| date.midnight().assume_offset(offset(offset_secs));
    OffsetDateTime::parse(text, &Rfc3339)
        .or_else(|_| Date::parse(text, &Iso8601::DATE).map(day))
        .map(OffsetDateTime::unix_timestamp)
        .map_err(|_| format!("\"{text}\" is not a time. Write 2026-12-28 or 2026-12-28T09:15:00+09:00."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_is_read_as_it_is_written_and_a_date_begins_at_local_midnight() {
        let jst = 9 * 3600;
        let written = local(1_798_416_900, jst).unwrap();
        assert_eq!(written, "2026-12-28T09:15:00+09:00");
        assert_eq!(parse(&written, 0), Ok(1_798_416_900));
        assert_eq!(parse("2026-12-28", jst), Ok(1_798_416_900 - 9 * 3600 - 15 * 60));
        assert!(parse("yesterday", jst).is_err());
    }
}
