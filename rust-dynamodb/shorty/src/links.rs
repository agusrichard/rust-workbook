//! Link operations against the `shorty` table.

use std::collections::HashMap;

use aws_sdk_dynamodb::types::AttributeValue;
use chrono::{NaiveDate, TimeDelta, Utc};

use crate::capacity::Unit;
use crate::db::Db;
use crate::error::AppError;
use crate::model::{self, Link, META_SK, attr};
use crate::table::TABLE_NAME;

const CODE_LEN: usize = 7;

/// Alphanumeric only: nanoid's default alphabet includes `-`, and a code
/// starting with `-` would be parsed as a flag by `shorty resolve`.
const CODE_ALPHABET: [char; 62] = [
    'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o', 'p', 'q', 'r', 's',
    't', 'u', 'v', 'w', 'x', 'y', 'z', 'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I', 'J', 'K', 'L',
    'M', 'N', 'O', 'P', 'Q', 'R', 'S', 'T', 'U', 'V', 'W', 'X', 'Y', 'Z', '0', '1', '2', '3', '4',
    '5', '6', '7', '8', '9',
];

/// First attempt + 3 retries when a *generated* code collides.
const MAX_GENERATED_ATTEMPTS: usize = 4;

pub fn generate_code() -> String {
    nanoid::nanoid!(CODE_LEN, &CODE_ALPHABET)
}

/// Creates a link. With a custom code, a collision is reported straight away;
/// with a generated code, a collision triggers a retry with a fresh code.
pub async fn create_link(
    db: &Db,
    url: &str,
    owner: &str,
    custom_code: Option<&str>,
    ttl: Option<TimeDelta>,
) -> Result<Link, AppError> {
    let now = Utc::now();
    // TTL needs epoch *seconds* as a Number.
    let expires_at = ttl.map(|ttl| (now + ttl).timestamp());
    let build = |code: &str| Link::new(code, url, owner, now, expires_at);

    match custom_code {
        Some(code) => {
            let link = build(code);
            put_new_link(db, &link).await?;
            Ok(link)
        }
        None => insert_with_generated_code(db, generate_code, build).await,
    }
}

/// Tries codes from `next_code` until one is free, up to `MAX_GENERATED_ATTEMPTS`.
/// The generator is a parameter so tests can force collisions.
async fn insert_with_generated_code(
    db: &Db,
    mut next_code: impl FnMut() -> String,
    build: impl Fn(&str) -> Link,
) -> Result<Link, AppError> {
    let mut last_err = None;

    for _ in 0..MAX_GENERATED_ATTEMPTS {
        let link = build(&next_code());
        match put_new_link(db, &link).await {
            Ok(()) => return Ok(link),
            Err(err @ AppError::CodeTaken(_)) => last_err = Some(err),
            Err(err) => return Err(err),
        }
    }

    Err(last_err.expect("MAX_GENERATED_ATTEMPTS is at least 1"))
}

/// `PutItem` that only succeeds if no item with the same key exists yet.
///
/// The condition is evaluated against the item with the *same full key*
/// (`PK = LINK#<code>`, `SK = META`), so `attribute_not_exists(PK)` reads as
/// "this exact item doesn't exist". Without it, `PutItem` would silently
/// overwrite someone else's link.
async fn put_new_link(db: &Db, link: &Link) -> Result<(), AppError> {
    db.client
        .put_item()
        .table_name(TABLE_NAME)
        .set_item(Some(link.to_item()))
        .condition_expression(format!("attribute_not_exists({})", attr::PK))
        .return_consumed_capacity(db.meter.level())
        .send()
        .await
        .map(|out| {
            db.meter
                .record("PutItem META", Unit::Write, out.consumed_capacity())
        })
        .map_err(|err| {
            let taken = err
                .as_service_error()
                .is_some_and(|e| e.is_conditional_check_failed_exception());
            if taken {
                AppError::CodeTaken(link.code.clone())
            } else {
                AppError::dynamo(err)
            }
        })
}

/// Looks up a link, rejects it if expired, and counts the click.
pub async fn resolve_link(db: &Db, code: &str, consistent: bool) -> Result<Link, AppError> {
    let now = Utc::now();
    let link = get_link(db, code, consistent).await?;

    if link.is_expired(now) {
        return Err(AppError::Expired(code.to_string()));
    }

    // Day buckets are in UTC so every client agrees on what "today" is.
    record_click(db, code, now.date_naive(), link.expires_at).await?;
    Ok(link)
}

