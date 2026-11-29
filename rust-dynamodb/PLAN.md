# shorty: URL Shortener on DynamoDB (One-Day Plan)

## Main Idea

Build `shorty`, a Rust CLI URL shortener backed by a single DynamoDB table running on
**DynamoDB Local** (Docker). No AWS account and no cost.

The project is small, but it covers the core DynamoDB concepts:

- **Composite keys**: partition key + sort key in one table
- **Single-table design**: links and daily click stats live in the same table
- **Conditional writes**: no duplicate short codes, owner-only delete
- **Atomic counters**: `UpdateItem` with `ADD`
- **Query**: sort-key ranges (`BETWEEN`, `begins_with`)
- **Global Secondary Index (GSI)**: "list my links" access pattern with pagination
- **TTL**: links that expire
- **Capacity**: `ReturnConsumedCapacity` to check the capacity math against real numbers

### Stack

| Crate | Purpose |
|---|---|
| `aws-config`, `aws-sdk-dynamodb` | DynamoDB client |
| `tokio` | async runtime |
| `clap` (derive) | CLI parsing |
| `chrono` | timestamps, day buckets, TTL epoch |
| `nanoid` | short code generation |
| `thiserror` / `anyhow` | error handling |
| `serde`, `serde_dynamo` (optional) | item to struct mapping |

### Access Patterns

1. Create a short link (fail if the code exists)
2. Resolve a code to a URL and count the click
3. Get a link's total clicks plus its daily clicks for a date range
4. List all links owned by a user, newest first, paginated
5. Delete a link (owner only)

### Table Design (`shorty`)

| Entity | `PK` | `SK` | Attributes |
|---|---|---|---|
| Link | `LINK#<code>` | `META` | `url`, `owner`, `created_at`, `clicks`, `expires_at`, `GSI1PK`, `GSI1SK` |
| Daily clicks | `LINK#<code>` | `DAY#<YYYY-MM-DD>` | `count` |

**GSI1:** `GSI1PK = USER#<owner>`, `GSI1SK = <created_at ISO-8601>`, projection `INCLUDE [url]` (table keys `PK`/`SK` are always projected automatically)

**TTL attribute:** `expires_at` (epoch seconds)

---

## Step-by-Step Checklist

Each step builds on the previous one. Don't move on until every achievement point in the
current step is checked.

### Step 1: Environment & Project Setup (~45 min)

- [x] Add `docker-compose.yml` running `amazon/dynamodb-local` on port `8000`
- [x] Add dependencies to `Cargo.toml`
- [x] Create a `db.rs` module with a `client()` function that builds an `aws_sdk_dynamodb::Client`
      pointed at `http://localhost:8000` (region `us-east-1`, dummy credentials)
- [x] Set up a `clap` skeleton with empty subcommands: `init`, `create`, `resolve`, `stats`, `list`, `delete`

**Achievement points**

- [x] `docker compose up -d` starts DynamoDB Local and `docker ps` shows it running
- [x] `cargo build` succeeds with no warnings
- [x] `cargo run -- --help` lists all six subcommands
- [x] A temporary `ListTables` call from Rust prints an empty list (proves connectivity)

---

### Step 2: Create the Table (`shorty init`) (~45 min)

- [x] Implement `init`: `CreateTable` with `PK` (S, HASH) + `SK` (S, RANGE)
- [x] Add `GSI1` with `GSI1PK` (HASH) + `GSI1SK` (RANGE), projection `INCLUDE`
- [x] Use `PAY_PER_REQUEST` billing mode
- [x] Wait until the table is `ACTIVE`, then call `UpdateTimeToLive` on `expires_at`
- [x] Make `init` idempotent: handle `ResourceInUseException` gracefully
- [x] Add a `--reset` flag that deletes and recreates the table

**Achievement points**

