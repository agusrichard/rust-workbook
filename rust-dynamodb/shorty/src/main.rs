mod db;
// Used by the commands implemented from step 4 onward.
#[allow(dead_code)]
mod error;
#[allow(dead_code)]
mod model;
mod table;

use anyhow::Result;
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
    Create,
    /// Resolve a short code to its URL and count the click
    Resolve,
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
        Command::Create => todo_step("create", 4),
        Command::Resolve => todo_step("resolve", 5),
        Command::Stats => todo_step("stats", 6),
        Command::List => todo_step("list", 7),
        Command::Delete => todo_step("delete", 8),
    }

    Ok(())
}

fn todo_step(name: &str, step: u8) {
    println!("`{name}` is not implemented yet (see PLAN.md step {step})");
}