/// `GetItem` on the link's `META` item. A strongly `consistent` read costs
/// twice as much as the default eventually consistent one.
pub async fn get_link(db: &Db, code: &str, consistent: bool) -> Result<Link, AppError> {
    let output = db
        .client
        .get_item()
        .table_name(TABLE_NAME)
        .set_key(Some(meta_key(code)))
        .consistent_read(consistent)
        .return_consumed_capacity(db.meter.level())
        .send()
        .await
        .map_err(AppError::dynamo)?;
    db.meter
        .record("GetItem META", Unit::Read, output.consumed_capacity());

    let item = output
        .item()
        .ok_or_else(|| AppError::NotFound(code.to_string()))?;
    Link::from_item(item)
}

/// Bumps the total on `META` and today's `DAY#` counter with atomic `ADD`s.
///
/// `ADD` is applied server-side, so concurrent clicks never lose updates.
/// A read-modify-write (`GetItem`, `+1` in Rust, `PutItem`) would: two clients
/// read 5, both write 6, and one click disappears.
///
/// The updates run in order, `META` first, and `META` is conditional on the
/// link existing. `UpdateItem` is an upsert, so without that condition a click
/// racing with `delete` would recreate a zombie `META` item holding only
/// `clicks`. Running the day update second means a failed `META` update never
/// leaves an orphaned `DAY#` row behind.
///
/// The two writes aren't atomic together: if the second fails, the total is
/// one ahead of the daily sum. `TransactWriteItems` would fix that at twice the
/// write cost, which isn't worth it for click stats.
///
/// `DAY#` items copy the link's `expires_at`, so TTL removes them along with
/// `META` instead of leaving stale stats for a later link with the same code.
pub(crate) async fn record_click(
    db: &Db,
    code: &str,
    day: NaiveDate,
    expires_at: Option<i64>,
) -> Result<(), AppError> {
    let one = AttributeValue::N("1".into());

    let total = db
        .client
        .update_item()
        .table_name(TABLE_NAME)
        .set_key(Some(meta_key(code)))
        .update_expression(format!("ADD {} :one", attr::CLICKS))
        .condition_expression(format!("attribute_exists({})", attr::PK))
        .expression_attribute_values(":one", one.clone())
        .return_consumed_capacity(db.meter.level())
        .send()
        .await
        .map_err(|err| {
            let missing = err
                .as_service_error()
                .is_some_and(|e| e.is_conditional_check_failed_exception());
            if missing {
                AppError::NotFound(code.to_string())
            } else {
                AppError::dynamo(err)
            }
        })?;
    db.meter
        .record("UpdateItem META", Unit::Write, total.consumed_capacity());

    // No condition here: the first click of the day creates the item.
    let mut request = db
        .client
        .update_item()
        .table_name(TABLE_NAME)
        .set_key(Some(item_key(model::link_pk(code), model::day_sk(day))))
        .expression_attribute_names("#count", attr::COUNT)
        .expression_attribute_values(":one", one)
        .return_consumed_capacity(db.meter.level());

    request = match expires_at {
        Some(expires_at) => request
            .update_expression("SET #ttl = :ttl ADD #count :one")
            .expression_attribute_names("#ttl", attr::EXPIRES_AT)
            .expression_attribute_values(":ttl", AttributeValue::N(expires_at.to_string())),
        None => request.update_expression("ADD #count :one"),
    };

    let daily = request.send().await.map_err(AppError::dynamo)?;
    db.meter
        .record("UpdateItem DAY", Unit::Write, daily.consumed_capacity());

    Ok(())
}

pub(crate) fn meta_key(code: &str) -> HashMap<String, AttributeValue> {
    item_key(model::link_pk(code), META_SK.to_string())
}

