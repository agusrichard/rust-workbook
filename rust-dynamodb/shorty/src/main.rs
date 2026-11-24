mod db;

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
    Init,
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
    /// Check connectivity to DynamoDB by listing tables (temporary)
    #[command(hide = true)]
    Ping,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Command::Init => todo_step("init", 2),
        Command::Create => todo_step("create", 4),
        Command::Resolve => todo_step("resolve", 5),
        Command::Stats => todo_step("stats", 6),
        Command::List => todo_step("list", 7),
        Command::Delete => todo_step("delete", 8),
        Command::Ping => ping().await?,
    }

    Ok(())
}

fn todo_step(name: &str, step: u8) {
    println!("`{name}` is not implemented yet (see PLAN.md step {step})");
}

async fn ping() -> Result<()> {
    let client = db::client().await;
    let tables = client.list_tables().send().await?;
    println!("connected, tables: {:?}", tables.table_names());
    Ok(())
}