- [x] `cargo run -- init` prints "table shorty created"
- [x] Running `init` a second time prints "table already exists" and does not panic
- [x] `aws dynamodb describe-table --table-name shorty --endpoint-url http://localhost:8000`
      shows both key schemas and `GSI1`
- [x] `aws dynamodb describe-time-to-live ...` shows TTL `ENABLED` on `expires_at`

---

### Step 3: Domain Model & Key Helpers (~30 min)

- [x] Create a `model.rs` with a `Link` struct (`code`, `url`, `owner`, `created_at`, `clicks`, `expires_at: Option<i64>`)
- [x] Add key helper functions: `link_pk(code)`, `META_SK`, `day_sk(date)`, `user_gsi_pk(owner)`
- [x] Implement `Link -> HashMap<String, AttributeValue>` and the reverse (by hand or with `serde_dynamo`)
- [x] Define an `AppError` enum with `thiserror` (`CodeTaken`, `NotFound`, `Expired`, `Forbidden`, `Dynamo(...)`)

**Achievement points**

- [x] Unit tests for the key helpers pass (`cargo test`), e.g. `day_sk(2026-11-21) == "DAY#2026-11-21"`
- [x] A unit test round-trips a `Link` through the item map and back unchanged
- [x] There are no raw `"LINK#"` string literals outside `model.rs`

---

### Step 4: Create Links with Conditional Writes (`shorty create`) (~1h)

- [x] `create <url> --owner <name> [--code <custom>] [--ttl <duration>]`
- [x] Generate a 7-char `nanoid` code when `--code` isn't given
- [x] `PutItem` with `ConditionExpression: attribute_not_exists(PK)`
- [x] Map `ConditionalCheckFailedException` to `AppError::CodeTaken`
- [x] On a collision with a generated code, retry up to 3 times with a new code
- [x] Set `expires_at = now + ttl` (epoch seconds) when `--ttl` is given (e.g. `7d`, `12h`)
- [x] Set `GSI1PK` / `GSI1SK` attributes so the item appears in the index

**Achievement points**

- [x] `create https://rust-lang.org --owner alice` prints a short code
- [x] `create https://x.com --owner bob --code rust` fails with a friendly "code 'rust' is already taken"
      when that code was already created
- [x] `aws dynamodb get-item` on `PK=LINK#<code>, SK=META` shows every attribute, including `GSI1PK`
- [x] A link created with `--ttl 1h` has an `expires_at` about 3600s in the future

---

### Step 5: Resolve & Atomic Counters (`shorty resolve`) (~1h)

- [x] `GetItem` for the `META` item; return `NotFound` if it's missing
- [x] Return `Expired` if `expires_at < now`. DynamoDB TTL deletion is lazy, so check it yourself
- [x] `UpdateItem` on `META`: `ADD clicks :one`
- [x] `UpdateItem` on `DAY#<today>`: `ADD #count :one`. It's an upsert, so the item is created on the first click
- [x] Use `ExpressionAttributeNames` for `count` (a reserved word)
- [x] Print the target URL

**Achievement points**

- [x] `resolve <code>` prints the original URL
- [x] Running `resolve` 5 times sets `clicks = 5` on `META` and `count = 5` on today's `DAY#` item
- [x] `resolve doesnotexist` prints "not found" with a non-zero exit code
- [x] An expired link (create with `--ttl 1s`, wait, resolve) prints "expired"
- [ ] You can explain why `ADD` is safe under concurrent clicks and read-then-write isn't

---

### Step 6: Stats with Sort-Key Range Queries (`shorty stats`) (~1h)

- [x] `stats <code> [--from YYYY-MM-DD] [--to YYYY-MM-DD]`
- [x] One `Query` with `PK = :pk` that returns `META` plus all `DAY#` items (item collection)
- [x] With a date range: a second query with `SK BETWEEN :from AND :to` (using `DAY#` prefixes)
- [x] Without a range: use `begins_with(SK, :day)` to get every day
      (built differently: `stats` uses the single `PK` query above; `begins_with` is used by `delete`)
