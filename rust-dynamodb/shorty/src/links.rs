//! Link operations against the `shorty` table.

use aws_sdk_dynamodb::Client;
use chrono::{TimeDelta, Utc};

use crate::error::AppError;
use crate::model::{Link, attr};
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
    client: &Client,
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
            put_new_link(client, &link).await?;
            Ok(link)
        }
        None => insert_with_generated_code(client, generate_code, build).await,
    }
}

/// Tries codes from `next_code` until one is free, up to `MAX_GENERATED_ATTEMPTS`.
/// The generator is a parameter so tests can force collisions.
async fn insert_with_generated_code(
    client: &Client,
    mut next_code: impl FnMut() -> String,
    build: impl Fn(&str) -> Link,
) -> Result<Link, AppError> {
    let mut last_err = None;

    for _ in 0..MAX_GENERATED_ATTEMPTS {
        let link = build(&next_code());
        match put_new_link(client, &link).await {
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
async fn put_new_link(client: &Client, link: &Link) -> Result<(), AppError> {
    client
        .put_item()
        .table_name(TABLE_NAME)
        .set_item(Some(link.to_item()))
        .condition_expression(format!("attribute_not_exists({})", attr::PK))
        .send()
        .await
        .map(|_| ())
        .map_err(|err| {
            let taken = err
                .as_service_error()
                .is_some_and(|e| e.is_conditional_check_failed_exception());
            if taken {
                AppError::CodeTaken(link.code.clone())
            } else {
                AppError::Dynamo(err.into())
            }
        })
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
        let client = crate::db::client().await;
        let taken = generate_code();
        let fresh = generate_code();
        put_new_link(&client, &test_link(&taken)).await.unwrap();

        // First generated code collides, second one is free.
        let mut codes = vec![fresh.clone(), taken.clone()];
        let link = insert_with_generated_code(&client, || codes.pop().unwrap(), test_link)
            .await
            .unwrap();

        assert_eq!(link.code, fresh);
    }

    #[tokio::test]
    #[ignore = "needs DynamoDB Local with the shorty table"]
    async fn gives_up_after_max_attempts() {
        let client = crate::db::client().await;
        let taken = generate_code();
        put_new_link(&client, &test_link(&taken)).await.unwrap();

        let mut calls = 0;
        let result = insert_with_generated_code(
            &client,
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
}
