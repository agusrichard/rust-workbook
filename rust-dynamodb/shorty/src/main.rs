mod args;
mod capacity;
mod db;
mod delete;
mod error;
mod links;
mod list;
mod model;
mod stats;
mod table;

use std::process::ExitCode;

use anyhow::Result;
use chrono::{DateTime, NaiveDate, TimeDelta};
use clap::{Parser, Subcommand};

use crate::db::Db;
use crate::error::AppError;

/// shorty: a URL shortener backed by DynamoDB
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Print the read/write capacity each request consumed
    #[arg(long, global = true)]
    show_capacity: bool,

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
        /// Use a strongly consistent read (costs twice as much)
        #[arg(long)]
        consistent: bool,
    },
    /// Show total and daily click stats for a link
    Stats {
        /// The short code
        code: String,
        /// First day to include, YYYY-MM-DD (UTC)
        #[arg(long)]
        from: Option<NaiveDate>,
        /// Last day to include, YYYY-MM-DD (UTC)
        #[arg(long)]
        to: Option<NaiveDate>,
    },
    /// List links owned by a user, newest first
    List {
        #[arg(long, value_parser = args::parse_owner)]
        owner: String,
        /// Links per page
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(i32).range(1..=100))]
        limit: i32,
        /// Cursor printed by the previous page
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Delete a link and its stats (owner only)
    Delete {
        /// The short code
        code: String,
        #[arg(long, value_parser = args::parse_owner)]
        owner: String,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let db = Db::connect(cli.show_capacity).await;

    let result = run(&db, cli.command).await;
    // Report even when the command failed: failed requests aren't free.
    db.meter.report();

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => match err.downcast_ref::<AppError>() {
            Some(app) => {
                eprintln!("error: {}", app.user_message());
                ExitCode::from(app.exit_code())
            }
            None => {
                eprintln!("error: {err:#}");
                ExitCode::FAILURE
            }
        },
    }
}

async fn run(db: &Db, command: Command) -> Result<()> {
    match command {
        Command::Init { reset } => table::init(&db.client, reset).await?,
        Command::Create {
            url,
            owner,
            code,
            ttl,
        } => create(db, &url, &owner, code.as_deref(), ttl).await?,
        Command::Resolve { code, consistent } => {
            let link = links::resolve_link(db, &code, consistent).await?;
            println!("{}", link.url);
        }
        Command::Stats { code, from, to } => show_stats(db, &code, from, to).await?,
        Command::List {
            owner,
            limit,
            cursor,
        } => show_list(db, &owner, limit, cursor.as_deref()).await?,
        Command::Delete { code, owner } => {
            let days = delete::delete_link(db, &code, &owner).await?;
            println!("deleted {code} ({days} day(s) of stats)");
        }
    }
    Ok(())
}

async fn create(
    db: &Db,
    url: &str,
    owner: &str,
    code: Option<&str>,
    ttl: Option<TimeDelta>,
) -> Result<()> {
    let link = links::create_link(db, url, owner, code, ttl).await?;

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

async fn show_stats(
    db: &Db,
    code: &str,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
) -> Result<()> {
    let stats = stats::link_stats(db, code, from, to).await?;
    let link = &stats.link;

    println!("{} -> {}", link.code, link.url);
    println!(
        "owner: {}, created: {}, all-time clicks: {}",
        link.owner,
        model::format_timestamp(link.created_at),
        link.clicks
    );
    println!();

    if stats.days.is_empty() {
        println!("no clicks in this period");
        return Ok(());
    }
    println!("{:<12} {:>6}", "date", "count");
    for day in &stats.days {
        println!("{:<12} {:>6}", day.date.to_string(), day.count);
    }
    println!("{:<12} {:>6}", "total", stats.days_total());
    Ok(())
}

async fn show_list(db: &Db, owner: &str, limit: i32, cursor: Option<&str>) -> Result<()> {
    let page = list::list_links(db, owner, limit, cursor).await?;

    if page.links.is_empty() {
        // A full last page still returns a cursor; following it finds nothing.
        let message = if cursor.is_some() {
            "no more links"
        } else {
            "no links"
        };
        println!("{message}");
    }
    for link in &page.links {
        println!("{:<12} {}  {}", link.code, link.created_at, link.url);
    }
    if let Some(next) = page.next_cursor {
        println!("\nnext page: --cursor {next}");
    }
    Ok(())
}
