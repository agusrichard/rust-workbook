//! Value parsers for CLI arguments (used by clap's `value_parser`).

use chrono::TimeDelta;

const MAX_CODE_LEN: usize = 32;

/// Parses a TTL like `30s`, `15m`, `12h` or `7d`.
pub fn parse_ttl(input: &str) -> Result<TimeDelta, String> {
    let input = input.trim();
    let unit_at = input
        .find(|c: char| !c.is_ascii_digit())
        .ok_or_else(|| format!("'{input}' has no unit; use s, m, h or d (e.g. 7d)"))?;
    let (amount, unit) = input.split_at(unit_at);

    let amount: i64 = amount
        .parse()
        .map_err(|_| format!("'{input}' must start with a whole number (e.g. 7d)"))?;
    if amount == 0 {
        return Err("TTL must be greater than zero".into());
    }

    let ttl = match unit {
        "s" => TimeDelta::try_seconds(amount),
        "m" => TimeDelta::try_minutes(amount),
        "h" => TimeDelta::try_hours(amount),
        "d" => TimeDelta::try_days(amount),
        _ => return Err(format!("unknown unit '{unit}'; use s, m, h or d")),
    };
    ttl.ok_or_else(|| format!("TTL '{input}' is too large"))
}

/// Custom short codes: 1-32 chars of `[A-Za-z0-9_-]`, not starting with `-`
/// (so `shorty resolve <code>` never mistakes it for a flag).
pub fn parse_code(input: &str) -> Result<String, String> {
    let valid_chars = input
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');

    if input.is_empty() || input.len() > MAX_CODE_LEN {
        Err(format!("code must be 1-{MAX_CODE_LEN} characters"))
    } else if !valid_chars {
        Err("code may only contain letters, digits, '-' and '_'".into())
    } else if input.starts_with('-') {
        Err("code must not start with '-'".into())
    } else {
        Ok(input.to_string())
    }
}

/// Minimal sanity check: an http(s) URL with something after the scheme.
pub fn parse_url(input: &str) -> Result<String, String> {
    let rest = input
        .strip_prefix("https://")
        .or_else(|| input.strip_prefix("http://"));
    match rest {
        Some(rest) if !rest.is_empty() => Ok(input.to_string()),
        _ => Err(format!("'{input}' must be an http:// or https:// URL")),
    }
}

/// Owners become part of a key (`USER#<owner>`), so reject blanks.
pub fn parse_owner(input: &str) -> Result<String, String> {
    let owner = input.trim();
    if owner.is_empty() {
        Err("owner must not be empty".into())
    } else {
        Ok(owner.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ttl_units() {
        assert_eq!(parse_ttl("30s"), Ok(TimeDelta::seconds(30)));
        assert_eq!(parse_ttl("15m"), Ok(TimeDelta::minutes(15)));
        assert_eq!(parse_ttl("12h"), Ok(TimeDelta::hours(12)));
        assert_eq!(parse_ttl("7d"), Ok(TimeDelta::days(7)));
    }

    #[test]
    fn ttl_rejects_bad_input() {
        for bad in [
            "",
            "7",
            "d",
            "0h",
            "-1d",
            "1.5h",
            "3w",
            "99999999999999999d",
        ] {
            assert!(parse_ttl(bad).is_err(), "expected '{bad}' to be rejected");
        }
    }

    #[test]
    fn code_validation() {
        assert_eq!(parse_code("rust"), Ok("rust".into()));
        assert_eq!(parse_code("my_link-2"), Ok("my_link-2".into()));
        for bad in ["", "-abc", "has space", "a#b", &"x".repeat(33)] {
            assert!(parse_code(bad).is_err(), "expected '{bad}' to be rejected");
        }
    }

    #[test]
    fn url_validation() {
        assert!(parse_url("https://rust-lang.org").is_ok());
        assert!(parse_url("http://localhost:3000/x").is_ok());
        for bad in ["rust-lang.org", "ftp://x", "https://"] {
            assert!(parse_url(bad).is_err(), "expected '{bad}' to be rejected");
        }
    }

    #[test]
    fn owner_validation() {
        assert_eq!(parse_owner(" alice "), Ok("alice".into()));
        assert!(parse_owner("   ").is_err());
    }
}
