# Spark Rush

A tiny multiplayer click game over one WebSocket. Everyone who opens the page picks a name and
joins the same 600×600 board, where they can see each other's cursors move live. A glowing spark
appears at a random spot, and the first player to click it scores a point. The first player to
**10 points** wins the round. After a 3-second break, scores reset and a new round starts.

The server is the referee: browsers only report what the player did ("I clicked here"), and the
server decides what happened ("that was a hit, ana scores") and tells everyone.

Also in the game:

- **The spark shrinks** from a radius of 30 to 10 over 5 seconds. The server works out the radius
  from its own clock when a click arrives, and the page animates it.
- **Bonus sparks:** now and then a small blue spark worth **3 points** appears for 2 seconds.
- **At most 8 players.** A 9th is turned away.
- **The page reconnects by itself** if the connection drops (after 1 s, 2 s, 4 s, 8 s, then every
  10 s), and joins again with the same name, as a new player.

## Running it

You need Rust 1.88 or newer.

```bash
cargo run
```

It prints `listening on http://127.0.0.1:3000`. Open <http://127.0.0.1:3000> in two windows, join
with a different name in each, and play.

### Test mode: `SPARK_TEST=1`

```bash
SPARK_TEST=1 cargo run
```

Every spark appears at the centre of the board (`x = 300, y = 300`), and there are no bonus sparks,
so the `websocat` commands below give the same result every time. Without the variable, positions
are random.

### Checks

```bash
cargo test                      # the game rules
cargo clippy -- -D warnings
```

## Trying the protocol with `websocat`

Install it with `brew install websocat`. Each line you type is sent as one text message.

Join, in test mode (`SPARK_TEST=1 cargo run`):

```console
$ websocat ws://127.0.0.1:3000/ws
{"type":"join","name":"ana"}
{"type":"welcome","id":1,"color":"#e4572e"}
{"type":"spark","id":1,"x":300,"y":300,"r":30.0,"r_min":10.0,"shrink_ms":5000}
{"type":"players","players":[{"id":1,"name":"ana","color":"#e4572e","score":0}]}
```

(`r` and `shrink_ms` will be a bit lower: the spark started shrinking when the server started.)

Then try:

| Send | You get |
|---|---|
| `{"type":"click","x":300,"y":300,"spark":1}` | `players` with your score at 1, then `spark` with id 2 |
| `{"type":"click","x":300,"y":300,"spark":999}` | nothing: a click on an old or unknown spark is a miss |
| `{"type":"move","x":312,"y":140}` | `cursor` with your id |
| `hello` | `{"type":"error",...}`, and the connection stays open |
| `{"type":"dance"}` | an `error` |
| `{"type":"join","name":"ana"}` a second time | `{"type":"error","message":"already joined"}` |
| a line of 5,000 characters | the connection is closed; everyone else keeps playing |

Before joining, anything but a valid `join` gets an `error` (`join first`, or
`name must be 1-16 characters`).

**Race test:** two players click spark 1 at the same moment. Exactly one of them scores:

```bash
for name in ana budi; do
  (printf '{"type":"join","name":"%s"}\n{"type":"click","x":300,"y":300,"spark":1}\n' "$name"; sleep 1) \
    | websocat ws://127.0.0.1:3000/ws &
done; wait
```

**Full game:** with 8 players connected, a 9th `join` gets `{"type":"error","message":"game is full"}`,
then a Close frame with code `1008`. `websocat -v` shows the close code.

**Heartbeat:** the server pings every player every 20 seconds, and removes a player it hasn't
heard anything from (not even a Pong) for 45 seconds. Join in one terminal and watch from another,
then freeze the first `websocat` so it stops answering:

```bash
kill -STOP <pid of the first websocat>
```

Within about a minute, the other terminal receives `players` without the frozen player.
`kill -CONT <pid>` lets it run again.

## Protocol

The page loads with a normal `GET /`. Everything else travels over one WebSocket at `GET /ws`.
Every message is one **text** frame holding one JSON object with a `type` field. Coordinates are
board pixels, from `0` (top-left) to `600` (bottom-right), and may be fractional.

### Browser → server

| Message | When | Example |
|---|---|---|
| `join` | Must be the first message on a connection, sent once | `{"type":"join","name":"ana"}` |
| `move` | The player's cursor moved on the board | `{"type":"move","x":312,"y":140}` |
| `click` | The player clicked on the board. `spark` is the id of the spark (or bonus spark) they were aiming at. | `{"type":"click","x":318,"y":146,"spark":7}` |

### Server → browser

| Message | Sent to | When | Example |
|---|---|---|---|
| `welcome` | **Only** the new player | Right after a valid `join` | `{"type":"welcome","id":3,"color":"#e4572e"}` |
| `spark` | Everyone (and a new player on join) | A new spark appears | `{"type":"spark","id":7,"x":320,"y":150,"r":30.0,"r_min":10.0,"shrink_ms":5000}` |
| `bonus` | Everyone (and a new player on join) | A bonus spark appears | `{"type":"bonus","id":8,"x":90,"y":410,"r":10.0,"points":3,"ttl_ms":2000}` |
| `bonus_gone` | Everyone | A bonus spark was taken or timed out | `{"type":"bonus_gone","id":8}` |
| `players` | Everyone | Someone joins or leaves, a score changes, or a round starts | `{"type":"players","players":[{"id":3,"name":"ana","color":"#e4572e","score":4}]}` |
| `cursor` | Everyone, **including the sender** | A player moved | `{"type":"cursor","id":3,"x":312.0,"y":140.0}` |
| `round_over` | Everyone | Someone reached 10 points | `{"type":"round_over","winner":{"id":3,"name":"ana"},"next_round_in_ms":3000}` |
| `error` | **Only** the player who caused it | A message was invalid, or the game is full | `{"type":"error","message":"join first"}` |

- `players` always holds the **full list**, sorted by score (highest first), then by id.
- `spark.r` is the radius when the message was sent. It shrinks in a straight line to `r_min` over
  the next `shrink_ms` milliseconds, then stays there.
- `bonus.ttl_ms` is how long the bonus spark has left.
- Sparks and bonus sparks share one id sequence, starting at 1.

### Joining

A new connection receives nothing until it sends a valid `join`. Then it receives, in order:
`welcome`, the current `spark` (none during a break), the current `bonus` if there is one, and the
`players` list that includes the new player. After that it receives every broadcast.

### Scoring

A click scores when its `spark` field names the current spark (or bonus spark) and the click is
within its radius, as the server measures it when the click arrives. A spark is worth 1 point, a
bonus spark 3. A hit broadcasts `players`, then a new `spark` (or `bonus_gone`). Reaching 10
points broadcasts `round_over` and removes the sparks. After 3 seconds every score goes back to 0,
`players` is broadcast, and a new `spark`. A click that misses gets no reply.

### Limits

- Names are trimmed and must be 1–16 characters. HTML in a name is shown as written.
- A message over **4 KiB** closes that connection.
- `move` messages less than 40 ms after that player's previous accepted one are ignored.
- Invalid messages (bad JSON, an unknown `type`, a missing field, a coordinate off the board or out
  of range) get an `error` to that player only. The connection stays open and the game is unchanged.

## Code layout

| File | What's in it |
|---|---|
| `src/protocol.rs` | The JSON messages, as serde-tagged enums |
| `src/game.rs` | The game rules, with no networking, and their unit tests |
| `src/main.rs` | The Axum server: shared state, the WebSocket connection lifecycle, the game clock and the break between rounds |
| `templates/index.html` | The whole page: HTML, CSS and JavaScript, no build step |

All game state lives in memory and resets when the server restarts.