- [x] Print a small table: date, count, then a total

**Achievement points**

- [x] Seed a few days of clicks (temporarily allow a `--date` override on `resolve`, or write directly),
      then check that `stats` shows one row per day
- [x] `--from` / `--to` correctly excludes days outside the range
- [x] The sum of the daily counts equals `META.clicks`
- [ ] You can explain why `BETWEEN` works on `DAY#YYYY-MM-DD` strings (lexicographic order)

---

### Step 7: List by Owner via GSI + Pagination (`shorty list`) (~1h)

- [x] `list --owner <name> [--limit N] [--cursor <token>]`
- [x] `Query` on `GSI1` with `GSI1PK = USER#<owner>` and `ScanIndexForward = false` (newest first)
- [x] Encode `LastEvaluatedKey` as a cursor string (e.g. base64 JSON) and print it
- [x] Decode `--cursor` back into `ExclusiveStartKey`

**Achievement points**

- [x] Create 7 links for `alice`, then `list --owner alice --limit 3` shows 3 links plus a cursor
- [x] Passing that cursor returns the next 3, and the final page returns 1 link and no cursor
- [x] Links appear newest first
- [x] `list --owner nobody` prints "no links" (not an error)
- [ ] You can explain why GSI reads are eventually consistent and what that means right after `create`

---

### Step 8: Owner-Only Delete (`shorty delete`) (~30 min)

- [x] `delete <code> --owner <name>`
- [x] `DeleteItem` on `META` with `ConditionExpression: #owner = :owner`
- [x] Map a condition failure to `Forbidden` (or `NotFound` if the item doesn't exist; use
      `ReturnValuesOnConditionCheckFailure = ALL_OLD` to tell the two apart)
- [x] Delete the link's `DAY#` items too (query keys, then `BatchWriteItem` in chunks of 25)

**Achievement points**

- [x] `delete <code> --owner bob` on alice's link prints "forbidden" and the link still resolves
- [x] `delete <code> --owner alice` succeeds, and then `resolve <code>` prints "not found"
- [x] `Query` on `PK = LINK#<code>` returns zero items (no orphaned `DAY#` rows)
- [x] The link no longer appears in `list --owner alice`

---

### Step 9: Capacity Insight & Polish (~45 min)

- [x] Add a global `--show-capacity` flag that sets `ReturnConsumedCapacity = TOTAL` and prints consumed RCU/WCU
      (built with `INDEXES`: the total plus the GSI1 share)
- [x] Add a `--consistent` flag on `resolve` to compare eventually consistent and strongly consistent `GetItem` costs
- [x] Clean up output and errors (`AppError` maps to readable messages and exit codes)
- [x] Write a `README.md` with setup steps, the table design, access patterns and example commands

**Achievement points**

- [x] `resolve --show-capacity` reports 0.5 RCU (eventual) vs 1.0 RCU (`--consistent`) for a small item
- [ ] `create --show-capacity` reports WCU, and you can explain the number using "1 WCU per 1 KB"
      (and note GSI write costs)
- [x] `cargo clippy -- -D warnings` passes
- [x] A fresh clone plus the README steps gets someone from zero to a working `resolve`

---

## Stretch Goals (if time remains)

- [ ] **HTTP redirect:** add an `axum` server with `GET /:code` returning `302 Location: <url>`
- [ ] **Transactions:** `TransactWriteItems` that creates the link *and* an `ALIAS#<custom>` reservation item atomically
- [ ] **Integration tests:** tests that create a uniquely named table per run against DynamoDB Local
- [ ] **Top links:** a sparse GSI on a `hot` attribute, set only when `clicks > 100`

## Definition of Done

- [ ] All 9 steps checked
- [x] Every access pattern listed above works end to end through the CLI
- [ ] You can draw the single-table design from memory and explain each key choice
