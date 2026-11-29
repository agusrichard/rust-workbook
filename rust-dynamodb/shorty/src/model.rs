//! Domain model and the single-table key layout.
//!
//! This is the ONLY place that knows how keys are spelled (`LINK#`, `DAY#`,
//! `USER#`, ...). Everything else goes through these helpers.
//!
//! | Entity       | PK            | SK               |
//! |--------------|---------------|------------------|
//! | Link         | `LINK#<code>` | `META`           |
//! | Daily clicks | `LINK#<code>` | `DAY#YYYY-MM-DD` |
//!
//! GSI1: `GSI1PK = USER#<owner>`, `GSI1SK = <created_at>`

use std::collections::HashMap;
use std::str::FromStr;

use aws_sdk_dynamodb::types::AttributeValue;
use chrono::{DateTime, NaiveDate, SecondsFormat, SubsecRound, Utc};

use crate::error::AppError;

/// Attribute names used in items.
pub mod attr {
    pub const PK: &str = "PK";
    pub const SK: &str = "SK";
    pub const GSI1PK: &str = "GSI1PK";
    pub const GSI1SK: &str = "GSI1SK";
    pub const URL: &str = "url";
    pub const OWNER: &str = "owner";
    pub const CREATED_AT: &str = "created_at";
    pub const CLICKS: &str = "clicks";
    pub const EXPIRES_AT: &str = "expires_at";
    /// Click counter on `DAY#` items. `count` is a DynamoDB reserved word, so
    /// expressions must refer to it through a `#placeholder`.
    pub const COUNT: &str = "count";
}

const LINK_PREFIX: &str = "LINK#";
const DAY_PREFIX: &str = "DAY#";
const USER_PREFIX: &str = "USER#";

/// Sort key of the link's metadata item.
pub const META_SK: &str = "META";

// ---------------------------------------------------------------------------
// Key helpers
// ---------------------------------------------------------------------------

pub fn link_pk(code: &str) -> String {
    format!("{LINK_PREFIX}{code}")
}

/// Extracts the short code from a `LINK#<code>` partition key.
pub fn code_from_pk(pk: &str) -> Option<&str> {
    pk.strip_prefix(LINK_PREFIX)
}

/// `DAY#YYYY-MM-DD`. Zero-padded, so string order == date order, which is what
/// makes `SK BETWEEN :from AND :to` work.
pub fn day_sk(date: NaiveDate) -> String {
    format!("{DAY_PREFIX}{}", date.format("%Y-%m-%d"))
}

/// Inverse of [`day_sk`].
pub fn date_from_day_sk(sk: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(sk.strip_prefix(DAY_PREFIX)?, "%Y-%m-%d").ok()
}

/// Prefix shared by all daily-click sort keys, for `begins_with(SK, :prefix)`.
pub fn day_sk_prefix() -> &'static str {
    DAY_PREFIX
}

pub fn user_gsi_pk(owner: &str) -> String {
    format!("{USER_PREFIX}{owner}")
}

/// Formats a timestamp as a fixed-width RFC 3339 string with millisecond
/// precision, e.g. `2026-11-26T08:30:00.123Z`.
///
/// Fixed width matters: it's used as `GSI1SK`, and lexicographic order only
/// matches time order when every value has the same shape. (With variable
/// precision, `...:00Z` would sort *after* `...:00.5Z` because `Z` > `.`.)
pub fn format_timestamp(ts: DateTime<Utc>) -> String {
    ts.to_rfc3339_opts(SecondsFormat::Millis, true)
}

// ---------------------------------------------------------------------------
// Link
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub code: String,
    pub url: String,
    pub owner: String,
    /// Stored with millisecond precision (see [`format_timestamp`]).
    pub created_at: DateTime<Utc>,
    pub clicks: u64,
    /// Epoch seconds; DynamoDB TTL requires a Number in this unit.
    pub expires_at: Option<i64>,
}

impl Link {
    /// Creates a new link with zero clicks. `created_at` is truncated to
    /// milliseconds so it survives a round trip through DynamoDB unchanged.
    pub fn new(
        code: impl Into<String>,
        url: impl Into<String>,
        owner: impl Into<String>,
        created_at: DateTime<Utc>,
        expires_at: Option<i64>,
    ) -> Self {
        Self {
            code: code.into(),
            url: url.into(),
            owner: owner.into(),
            created_at: created_at.trunc_subsecs(3),
            clicks: 0,
            expires_at,
        }
    }

