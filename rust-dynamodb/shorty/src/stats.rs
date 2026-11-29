//! `stats`: query a link's item collection.

use std::collections::HashMap;

use aws_sdk_dynamodb::types::AttributeValue;
use chrono::NaiveDate;

use crate::capacity::Unit;
use crate::db::Db;
use crate::error::AppError;
use crate::links;
use crate::model::{self, DayClicks, Link, META_SK, attr};
use crate::table::TABLE_NAME;

type Item = HashMap<String, AttributeValue>;

#[derive(Debug)]
pub struct Stats {
    pub link: Link,
    /// Oldest first (DynamoDB returns items in sort key order).
    pub days: Vec<DayClicks>,
}

impl Stats {
    /// Clicks within the selected days. `link.clicks` is the all-time total.
    pub fn days_total(&self) -> u64 {
        self.days.iter().map(|d| d.count).sum()
    }
}

/// Without a range, one `Query` on the partition returns `META` and every
/// `DAY#` item together. With a range, `META` is read with `GetItem` and only
/// the matching days are queried, so days outside the range cost nothing.
pub async fn link_stats(
    db: &Db,
    code: &str,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
) -> Result<Stats, AppError> {
    if from.is_none() && to.is_none() {
        return whole_partition(db, code).await;
    }

    // An open end becomes the smallest/largest four-digit date.
    let from = from.unwrap_or_else(|| ymd(0, 1, 1));
    let to = to.unwrap_or_else(|| ymd(9999, 12, 31));
    if from > to {
        return Err(AppError::InvalidInput(format!(
            "--from ({from}) is after --to ({to})"
        )));
    }

    let link = links::get_link(db, code, false).await?;

    // BETWEEN compares strings. It works because `DAY#YYYY-MM-DD` is fixed
    // width and zero padded, so string order is date order.
    let items = query_partition(
        db,
        code,
        "PK = :pk AND SK BETWEEN :from AND :to",
        [(":from", model::day_sk(from)), (":to", model::day_sk(to))],
    )
    .await?;

    Ok(Stats {
        link,
        days: items
            .iter()
            .map(DayClicks::from_item)
            .collect::<Result<_, _>>()?,
    })
}

/// The "item collection" read: everything sharing `PK = LINK#<code>`.
async fn whole_partition(db: &Db, code: &str) -> Result<Stats, AppError> {
    let items = query_partition(db, code, "PK = :pk", []).await?;

    let mut link = None;
    let mut days = Vec::new();
    for item in &items {
        match item.get(attr::SK) {
            Some(AttributeValue::S(sk)) if sk == META_SK => link = Some(Link::from_item(item)?),
            _ => days.push(DayClicks::from_item(item)?),
        }
    }

    Ok(Stats {
        link: link.ok_or_else(|| AppError::NotFound(code.to_string()))?,
        days,
    })
}

/// Runs a `Query` on the link's partition, following every result page
/// (a single page is capped at 1 MB).
async fn query_partition(
    db: &Db,
    code: &str,
    key_condition: &str,
    extra_values: impl IntoIterator<Item = (&str, String)>,
) -> Result<Vec<Item>, AppError> {
    let mut request = db
        .client
        .query()
        .table_name(TABLE_NAME)
        .key_condition_expression(key_condition)
        .expression_attribute_values(":pk", AttributeValue::S(model::link_pk(code)))
        .return_consumed_capacity(db.meter.level());
    for (name, value) in extra_values {
        request = request.expression_attribute_values(name, AttributeValue::S(value));
    }

    let mut pages = request.into_paginator().send();
    let mut items = Vec::new();
    while let Some(page) = pages.next().await {
        let page = page.map_err(AppError::dynamo)?;
        db.meter
            .record("Query partition", Unit::Read, page.consumed_capacity());
        items.extend(page.items.unwrap_or_default());
    }
    Ok(items)
}

fn ymd(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).expect("valid constant date")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "needs DynamoDB Local with the shorty table"]
    async fn stats_filters_by_range_and_sums_to_total() {
        let db = Db::connect(false).await;
        let code = links::generate_code();
        links::create_link(
            &db,
            "https://example.com",
            "integration-test",
            Some(&code),
            None,
        )
        .await
        .unwrap();

        // Seed out of order: 1 click on the 1st, 2 on the 2nd, 3 on the 10th.
        for (day, clicks) in [(10, 3), (1, 1), (2, 2)] {
            for _ in 0..clicks {
                links::record_click(&db, &code, ymd(2026, 11, day), None)
                    .await
                    .unwrap();
            }
        }
        let days = |stats: &Stats| -> Vec<(NaiveDate, u64)> {
            stats.days.iter().map(|d| (d.date, d.count)).collect()
        };
        let d = |day| ymd(2026, 11, day);

        let all = link_stats(&db, &code, None, None).await.unwrap();
        assert_eq!(days(&all), [(d(1), 1), (d(2), 2), (d(10), 3)]);
        assert_eq!(all.days_total(), 6);
        assert_eq!(all.link.clicks, 6);

        let both = link_stats(&db, &code, Some(d(2)), Some(d(9)))
            .await
            .unwrap();
        assert_eq!(days(&both), [(d(2), 2)]);

        let from = link_stats(&db, &code, Some(d(2)), None).await.unwrap();
        assert_eq!(days(&from), [(d(2), 2), (d(10), 3)]);

        let to = link_stats(&db, &code, None, Some(d(2))).await.unwrap();
        assert_eq!(days(&to), [(d(1), 1), (d(2), 2)]);

        let backwards = link_stats(&db, &code, Some(d(9)), Some(d(2))).await;
        assert!(matches!(backwards, Err(AppError::InvalidInput(_))));
    }

    #[tokio::test]
    #[ignore = "needs DynamoDB Local with the shorty table"]
    async fn stats_of_missing_link_is_not_found() {
        let db = Db::connect(false).await;
        let code = links::generate_code();
        for from in [None, Some(ymd(2026, 1, 1))] {
            let result = link_stats(&db, &code, from, None).await;
            assert!(matches!(result, Err(AppError::NotFound(_))));
        }
    }
}
