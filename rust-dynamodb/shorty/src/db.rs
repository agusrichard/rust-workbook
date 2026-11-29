use aws_config::BehaviorVersion;
use aws_sdk_dynamodb::Client;
use aws_sdk_dynamodb::config::{Credentials, Region};

use crate::capacity::Meter;

const DEFAULT_ENDPOINT: &str = "http://localhost:8000";

/// What item operations need: the client plus the capacity meter.
#[derive(Clone)]
pub struct Db {
    pub client: Client,
    pub meter: Meter,
}

impl Db {
    pub async fn connect(show_capacity: bool) -> Self {
        Self {
            client: client().await,
            meter: Meter::new(show_capacity),
        }
    }
}

/// Builds a DynamoDB client pointed at DynamoDB Local.
///
/// The endpoint can be overridden with the `DYNAMODB_ENDPOINT` env var.
/// DynamoDB Local accepts any credentials, so dummy static ones are used to
/// avoid picking up (or requiring) real AWS credentials.
pub async fn client() -> Client {
    let endpoint =
        std::env::var("DYNAMODB_ENDPOINT").unwrap_or_else(|_| DEFAULT_ENDPOINT.to_string());

    let config = aws_config::defaults(BehaviorVersion::latest())
        .region(Region::new("us-east-1"))
        .credentials_provider(Credentials::new(
            "local",
            "local",
            None,
            None,
            "shorty-local",
        ))
        .endpoint_url(endpoint)
        .load()
        .await;

    Client::new(&config)
}
