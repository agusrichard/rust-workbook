# shorty

A URL shortener CLI in Rust, backed by a single DynamoDB table running on DynamoDB Local.
No AWS account needed.

## Setup

You need Docker (running) and Rust (tested with 1.92).

```sh
cd rust-dynamodb/shorty
docker compose up -d      # DynamoDB Local on localhost:8000
cargo run -- init         # create the table, GSI1 and TTL
cargo run -- create https://www.rust-lang.org --owner alice --code rust
cargo run -- resolve rust # prints https://www.rust-lang.org
```

DynamoDB Local runs with `-inMemory`, so **all data is lost when the container stops**.
Run `cargo run -- init` again afterwards. Stop it with `docker compose down`.

To use another endpoint, set `DYNAMODB_ENDPOINT`. Credentials are hard-coded dummies, so
your real AWS credentials are never read.

## Commands

Prefix each with `cargo run --`.

| Command | What it does |
|---|---|
| `init [--reset]` | Create the table (safe to repeat). `--reset` deletes all data first |
| `create <url> --owner <name> [--code <code>] [--ttl 30s\|15m\|12h\|7d]` | Create a link |
| `resolve <code> [--consistent]` | Print the URL and count a click |
| `stats <code> [--from YYYY-MM-DD] [--to YYYY-MM-DD]` | Daily clicks (UTC days) |
| `list --owner <name> [--limit 1-100] [--cursor <token>]` | Links by owner, newest first |
| `delete <code> --owner <name>` | Delete a link and its stats |

Add `--show-capacity` to any item command to print consumed capacity (to stderr).

```sh
cargo run -- create https://docs.rs --owner alice --ttl 7d
cargo run -- stats rust --from 2026-11-01 --to 2026-11-30
cargo run -- list --owner alice --limit 3
cargo run -- resolve rust --consistent --show-capacity
cargo run -- delete rust --owner alice
```

### Exit codes

| Code | Meaning |
|---|---|
| 0 | Success |
| 1 | DynamoDB or unexpected error |
| 2 | Bad arguments |
| 3 | Link not found |
| 4 | Link expired |
| 5 | Code already taken |
| 6 | Not the owner |

## Table design

One table, `shorty`, on-demand billing.

| Entity | `PK` | `SK` | Attributes |
|---|---|---|---|
| Link | `LINK#<code>` | `META` | `url`, `owner`, `created_at`, `clicks`, `expires_at`, `GSI1PK`, `GSI1SK` |
| Daily clicks | `LINK#<code>` | `DAY#<YYYY-MM-DD>` | `count`, `expires_at` |

- **GSI1:** `GSI1PK = USER#<owner>`, `GSI1SK = created_at`, projects `url` (plus the keys).
  `DAY#` items have no `GSI1PK`, so they are not in the index.
- **TTL:** `expires_at`, in epoch seconds. Only set on links created with `--ttl`.

## Access patterns

| # | Pattern | Operation |
|---|---|---|
| 1 | Create a link, fail if the code exists | `PutItem` with `attribute_not_exists(PK)` |
| 2 | Resolve and count a click | `GetItem`, then two `UpdateItem ... ADD` |
| 3 | Total and daily clicks | `Query PK`, or `GetItem` + `Query ... SK BETWEEN` for a range |
| 4 | Links by owner, newest first, paginated | `Query` GSI1, `ScanIndexForward = false` |
| 5 | Delete, owner only | Conditional `DeleteItem`, `Query begins_with(SK, "DAY#")`, `BatchWriteItem` |

## Design notes

**Why `ADD` for counters.** DynamoDB applies the increment on the server, so concurrent
clicks are all counted. Reading the value, adding 1 in the client and writing it back loses
updates when two clients read the same number.

**Why `BETWEEN` works on dates.** String sort keys are ordered byte by byte. `DAY#YYYY-MM-DD`
is fixed width and zero padded, so that order is the same as date order.

**Why `list` can lag.** A GSI is updated asynchronously after the table write, and GSI reads
are always eventually consistent. A link may be missing from `list` right after `create`,
even though `resolve --consistent` already finds it. DynamoDB Local doesn't show this lag.

**Capacity** (DynamoDB Local reports the following for small items):

| Request | Consumed | Why |
|---|---|---|
| `GetItem`, eventual | 0.5 RCU | Half price for up to 4 KB |
| `GetItem`, `--consistent` | 1.0 RCU | 1 RCU per 4 KB |
| `create` | 2 WCU | 1 for the table + 1 for GSI1 (1 WCU per 1 KB each) |
| `create` with a 1.5 KB URL | 4 WCU | 2 KB rounded up, in both table and GSI1 |
| `resolve` writes | 2 WCU | Two updates; neither changes a projected GSI1 attribute |

## Limitations

- The two click updates are not a transaction. If the second fails, the total is one ahead
  of the daily sum.
- `delete` is several requests. If it stops halfway, run it again: it removes leftover
  `DAY#` items (and still reports "not found").
- An expired link shows "expired" until TTL removes it, then "not found". Until then it
  also still appears in `list`, and its code can't be reused.
- When a page of `list` is exactly full, the next page may be empty ("no more links").

## Tests

```sh
cargo test                          # unit tests, no database needed
cargo test -- --include-ignored     # also integration tests (run `init` first)
cargo clippy --all-targets -- -D warnings
```

Integration tests write to the `shorty` table and leave some test links behind.

## Inspecting the table

```sh
export AWS_ACCESS_KEY_ID=local AWS_SECRET_ACCESS_KEY=local AWS_DEFAULT_REGION=us-east-1
aws dynamodb scan --table-name shorty --endpoint-url http://localhost:8000
```