    /// True once `now` has reached `expires_at`.
    ///
    /// DynamoDB's TTL deletion is a background job: on AWS it can lag by days,
    /// so readers must check expiry themselves instead of assuming expired
    /// items are gone. (DynamoDB Local also runs it, usually within seconds,
    /// after which an expired link reads as "not found".)
    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        self.expires_at
            .is_some_and(|expires_at| expires_at <= now.timestamp())
    }

    /// Converts to a full DynamoDB item, including key and GSI attributes.
    pub fn to_item(&self) -> HashMap<String, AttributeValue> {
        let created_at = format_timestamp(self.created_at);

        let mut item = HashMap::from([
            (attr::PK.to_string(), s(link_pk(&self.code))),
            (attr::SK.to_string(), s(META_SK)),
            (attr::GSI1PK.to_string(), s(user_gsi_pk(&self.owner))),
            (attr::GSI1SK.to_string(), s(&created_at)),
            (attr::URL.to_string(), s(&self.url)),
            (attr::OWNER.to_string(), s(&self.owner)),
            (attr::CREATED_AT.to_string(), s(created_at)),
            (attr::CLICKS.to_string(), n(self.clicks)),
        ]);

        // Omit the attribute entirely when there's no expiry: TTL ignores
        // items without it, and DynamoDB has no "null number".
        if let Some(expires_at) = self.expires_at {
            item.insert(attr::EXPIRES_AT.to_string(), n(expires_at));
        }

        item
    }

    /// Parses a link's `META` item. The code is recovered from `PK`.
    pub fn from_item(item: &HashMap<String, AttributeValue>) -> Result<Self, AppError> {
        let pk = get_s(item, attr::PK)?;
        let code = code_from_pk(pk)
            .ok_or_else(|| AppError::MalformedItem(format!("PK '{pk}' is not a link key")))?;

        let created_at_raw = get_s(item, attr::CREATED_AT)?;
        let created_at = DateTime::parse_from_rfc3339(created_at_raw)
            .map_err(|e| {
                AppError::MalformedItem(format!(
                    "bad {}: '{created_at_raw}': {e}",
                    attr::CREATED_AT
                ))
            })?
            .with_timezone(&Utc);

        Ok(Self {
            code: code.to_string(),
            url: get_s(item, attr::URL)?.to_string(),
            owner: get_s(item, attr::OWNER)?.to_string(),
            created_at,
            // Missing counter = no clicks yet.
            clicks: get_n_opt(item, attr::CLICKS)?.unwrap_or(0),
            expires_at: get_n_opt(item, attr::EXPIRES_AT)?,
        })
    }
}

// ---------------------------------------------------------------------------
// Other item shapes
// ---------------------------------------------------------------------------

/// One `DAY#` item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DayClicks {
    pub date: NaiveDate,
    pub count: u64,
}

impl DayClicks {
    pub fn from_item(item: &HashMap<String, AttributeValue>) -> Result<Self, AppError> {
        let sk = get_s(item, attr::SK)?;
        let date = date_from_day_sk(sk)
            .ok_or_else(|| AppError::MalformedItem(format!("SK '{sk}' is not a day key")))?;
        Ok(Self {
            date,
            count: get_n_opt(item, attr::COUNT)?.unwrap_or(0),
        })
    }
}

/// A link as seen through GSI1, which only holds the keys and `url`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkSummary {
    pub code: String,
    pub url: String,
    /// `GSI1SK`, i.e. the formatted `created_at`.
    pub created_at: String,
}

impl LinkSummary {
    pub fn from_item(item: &HashMap<String, AttributeValue>) -> Result<Self, AppError> {
        let pk = get_s(item, attr::PK)?;
        let code = code_from_pk(pk)
            .ok_or_else(|| AppError::MalformedItem(format!("PK '{pk}' is not a link key")))?;
        Ok(Self {
            code: code.to_string(),
            url: get_s(item, attr::URL)?.to_string(),
            created_at: get_s(item, attr::GSI1SK)?.to_string(),
        })
    }
}

// ---------------------------------------------------------------------------
// AttributeValue helpers
// ---------------------------------------------------------------------------

fn s(value: impl Into<String>) -> AttributeValue {
    AttributeValue::S(value.into())
}

/// DynamoDB sends numbers over the wire as strings.
fn n(value: impl ToString) -> AttributeValue {
    AttributeValue::N(value.to_string())
}

fn get_s<'a>(item: &'a HashMap<String, AttributeValue>, name: &str) -> Result<&'a str, AppError> {
    match item.get(name) {
        Some(AttributeValue::S(v)) => Ok(v),
        Some(other) => Err(AppError::MalformedItem(format!(
            "'{name}' should be a string, got {other:?}"
        ))),
        None => Err(AppError::MalformedItem(format!("missing '{name}'"))),
    }
}