pub(crate) fn item_key(pk: String, sk: String) -> HashMap<String, AttributeValue> {
    HashMap::from([
        (attr::PK.to_string(), AttributeValue::S(pk)),
        (attr::SK.to_string(), AttributeValue::S(sk)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_codes_are_alphanumeric_and_fixed_length() {
        for _ in 0..1000 {
            let code = generate_code();
            assert_eq!(code.len(), CODE_LEN);
            assert!(code.chars().all(|c| c.is_ascii_alphanumeric()), "{code}");
        }
    }

    // The tests below talk to DynamoDB Local. Run them with:
    //   docker compose up -d && cargo run -- init && cargo test -- --ignored

    fn test_link(code: &str) -> Link {
        Link::new(
            code,
            "https://example.com",
            "integration-test",
            Utc::now(),
            None,
        )
    }

    #[tokio::test]
    #[ignore = "needs DynamoDB Local with the shorty table"]
    async fn retries_when_generated_code_collides() {
        let db = Db::connect(false).await;
        let taken = generate_code();
        let fresh = generate_code();
        put_new_link(&db, &test_link(&taken)).await.unwrap();

        // First generated code collides, second one is free.
        let mut codes = vec![fresh.clone(), taken.clone()];
        let link = insert_with_generated_code(&db, || codes.pop().unwrap(), test_link)
            .await
            .unwrap();

        assert_eq!(link.code, fresh);
    }

    #[tokio::test]
    #[ignore = "needs DynamoDB Local with the shorty table"]
    async fn gives_up_after_max_attempts() {
        let db = Db::connect(false).await;
        let taken = generate_code();
        put_new_link(&db, &test_link(&taken)).await.unwrap();

        let mut calls = 0;
        let result = insert_with_generated_code(
            &db,
            || {
                calls += 1;
                taken.clone()
            },
            test_link,
        )
        .await;

        assert!(matches!(result, Err(AppError::CodeTaken(code)) if code == taken));
        assert_eq!(calls, MAX_GENERATED_ATTEMPTS);
    }

    /// Reads `count` from a link's `DAY#` item, `None` if the item doesn't exist.
    async fn day_count(db: &Db, code: &str, day: NaiveDate) -> Option<u64> {
        let output = db
            .client
            .get_item()
            .table_name(TABLE_NAME)
            .set_key(Some(item_key(model::link_pk(code), model::day_sk(day))))
            .send()
            .await
            .unwrap();
        match output.item()?.get(attr::COUNT)? {
            AttributeValue::N(n) => Some(n.parse().unwrap()),
            other => panic!("count should be a number, got {other:?}"),
        }
    }

    #[tokio::test]
    #[ignore = "needs DynamoDB Local with the shorty table"]
    async fn resolve_counts_total_and_daily_clicks() {
        let db = Db::connect(false).await;
        let code = generate_code();
        put_new_link(&db, &test_link(&code)).await.unwrap();

        for _ in 0..5 {
            let link = resolve_link(&db, &code, false).await.unwrap();
            assert_eq!(link.url, "https://example.com");
        }

        let today = Utc::now().date_naive();
        assert_eq!(get_link(&db, &code, true).await.unwrap().clicks, 5);
        assert_eq!(day_count(&db, &code, today).await, Some(5));
    }

    #[tokio::test]
    #[ignore = "needs DynamoDB Local with the shorty table"]
    async fn concurrent_clicks_are_all_counted() {
        const CLICKS: u64 = 50;
        let db = Db::connect(false).await;
        let code = generate_code();
        let today = Utc::now().date_naive();
        put_new_link(&db, &test_link(&code)).await.unwrap();

        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..CLICKS {
            let (db, code) = (db.clone(), code.clone());
            tasks.spawn(async move { record_click(&db, &code, today, None).await });
        }
        while let Some(result) = tasks.join_next().await {
            result.unwrap().unwrap();
        }

        assert_eq!(get_link(&db, &code, true).await.unwrap().clicks, CLICKS);
        assert_eq!(day_count(&db, &code, today).await, Some(CLICKS));
    }

    #[tokio::test]
    #[ignore = "needs DynamoDB Local with the shorty table"]
    async fn missing_link_is_not_found_and_leaves_no_items() {
        let db = Db::connect(false).await;
        let code = generate_code();
        let today = Utc::now().date_naive();

        let err = resolve_link(&db, &code, false).await.unwrap_err();
        assert!(matches!(err, AppError::NotFound(_)), "{err}");

        // Calling record_click directly (as a click racing a delete would)
        // must not upsert a zombie META item or an orphaned DAY# item.
        let err = record_click(&db, &code, today, None).await.unwrap_err();
        assert!(matches!(err, AppError::NotFound(_)), "{err}");
        assert!(matches!(
            get_link(&db, &code, true).await,
            Err(AppError::NotFound(_))
        ));
        assert_eq!(day_count(&db, &code, today).await, None);
    }

    #[tokio::test]
    #[ignore = "needs DynamoDB Local with the shorty table"]
    async fn expired_link_is_rejected_and_not_counted() {
        let db = Db::connect(false).await;
        let code = generate_code();
        let expired_at = Utc::now().timestamp() - 10;
        let link = Link::new(
            &code,
            "https://example.com",
            "integration-test",
            Utc::now(),
            Some(expired_at),
        );
        put_new_link(&db, &link).await.unwrap();

        let err = resolve_link(&db, &code, false).await.unwrap_err();
        assert!(matches!(err, AppError::Expired(_)), "{err}");
        assert_eq!(get_link(&db, &code, true).await.unwrap().clicks, 0);
    }
}
