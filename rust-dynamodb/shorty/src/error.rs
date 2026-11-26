use thiserror::Error;

/// Domain errors the CLI can report to the user.
#[derive(Debug, Error)]
pub enum AppError {
    #[error("code '{0}' is already taken")]
    CodeTaken(String),

    #[error("link '{0}' not found")]
    NotFound(String),

    #[error("link '{0}' has expired")]
    Expired(String),

    #[error("link '{0}' belongs to someone else")]
    Forbidden(String),

    /// An item read from DynamoDB doesn't have the shape we expect.
    #[error("malformed item: {0}")]
    MalformedItem(String),

    /// Any other DynamoDB/SDK failure. Every operation's `SdkError` converts
    /// into `aws_sdk_dynamodb::Error`, so `.map_err(aws_sdk_dynamodb::Error::from)?`
    /// gets you here.
    #[error("DynamoDB error: {0}")]
    Dynamo(#[from] aws_sdk_dynamodb::Error),
}