fn get_n_opt<T: FromStr>(
    item: &HashMap<String, AttributeValue>,
    name: &str,
) -> Result<Option<T>, AppError> {
    match item.get(name) {
        Some(AttributeValue::N(v)) => v
            .parse()
            .map(Some)
            .map_err(|_| AppError::MalformedItem(format!("'{name}' is not a valid number: '{v}'"))),
        Some(other) => Err(AppError::MalformedItem(format!(
            "'{name}' should be a number, got {other:?}"
        ))),
        None => Ok(None),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    fn sample_link(expires_at: Option<i64>) -> Link {
        // Sub-millisecond precision on purpose: Link::new must truncate it.
        let created_at = Utc.with_ymd_and_hms(2026, 11, 26, 8, 30, 0).unwrap()
            + chrono::Duration::nanoseconds(123_456_789);
        Link::new(
            "abc1234",
            "https://rust-lang.org",
            "alice",
            created_at,
            expires_at,
        )
    }

    #[test]
    fn key_helpers() {
        assert_eq!(link_pk("abc1234"), "LINK#abc1234");
        assert_eq!(code_from_pk("LINK#abc1234"), Some("abc1234"));
        assert_eq!(code_from_pk("USER#alice"), None);
        assert_eq!(day_sk(date(2026, 11, 21)), "DAY#2026-11-21");
        assert_eq!(user_gsi_pk("alice"), "USER#alice");
        assert_eq!(META_SK, "META");
    }

    #[test]
    fn day_sk_is_zero_padded_so_string_order_matches_date_order() {
        let mut keys = vec![
            day_sk(date(2026, 11, 2)),
            day_sk(date(2026, 1, 15)),
            day_sk(date(2026, 11, 10)),
        ];
        keys.sort();
        assert_eq!(keys, ["DAY#2026-01-15", "DAY#2026-11-02", "DAY#2026-11-10"]);
        assert!(keys.iter().all(|k| k.starts_with(day_sk_prefix())));
    }

    #[test]
    fn timestamps_are_fixed_width() {
        let whole = Utc.with_ymd_and_hms(2026, 11, 26, 8, 30, 0).unwrap();
        assert_eq!(format_timestamp(whole), "2026-11-26T08:30:00.000Z");
        assert!(
            format_timestamp(whole) < format_timestamp(whole + chrono::Duration::milliseconds(500))
        );
    }

    #[test]
    fn link_round_trips_through_item() {
        for expires_at in [None, Some(1_764_000_000)] {
            let link = sample_link(expires_at);
            let parsed = Link::from_item(&link.to_item()).unwrap();
            assert_eq!(parsed, link);
        }
    }

    #[test]
    fn item_has_keys_and_gsi_attributes() {
        let item = sample_link(None).to_item();
        assert_eq!(item[attr::PK], AttributeValue::S("LINK#abc1234".into()));
        assert_eq!(item[attr::SK], AttributeValue::S("META".into()));
        assert_eq!(item[attr::GSI1PK], AttributeValue::S("USER#alice".into()));
        assert_eq!(
            item[attr::GSI1SK],
            AttributeValue::S("2026-11-26T08:30:00.123Z".into())
        );
        assert_eq!(item[attr::CLICKS], AttributeValue::N("0".into()));
        assert!(!item.contains_key(attr::EXPIRES_AT));
    }

    #[test]
    fn from_item_reports_missing_and_mistyped_attributes() {
        let mut item = sample_link(None).to_item();
        item.remove(attr::URL);
        let err = Link::from_item(&item).unwrap_err();
        assert!(err.to_string().contains("missing 'url'"), "{err}");

        let mut item = sample_link(None).to_item();
        item.insert(attr::CLICKS.into(), AttributeValue::S("five".into()));
        let err = Link::from_item(&item).unwrap_err();
        assert!(err.to_string().contains("should be a number"), "{err}");
    }

    #[test]
    fn missing_clicks_defaults_to_zero() {
        let mut item = sample_link(None).to_item();
        item.remove(attr::CLICKS);
        assert_eq!(Link::from_item(&item).unwrap().clicks, 0);
    }

    #[test]
    fn day_and_summary_items_parse() {
        let day = date(2026, 11, 5);
        assert_eq!(date_from_day_sk(&day_sk(day)), Some(day));
        assert_eq!(date_from_day_sk(META_SK), None);

        let item = HashMap::from([
            (attr::SK.to_string(), s(day_sk(day))),
            (attr::COUNT.to_string(), n(3)),
        ]);
        assert_eq!(
            DayClicks::from_item(&item).unwrap(),
            DayClicks {
                date: day,
                count: 3
            }
        );

        let summary = LinkSummary::from_item(&sample_link(None).to_item()).unwrap();
        assert_eq!(summary.code, "abc1234");
        assert_eq!(summary.created_at, "2026-11-26T08:30:00.123Z");
    }

    #[test]
    fn expiry() {
        let now = Utc.with_ymd_and_hms(2026, 11, 28, 12, 0, 0).unwrap();
        let ts = now.timestamp();

        assert!(!sample_link(None).is_expired(now));
        assert!(!sample_link(Some(ts + 1)).is_expired(now));
        assert!(sample_link(Some(ts)).is_expired(now));
        assert!(sample_link(Some(ts - 1)).is_expired(now));
    }
}
