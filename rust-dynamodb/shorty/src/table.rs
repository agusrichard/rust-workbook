//! Table lifecycle: create the `shorty` table, its GSI and TTL settings.

use std::time::Duration;

use crate::model::attr;
use anyhow::{Context, Result};
use aws_sdk_dynamodb::Client;
use aws_sdk_dynamodb::client::Waiters;
use aws_sdk_dynamodb::types::{
    AttributeDefinition, BillingMode, GlobalSecondaryIndex, KeySchemaElement, KeyType, Projection,
    ProjectionType, ScalarAttributeType, TimeToLiveSpecification, TimeToLiveStatus,
};

pub const TABLE_NAME: &str = "shorty";
pub const GSI1_NAME: &str = "GSI1";

const WAIT_TIMEOUT: Duration = Duration::from_secs(60);

/// Creates the table (optionally dropping it first) and makes sure TTL is on.
///
/// Safe to run repeatedly: an existing table is left untouched, apart from
/// enabling TTL if a previous run didn't get that far.
pub async fn init(client: &Client, reset: bool) -> Result<()> {
    if reset {
        delete_table(client).await?;
    }

    if create_table(client).await? {
        println!("table {TABLE_NAME} created");
    } else {
        println!("table {TABLE_NAME} already exists");
    }

    ensure_ttl(client).await
}

/// Returns `Ok(true)` if the table was created, `Ok(false)` if it already existed.
async fn create_table(client: &Client) -> Result<bool> {
    let result = client
        .create_table()
        .table_name(TABLE_NAME)
        // Only key attributes are declared up front; everything else is schemaless.
        .attribute_definitions(string_attr(attr::PK)?)
        .attribute_definitions(string_attr(attr::SK)?)
        .attribute_definitions(string_attr(attr::GSI1PK)?)
        .attribute_definitions(string_attr(attr::GSI1SK)?)
        .key_schema(key(attr::PK, KeyType::Hash)?)
        .key_schema(key(attr::SK, KeyType::Range)?)
        .global_secondary_indexes(gsi1()?)
        .billing_mode(BillingMode::PayPerRequest)
        .send()
        .await;

    match result {
        Ok(_) => {}
        Err(err) => {
            let err = err.into_service_error();
            if err.is_resource_in_use_exception() {
                return Ok(false);
            }
            return Err(err).context("failed to create table");
        }
    }

    // CreateTable returns while the table is still CREATING.
    client
        .wait_until_table_exists()
        .table_name(TABLE_NAME)
        .wait(WAIT_TIMEOUT)
        .await
        .context("timed out waiting for table to become ACTIVE")?;

    Ok(true)
}

/// GSI1: "links by owner, newest first". Only `url` is projected beyond the keys
/// (table keys PK/SK are always projected automatically).
fn gsi1() -> Result<GlobalSecondaryIndex> {
    Ok(GlobalSecondaryIndex::builder()
        .index_name(GSI1_NAME)
        .key_schema(key(attr::GSI1PK, KeyType::Hash)?)
        .key_schema(key(attr::GSI1SK, KeyType::Range)?)
        .projection(
            Projection::builder()
                .projection_type(ProjectionType::Include)
                .non_key_attributes(attr::URL)
                .build(),
        )
        .build()?)
}

/// Enables TTL on `expires_at` unless it's already enabled.
/// (UpdateTimeToLive errors if you enable TTL that is already enabled.)
async fn ensure_ttl(client: &Client) -> Result<()> {
    let current = client
        .describe_time_to_live()
        .table_name(TABLE_NAME)
        .send()
        .await
        .context("failed to describe TTL")?;

    let status = current
        .time_to_live_description()
        .and_then(|d| d.time_to_live_status());

    if matches!(
        status,
        Some(TimeToLiveStatus::Enabled | TimeToLiveStatus::Enabling)
    ) {
        return Ok(());
    }

    client
        .update_time_to_live()
        .table_name(TABLE_NAME)
        .time_to_live_specification(
            TimeToLiveSpecification::builder()
                .enabled(true)
                .attribute_name(attr::EXPIRES_AT)
                .build()?,
        )
        .send()
        .await
        .context("failed to enable TTL")?;

    println!("TTL enabled on {}", attr::EXPIRES_AT);
    Ok(())
}

/// Deletes the table if it exists and waits until it's gone.
async fn delete_table(client: &Client) -> Result<()> {
    match client.delete_table().table_name(TABLE_NAME).send().await {
        Ok(_) => {}
        Err(err) => {
            let err = err.into_service_error();
            if err.is_resource_not_found_exception() {
                return Ok(());
            }
            return Err(err).context("failed to delete table");
        }
    }

    client
        .wait_until_table_not_exists()
        .table_name(TABLE_NAME)
        .wait(WAIT_TIMEOUT)
        .await
        .context("timed out waiting for table deletion")?;

    println!("table {TABLE_NAME} deleted");
    Ok(())
}

fn string_attr(name: &str) -> Result<AttributeDefinition> {
    Ok(AttributeDefinition::builder()
        .attribute_name(name)
        .attribute_type(ScalarAttributeType::S)
        .build()?)
}

fn key(name: &str, key_type: KeyType) -> Result<KeySchemaElement> {
    Ok(KeySchemaElement::builder()
        .attribute_name(name)
        .key_type(key_type)
        .build()?)
}
