mod args;
mod db;
// Some variants/helpers are only used from step 6 onward.
#[allow(dead_code)]
mod error;
mod links;
#[allow(dead_code)]
mod model;
mod table;

use anyhow::Result;
use chrono::{DateTime, TimeDelta};
use clap::{Parser, Subcommand};

/// shorty: a URL shortener backed by DynamoDB
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create the DynamoDB table, GSI and TTL settings
    Init {
        /// Delete the table (and all data) first, then recreate it
        #[arg(long)]
        reset: bool,
    },
    /// Create a new short link
    Create {
        /// Target URL (http:// or https://)
        #[arg(value_parser = args::parse_url)]
        url: String,
        /// Who owns the link
        #[arg(long, value_parser = args::parse_owner)]
        owner: String,
        /// Custom short code instead of a generated one
        #[arg(long, value_parser = args::parse_code)]
        code: Option<String>,
        /// Expire the link after this long, e.g. 30s, 15m, 12h, 7d
        #[arg(long, value_parser = args::parse_ttl)]
        ttl: Option<TimeDelta>,
    },
    /// Resolve a short code to its URL and count the click
    Resolve {
        /// The short code to resolve
        code: String,
    },
    /// Show total and daily click stats for a link
    Stats,
    /// List links owned by a user
    List,
    /// Delete a link (owner only)
    Delete,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let client = db::client().await;

    match cli.command {
        Command::Init { reset } => table::init(&client, reset).await?,
        Command::Create {
            url,
            owner,
            code,
            ttl,
        } => create(&client, &url, &owner, code.as_deref(), ttl).await?,
        Command::Resolve { code } => {
            let link = links::resolve_link(&client, &code).await?;
            println!("{}", link.url);
        }
        Command::Stats => todo_step("stats", 6),
        Command::List => todo_step("list", 7),
        Command::Delete => todo_step("delete", 8),
    }

    Ok(())
}

fn todo_step(name: &str, step: u8) {
    println!("`{name}` is not implemented yet (see PLAN.md step {step})");
}

async fn create(
    client: &aws_sdk_dynamodb::Client,
    url: &str,
    owner: &str,
    code: Option<&str>,
    ttl: Option<TimeDelta>,
) -> Result<()> {
    let link = links::create_link(client, url, owner, code, ttl).await?;

    println!(
        "created {} -> {} (owner: {})",
        link.code, link.url, link.owner
    );
    if let Some(expires_at) = link
        .expires_at
        .and_then(|ts| DateTime::from_timestamp(ts, 0))
    {
        println!("expires at {}", model::format_timestamp(expires_at));
    }
    Ok(())
}
