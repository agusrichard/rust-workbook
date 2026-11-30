use aws_sdk_dynamodb::error::ProvideErrorMetadata;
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

    /// Bad input that clap can't check on its own.
    #[error("{0}")]
    InvalidInput(String),

    /// An operation that only partly finished; safe to run again.
    #[error("{0}")]
    Incomplete(String),

    /// An item read from DynamoDB doesn't have the shape we expect.
    #[error("malformed item: {0}")]
    MalformedItem(String),

    /// Any other DynamoDB/SDK failure, built with [`AppError::dynamo`]. Boxed
    /// because the SDK error is large and would bloat every `Result`.
    #[error("DynamoDB error: {0}")]
    Dynamo(#[source] Box<aws_sdk_dynamodb::Error>),
}

impl AppError {
    /// Accepts any operation's `SdkError`.
    pub fn dynamo(err: impl Into<aws_sdk_dynamodb::Error>) -> Self {
        Self::Dynamo(Box::new(err.into()))
    }

    /// Process exit code. Clap already uses 2 for usage errors.
    pub fn exit_code(&self) -> u8 {
        match self {
            AppError::Incomplete(_) | AppError::MalformedItem(_) | AppError::Dynamo(_) => 1,
            AppError::InvalidInput(_) => 2,
            AppError::NotFound(_) => 3,
            AppError::Expired(_) => 4,
            AppError::CodeTaken(_) => 5,
            AppError::Forbidden(_) => 6,
        }
    }

    /// Message for the terminal, with a hint for the common setup mistakes.
    pub fn user_message(&self) -> String {
        match self {
            AppError::Dynamo(err) => match err.code() {
                Some("ResourceNotFoundException") => {
                    "table not found; run `shorty init` first".to_string()
                }
                Some(_) => self.to_string(),
                // No error code: the request never got a DynamoDB response.
                None => format!(
                    "could not reach DynamoDB (is it running? try `docker compose up -d`)\n  cause: {}",
                    cause_chain(err.as_ref())
                ),
            },
            _ => self.to_string(),
        }
    }
}

/// `outer: inner: innermost`, without the SDK's debug dump.
fn cause_chain(err: &dyn std::error::Error) -> String {
    std::iter::successors(Some(err), |e| e.source())
        .map(|e| e.to_string())
        .collect::<Vec<_>>()
        .join(": ")
}
