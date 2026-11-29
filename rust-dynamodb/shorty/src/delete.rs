//! `delete`: owner-only removal of a link and its daily stats.

use std::collections::HashMap;
use std::time::Duration;

use aws_sdk_dynamodb::operation::delete_item::DeleteItemError;
use aws_sdk_dynamodb::types::{
    AttributeValue, DeleteRequest, ReturnValuesOnConditionCheckFailure, WriteRequest,
};

use crate::capacity::Unit;
use crate::db::Db;
use crate::error::AppError;
use crate::links;
use crate::model::{self, attr};
use crate::table::TABLE_NAME;

/// `BatchWriteItem` accepts at most 25 requests.
const BATCH_SIZE: usize = 25;
const MAX_BATCH_ATTEMPTS: u32 = 8;

/// Deletes `META` (only if `owner` matches), then the `DAY#` items.
/// Returns how many `DAY#` items were removed.
pub async fn delete_link(db: &Db, code: &str, owner: &str) -> Result<usize, AppError> {
    match delete_meta(db, code, owner).await {
        Ok(()) => delete_days(db, code).await,
        Err(err @ AppError::NotFound(_)) => {
            // An earlier delete may have stopped halfway. With no META, any
            // DAY# rows left are orphans, so running delete again cleans up.
            delete_days(db, code).await?;
            Err(err)
        }
        Err(err) => Err(err),
    }
}

/// The ownership check is part of the write itself, so there's no gap between
/// "check the owner" and "delete".
async fn delete_meta(db: &Db, code: &str, owner: &str) -> Result<(), AppError> {
    let result = db
        .client
        .delete_item()
        .table_name(TABLE_NAME)
        .set_key(Some(links::meta_key(code)))
        // `owner` is a reserved word, hence the placeholder.
        .condition_expression("#owner = :owner")
        .expression_attribute_names("#owner", attr::OWNER)
        .expression_attribute_values(":owner", AttributeValue::S(owner.to_string()))
        // On failure, return the existing item (if any) so we can tell
        // "not yours" apart from "doesn't exist" without a second read.
        .return_values_on_condition_check_failure(ReturnValuesOnConditionCheckFailure::AllOld)
        .return_consumed_capacity(db.meter.level())
        .send()
        .await;

    match result {
        Ok(output) => {
            db.meter
                .record("DeleteItem META", Unit::Write, output.consumed_capacity());
            Ok(())
        }
        Err(err) => match err.as_service_error() {
            Some(DeleteItemError::ConditionalCheckFailedException(failed)) => {
                if failed.item().is_some_and(|item| !item.is_empty()) {
                    Err(AppError::Forbidden(code.to_string()))
                } else {
                    Err(AppError::NotFound(code.to_string()))
                }
            }
            _ => Err(AppError::dynamo(err)),
        },
    }
}

/// Queries the day keys with `begins_with`, then batch deletes them.
async fn delete_days(db: &Db, code: &str) -> Result<usize, AppError> {
    let mut pages = db
        .client
        .query()
        .table_name(TABLE_NAME)
        .key_condition_expression("PK = :pk AND begins_with(SK, :day)")
        .expression_attribute_values(":pk", AttributeValue::S(model::link_pk(code)))
        .expression_attribute_values(":day", AttributeValue::S(model::day_sk_prefix().into()))
        // Only the keys are needed to delete.
        .projection_expression("PK, SK")
        .consistent_read(true)
        .return_consumed_capacity(db.meter.level())
        .into_paginator()
        .send();

    let mut keys: Vec<HashMap<String, AttributeValue>> = Vec::new();
    while let Some(page) = pages.next().await {
        let page = page.map_err(AppError::dynamo)?;
        db.meter
            .record("Query DAY keys", Unit::Read, page.consumed_capacity());
        keys.extend(page.items.unwrap_or_default());
    }
    let count = keys.len();
    for chunk in keys.chunks(BATCH_SIZE) {
        let requests = chunk
            .iter()
            .map(|key| {
                let delete = DeleteRequest::builder()
                    .set_key(Some(key.clone()))
                    .build()
                    .expect("key is set");
                WriteRequest::builder().delete_request(delete).build()
            })
            .collect();
        write_batch(db, requests).await?;
    }
    Ok(count)
}

