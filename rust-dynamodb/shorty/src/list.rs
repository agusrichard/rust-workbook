//! `list`: links by owner through GSI1, one page at a time.

use std::collections::{BTreeMap, HashMap};

use aws_sdk_dynamodb::types::AttributeValue;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use crate::capacity::Unit;
use crate::db::Db;
use crate::error::AppError;
use crate::model::{self, LinkSummary, attr};
use crate::table::{GSI1_NAME, TABLE_NAME};

type Key = HashMap<String, AttributeValue>;

/// A GSI's `LastEvaluatedKey` holds the index keys and the table keys.
const CURSOR_KEYS: [&str; 4] = [attr::GSI1PK, attr::GSI1SK, attr::PK, attr::SK];

#[derive(Debug)]
pub struct Page {
    /// Newest first.
    pub links: Vec<LinkSummary>,
    /// Pass back as `--cursor` to get the following page.
    pub next_cursor: Option<String>,
}

/// GSI reads are always eventually consistent: a link created a moment ago
/// may not be listed yet.
pub async fn list_links(
    db: &Db,
    owner: &str,
    limit: i32,
    cursor: Option<&str>,
) -> Result<Page, AppError> {
    let start_key = cursor
        .map(|cursor| decode_cursor(cursor, owner))
        .transpose()?;

    let output = db
        .client
        .query()
        .table_name(TABLE_NAME)
        .index_name(GSI1_NAME)
        .key_condition_expression(format!("{} = :owner", attr::GSI1PK))
        .expression_attribute_values(":owner", AttributeValue::S(model::user_gsi_pk(owner)))
        .scan_index_forward(false)
        .limit(limit)
        .set_exclusive_start_key(start_key)
        .return_consumed_capacity(db.meter.level())
        .send()
        .await
        .map_err(AppError::dynamo)?;
    db.meter
        .record("Query GSI1", Unit::Read, output.consumed_capacity());

    Ok(Page {
        links: output
            .items()
            .iter()
            .map(LinkSummary::from_item)
            .collect::<Result<_, _>>()?,
        next_cursor: output.last_evaluated_key().map(encode_cursor).transpose()?,
    })
}

/// URL-safe base64 of a JSON object. All four key attributes are strings.
fn encode_cursor(key: &Key) -> Result<String, AppError> {
    let plain: BTreeMap<&str, &str> = key
        .iter()
        .map(|(name, value)| match value.as_s() {
            Ok(value) => Ok((name.as_str(), value.as_str())),
            Err(_) => Err(AppError::MalformedItem(format!(
                "key '{name}' is not a string"
            ))),
        })
        .collect::<Result<_, _>>()?;
    let json = serde_json::to_vec(&plain).expect("a string map always serializes");
    Ok(URL_SAFE_NO_PAD.encode(json))
}

/// Cursors come from the command line, so check the shape and the owner.
fn decode_cursor(cursor: &str, owner: &str) -> Result<Key, AppError> {
    let invalid = || AppError::InvalidInput("invalid cursor".into());

    let json = URL_SAFE_NO_PAD.decode(cursor).map_err(|_| invalid())?;
    let plain: BTreeMap<String, String> = serde_json::from_slice(&json).map_err(|_| invalid())?;

    if plain.len() != CURSOR_KEYS.len() || !CURSOR_KEYS.iter().all(|k| plain.contains_key(*k)) {
        return Err(invalid());
    }
    if plain[attr::GSI1PK] != model::user_gsi_pk(owner) {
        return Err(AppError::InvalidInput(
            "cursor belongs to a different owner".into(),
        ));
    }

    Ok(plain
        .into_iter()
        .map(|(name, value)| (name, AttributeValue::S(value)))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::links;

    fn sample_key() -> Key {
        CURSOR_KEYS
            .iter()
            .map(|name| {
                let value = if *name == attr::GSI1PK {
                    model::user_gsi_pk("alice")
                } else {
                    format!("value-of-{name}")
                };
                (name.to_string(), AttributeValue::S(value))
            })
            .collect()
    }

    #[test]
    fn cursor_round_trips() {
        let cursor = encode_cursor(&sample_key()).unwrap();
        assert_eq!(decode_cursor(&cursor, "alice").unwrap(), sample_key());
    }

    #[test]
    fn cursor_is_validated() {
        let cursor = encode_cursor(&sample_key()).unwrap();
        assert!(decode_cursor(&cursor, "bob").is_err());
        assert!(decode_cursor("not base64!", "alice").is_err());
        assert!(decode_cursor(&URL_SAFE_NO_PAD.encode("{}"), "alice").is_err());
    }

    #[tokio::test]
    #[ignore = "needs DynamoDB Local with the shorty table"]
    async fn pages_through_links_newest_first() {
        let db = Db::connect(false).await;
        let owner = format!("lister-{}", links::generate_code());

        let mut created = Vec::new();
        for _ in 0..7 {
            let link = links::create_link(&db, "https://example.com", &owner, None, None)
                .await
                .unwrap();
            created.push(link.code);
            // Distinct created_at values, so the order is well defined.
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        created.reverse();

        let mut seen = Vec::new();
        let mut sizes = Vec::new();
        let mut cursor = None;
        loop {
            let page = list_links(&db, &owner, 3, cursor.as_deref()).await.unwrap();
            sizes.push(page.links.len());
            seen.extend(page.links.into_iter().map(|l| l.code));
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }

        assert_eq!(sizes, [3, 3, 1]);
        assert_eq!(seen, created);
    }
}