/// `BatchWriteItem` can succeed while leaving some requests unprocessed
/// (e.g. when throttled). Those must be resent, with backoff.
async fn write_batch(db: &Db, mut requests: Vec<WriteRequest>) -> Result<(), AppError> {
    for attempt in 0..MAX_BATCH_ATTEMPTS {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(50 << attempt)).await;
        }

        let output = db
            .client
            .batch_write_item()
            .request_items(TABLE_NAME, requests)
            .return_consumed_capacity(db.meter.level())
            .send()
            .await
            .map_err(AppError::dynamo)?;
        for consumed in output.consumed_capacity() {
            db.meter
                .record("BatchWriteItem DAY", Unit::Write, Some(consumed));
        }

        requests = output
            .unprocessed_items
            .and_then(|mut by_table| by_table.remove(TABLE_NAME))
            .unwrap_or_default();
        if requests.is_empty() {
            return Ok(());
        }
    }

    Err(AppError::Incomplete(format!(
        "{} items still unprocessed; run delete again",
        requests.len()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stats;
    use chrono::NaiveDate;

    async fn link_with_days(db: &Db, days: u64) -> String {
        let link = links::create_link(db, "https://example.com", "alice-test", None, None)
            .await
            .unwrap();
        let first = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        for offset in 0..days {
            links::record_click(db, &link.code, first + chrono::Days::new(offset), None)
                .await
                .unwrap();
        }
        link.code
    }

    async fn partition_size(db: &Db, code: &str) -> i32 {
        db.client
            .query()
            .table_name(TABLE_NAME)
            .key_condition_expression("PK = :pk")
            .expression_attribute_values(":pk", AttributeValue::S(model::link_pk(code)))
            .consistent_read(true)
            .send()
            .await
            .unwrap()
            .count()
    }

    #[tokio::test]
    #[ignore = "needs DynamoDB Local with the shorty table"]
    async fn only_the_owner_can_delete() {
        let db = Db::connect(false).await;
        let code = link_with_days(&db, 2).await;

        let result = delete_link(&db, &code, "bob-test").await;
        assert!(matches!(result, Err(AppError::Forbidden(_))), "{result:?}");
        assert_eq!(partition_size(&db, &code).await, 3);
        assert!(stats::link_stats(&db, &code, None, None).await.is_ok());
    }

    #[tokio::test]
    #[ignore = "needs DynamoDB Local with the shorty table"]
    async fn removes_meta_and_more_than_one_batch_of_days() {
        let db = Db::connect(false).await;
        let code = link_with_days(&db, 60).await;

        assert_eq!(delete_link(&db, &code, "alice-test").await.unwrap(), 60);
        assert_eq!(partition_size(&db, &code).await, 0);

        let again = delete_link(&db, &code, "alice-test").await;
        assert!(matches!(again, Err(AppError::NotFound(_))), "{again:?}");
    }

    #[tokio::test]
    #[ignore = "needs DynamoDB Local with the shorty table"]
    async fn retrying_delete_sweeps_orphaned_days() {
        let db = Db::connect(false).await;
        let code = link_with_days(&db, 3).await;
        // Simulate a delete that stopped right after removing META.
        delete_meta(&db, &code, "alice-test").await.unwrap();
        assert_eq!(partition_size(&db, &code).await, 3);

        let result = delete_link(&db, &code, "alice-test").await;
        assert!(matches!(result, Err(AppError::NotFound(_))), "{result:?}");
        assert_eq!(partition_size(&db, &code).await, 0);
    }
}
