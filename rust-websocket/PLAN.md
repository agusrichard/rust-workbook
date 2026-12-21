# spark-rush: A Tiny Multiplayer Click Game over WebSocket (One-Day Plan)

## Main Idea

Build `spark-rush`, a small multiplayer game in the browser. Everyone who opens the page picks a name
and joins the same 600×600 board, where they can see each other's cursors moving live. A glowing
**spark** appears at a random spot, and the first player to click it scores a point. The spark then jumps
somewhere new. The first player to **10 points** wins the round. After a 3-second break, scores reset
and a new round starts.

Unlike the SSE chatroom, everything after the page load travels over **one WebSocket**:

| Job | How |
|---|---|
| **Load the page** | Normal HTTP `GET /` |
| **Everything in the game**: joining, cursors, clicks, scores, rounds | One WebSocket at `/ws`, in both directions |

The server is the **referee**. Browsers only report what the player did ("I clicked here"). The server
decides what happened ("that was a hit, ana scores") and tells everyone.

What you'll practice:

- Upgrading an HTTP request to a WebSocket in Axum, and reading and writing messages on it
- A small JSON protocol with a `type` field, using serde-tagged enums
- Sending one message to everyone (broadcast) vs. to one player only
- Keeping shared game state on the server and making it the single source of truth
- Handling the connection lifecycle: join, play, leave, and cleaning up after a closed tab
- The browser's `WebSocket` client, and sending frequent small messages without flooding the server

Reading material: [websocket-guide.html](websocket-guide.html)

### Stack

- **Server:** Rust with `axum` 0.8 (feature `ws`), `tokio`, `futures`, `serde`, `serde_json`, `rand`
- **Storage:** none. All game state lives in memory and resets when the server restarts.
- **Client:** one `static/index.html` file with plain HTML, CSS and JavaScript (no framework, no build step, no canvas needed)

---

## Spec

This section is the contract. Every step below builds part of it.

### The board

- The board is **600×600**. Coordinates are in board pixels: `x` and `y` go from `0` (top-left) to `600`
  (bottom-right), and may be fractional.
- Every player uses the same coordinates, whatever their window size.

### Player

```json
{ "id": 3, "name": "ana", "color": "#e4572e", "score": 4 }
```

| Field | Meaning |
|---|---|
| `id` | Assigned by the server on join. Starts at `1` and goes up by 1 for each join. Never reused while the server runs. |
| `name` | The player's name, with leading and trailing spaces removed, 1–16 characters. Names don't have to be unique. |
| `color` | Assigned by the server, taking the next colour from a fixed list of 8 and starting over after the 8th |
| `score` | Points in the current round. Starts at `0`. |

### Spark

```json
{ "id": 7, "x": 320, "y": 150, "r": 18 }
```

| Field | Meaning |
|---|---|
| `id` | Starts at `1` and goes up by 1 for each new spark. Never reused while the server runs. |
| `x`, `y` | The centre, chosen at random so the whole spark is on the board (`r ≤ x ≤ 600 − r`, same for `y`) |
| `r` | The radius, always `18` |

There is **at most one spark** at a time. During the break between rounds there is none.

### Endpoints

| Method | Path | Response |
|---|---|---|
| `GET` | `/` | `200`, the page from `static/index.html` |
| `GET` | `/ws` | `101 Switching Protocols`, then the WebSocket protocol below |

### Messages: browser → server

Every message is one **text** frame holding one JSON object with a `type` field.

| Message | When | Example |
|---|---|---|
| `join` | Must be the first message on a connection, sent once | `{"type":"join","name":"ana"}` |
| `move` | The player's cursor moved on the board | `{"type":"move","x":312,"y":140}` |
| `click` | The player clicked on the board. `spark` is the id of the spark they were aiming at. | `{"type":"click","x":318,"y":146,"spark":7}` |

### Messages: server → browser

| Message | Sent to | When | Example |
|---|---|---|---|
| `welcome` | **Only** the new player | Right after a valid `join` | `{"type":"welcome","id":3,"color":"#e4572e"}` |
| `spark` | Everyone (and a new player on join) | A new spark appears | `{"type":"spark","id":7,"x":320,"y":150,"r":18}` |
| `players` | Everyone | Someone joins or leaves, a score changes, or a round starts | `{"type":"players","players":[{"id":3,"name":"ana","color":"#e4572e","score":4}]}` |
| `cursor` | Everyone, **including the sender** | A player moved | `{"type":"cursor","id":3,"x":312,"y":140}` |
| `round_over` | Everyone | Someone reached 10 points | `{"type":"round_over","winner":{"id":3,"name":"ana"},"next_round_in_ms":3000}` |
| `error` | **Only** the player who caused it | A message was invalid | `{"type":"error","message":"join first"}` |

- `players` always holds the **full list**, sorted by `score` (highest first), then by `id`. The page
  replaces its whole scoreboard with it.
- A cursor whose `id` is not in the latest `players` list is removed from the page. This is how a player
  who left disappears.

### Joining

1. A new connection is **not a player yet**. It receives nothing until it sends a valid `join`.
2. After a valid `join`, the new player receives, in this order:
   1. `welcome` with their id and colour
   2. `spark` with the current spark, if there is one (none during a break)
   3. `players`, the same message everyone else receives, which now includes them
3. After that, they receive every broadcast message, with nothing missed in between.
4. Other players' cursors appear on the new player's board the next time those players move.

### Scoring

A `click` scores a point when **all** of these are true:

1. There is a current spark, and the click's `spark` field equals its `id`
2. The distance from the click (`x`, `y`) to the spark's centre is at most `r`

When a click scores:

- The player's `score` goes up by 1, and `players` is broadcast
- If the score reaches **10**: `round_over` is broadcast and the spark is removed. After 3 seconds,
  every score resets to `0`, `players` is broadcast, and a new spark is broadcast.
- Otherwise, a new spark (new `id`, new position) is broadcast immediately.

A click that doesn't score does nothing and sends no reply. Missing is normal, not an error.

### Rules

1. **The server is the referee:** only the server changes scores, sparks and rounds. Browser messages are
   requests, never facts.
2. **One spark, one point:** each spark gives at most one point, even if several players click it at the same moment.
3. **Late clicks miss:** a click aimed at a spark that no longer exists (an old `spark` id) never scores.
4. **Everyone sees the same game:** at any moment, every player has received the same spark and the same scores.
   A new player gets the current state as soon as they join.
5. **Leaving cleans up:** when a connection closes for any reason (closed tab, reload, lost network, Ctrl-C in
   `websocat`), that player is removed, and the others receive an updated `players` within a second.
6. **Bad input never crashes:** invalid JSON, an unknown `type`, a missing field, a non-numeric or off-board coordinate,
   a second `join`, or any message other than `join` before joining gets an `error` to that player only. The connection
   stays open and the game is unchanged. A message larger than **4 KiB** closes that connection.
7. **Names are plain text:** HTML in a name is shown as written, never run.

---

## Steps

### Step 1: Project Setup (~20 min)

**Goal:** An Axum server that runs and serves a web page.

**Build**

- [x] A Cargo project named `spark-rush` in `rust-websocket/spark-rush/`
- [x] `axum` added with the `ws` feature: `axum = { version = "0.8", features = ["ws"] }`
- [x] The server listens on `127.0.0.1:3000` and prints `listening on http://127.0.0.1:3000` at startup
- [x] `GET /` returns `static/index.html`, which for now only contains a `<h1>Spark Rush</h1>` heading

**Done when**

- [x] `cargo run` prints the listening line
- [x] `curl localhost:3000` returns HTML that contains `Spark Rush`
- [x] `cargo build` shows no warnings

---

### Step 2: First WebSocket: Echo (~30 min)

**Goal:** See a WebSocket working end to end before adding any game logic. This step is temporary; Step 3 replaces the echo.

**Build**

- [x] `GET /ws` upgrades to a WebSocket and sends back every text message it receives, as `echo: <text>`
- [x] The connection ends cleanly when the client sends Close or disconnects
- [x] `websocat` is installed (`brew install websocat`)

**Done when**

- [x] `websocat ws://127.0.0.1:3000/ws`, then typing `hello`, prints `echo: hello`
- [x] `curl -i localhost:3000/ws` (a plain request with no upgrade headers) gets an error response, not a hang or a crash
- [x] In the browser console on `localhost:3000`:
  ```js
  const ws = new WebSocket("ws://localhost:3000/ws");
  ws.onmessage = (e) => console.log(e.data);
  ws.onopen = () => ws.send("hi");
  ```
  prints `echo: hi`
- [x] DevTools → Network → the `ws` request shows the `101` status and, in the **Messages** tab, both frames
- [x] Ctrl-C in `websocat` doesn't print an error or stop the server

---

### Step 3: Joining, Players and Leaving (~1h)

**Goal:** The protocol exists: players can join, everyone sees the player list, leaving cleans up, and bad input is handled.

**Build**

- [ ] `ClientMsg` and `ServerMsg` enums with `#[serde(tag = "type", rename_all = "snake_case")]` that match the Spec tables
- [ ] Shared state in `Arc<Mutex<...>>` holding the players and the next player id, plus a `broadcast` channel for messages to everyone
- [ ] The joining flow from the Spec: nothing is sent before `join`; then `welcome`, then `players` (no spark yet; it comes in Step 5)
- [ ] Names are trimmed and must be 1–16 **characters** after trimming, counting characters, not bytes
- [ ] Colours rotate through a fixed list of 8
- [ ] Each socket is split into a reader task and a writer task, and `tokio::select!` stops both when either ends
- [ ] When a connection ends, its player is removed and `players` is broadcast (Rule 5)
- [ ] Every case in Rule 6 sends an `error` to that player only and keeps the connection open
- [ ] `max_message_size` is set to 4 KiB

**Done when**

- [ ] In `websocat`, `{"type":"join","name":"ana"}` returns:
  ```
  {"type":"welcome","id":1,"color":"#..."}
  {"type":"players","players":[{"id":1,"name":"ana","color":"#...","score":0}]}
  ```
- [ ] A second `websocat` joining as `budi` gets `"id":2`, and **both** terminals receive the new `players` list with two players
- [ ] Ctrl-C in budi's terminal makes ana's terminal receive `players` with only ana
- [ ] Each of these gets an `error` and the connection stays open:
  - `hello` (not JSON)
  - `{"type":"dance"}` (unknown type)
  - `{"type":"move","x":1,"y":1}` sent before joining
  - `{"type":"join","name":"   "}` (empty name) and a 17-character name
  - a second `join` after joining
- [ ] Sending a 5,000-character line closes that connection, and other connections keep working

---

### Step 4: Shared Cursors (~1.5h)

**Goal:** A page where you join with a name and see everyone else's cursor move live.

**Build**

- [ ] **Join form:** a name input and a Join button (not a browser `prompt()`). The name is remembered across reloads.
      Server errors from joining are shown next to the form.
- [ ] **Board:** a 600×600 box with a visible border. Cursor positions are measured relative to the board's top-left corner.
- [ ] **Sending moves:** while the mouse is over the board, the page sends `move` at most once every 50 ms (about 20
      per second), and only when the position changed. Nothing is sent while the mouse is outside the board.
- [ ] **Server:** a valid `move` broadcasts `cursor` with that player's id
- [ ] **Drawing cursors:** each other player is a small dot in their colour, with their name next to it. The page doesn't
      draw a dot for the player's own `id`, because the real mouse pointer is already there.
- [ ] Dots are positioned with absolutely positioned `<div>`s, and names are set with `textContent` (Rule 7)
- [ ] Dots of players not in the latest `players` list are removed
- [ ] **Connection indicator:** "● Connected" (green) while the socket is open, and "● Disconnected, reload to rejoin" (grey) after it closes

**Done when**

- [ ] Two windows side by side, joined as different names: moving the mouse in one moves a dot in the other, smoothly and with no visible lag
- [ ] Closing one window removes its dot from the other within a second
- [ ] DevTools → Network → `ws` → Messages shows at most about 20 `move` frames per second, and none while the mouse is outside the board
- [ ] Joining with the name `<b>hi</b>` shows those exact characters next to the dot, not bold text
- [ ] Stopping the server turns the indicator grey

---

### Step 5: The Spark (~45 min)

**Goal:** The server owns a spark, and every player sees it in the same place.

**Build**

- [ ] The server's state holds the current spark (or none) and the next spark id
- [ ] A spark is created when the server starts, at a random position inside the board (Spec ranges) with `r = 18`
- [ ] A new player receives the current `spark` between `welcome` and `players` (Spec joining order)
- [ ] **Test switch:** when the server starts with the env var `SPARK_TEST=1`, every spark appears at `x = 300, y = 300`.
      Without the variable, positions are random.
- [ ] The page draws the spark as a glowing circle of radius `r` at its position, and moves it when a new `spark` arrives

**Done when**

- [ ] Joining in `websocat` prints `welcome`, then `spark` (with `"id":1`), then `players`
- [ ] Two browser windows show the spark in exactly the same spot
- [ ] Restarting the server places spark 1 somewhere else (random), but always at `300, 300` with `SPARK_TEST=1`

---

### Step 6: Clicks and Scoring (~1.5h)

**Goal:** Clicking the spark scores, and the server enforces Rules 1–3.

**Build**

- [ ] The page sends `click` with the board position and the id of the spark it is showing
- [ ] The server checks the Scoring rules from the Spec. A hit adds 1 to the score, broadcasts `players`, and broadcasts a new spark.
- [ ] The check and the update happen **while holding the state lock**, so two clicks on the same spark can't both score (Rule 2)
- [ ] A click with an old spark id, or outside the radius, does nothing and sends no reply (Rule 3)
- [ ] **Scoreboard:** a list next to the board with each player's colour, name and score, in the order of the `players`
      message. The current player's row is highlighted.

**Done when**

- [ ] Clicking the spark in one window moves it in both windows and adds a point to the right player in both scoreboards
- [ ] Clicking next to the spark, but outside it, changes nothing
- [ ] **Race test:** with `SPARK_TEST=1 cargo run`, two clients click spark 1 at the same moment:
  ```bash
  for name in ana budi; do
    (printf '{"type":"join","name":"%s"}\n{"type":"click","x":300,"y":300,"spark":1}\n' "$name"; sleep 1) \
      | websocat ws://127.0.0.1:3000/ws &
  done; wait
  ```
  Exactly **one** player ends with `"score":1` and the other with `"score":0`. Run it 10 times (restarting the server
  each time): it never gives both a point.
- [ ] In `websocat`, `{"type":"click","x":300,"y":300,"spark":999}` gets no reply and changes no score

---

### Step 7: Rounds (~45 min)

**Goal:** Games have an end, a winner and a restart.

**Build**

- [ ] When a score reaches 10, the server broadcasts `round_over`, removes the spark, and starts a 3-second break
- [ ] During the break, every click misses
- [ ] After the break, all scores reset to 0, `players` is broadcast, then a new `spark` is broadcast
- [ ] The break runs in its own task (e.g. `tokio::spawn` with `tokio::time::sleep`), so the server keeps handling
      moves and joins during it
- [ ] A player who joins during the break gets `welcome` and `players` but no `spark`, then gets the new spark when the round starts
- [ ] The page shows "ana wins!" over the board during the break, then hides it when the new spark arrives

**Done when**

- [ ] Playing to 10 in one window shows the winner banner in both windows, and both scoreboards reset after about 3 seconds
- [ ] Cursors keep moving in the other window during the break
- [ ] A third window opened during the break shows no spark until the new round, then plays normally
- [ ] The winner closing their tab during the break doesn't stop the next round from starting

---

### Step 8: Polish (~30 min)

**Goal:** The project is clean and someone else can run it.

**Build**

- [ ] `cargo clippy -- -D warnings` passes
- [ ] No message (bad JSON, huge frame, odd numbers like `1e309` or `-0`) can crash the server or affect other players
- [ ] `spark-rush/README.md` covers how to run it, the message tables from the Spec, the `SPARK_TEST` switch,
      and the `websocat` commands from this plan

**Done when**

- [ ] A fresh clone, then `cargo run`, then opening `localhost:3000` in two windows gives a playable game with no other steps
- [ ] Every command in the README works as written

---

## Stretch Goals (if time remains)

- [ ] **Shrinking spark:** each spark starts with `r = 30` and shrinks to `r = 10` over 5 seconds. The server
      computes the radius from its own clock when a click arrives; the page animates the shrink. Think about why
      the server, not the browser, must decide the radius.
- [ ] **Bonus spark:** sometimes a second, smaller spark appears that is worth 3 points and disappears after 2 seconds
- [ ] **Heartbeat:** the server sends a Ping every 20 seconds and removes players who haven't sent anything in 45 seconds.
      Test it by freezing a `websocat` process with `kill -STOP <pid>` (it stops answering) and watching the player disappear.
- [ ] **Full game:** at most 8 players. A 9th `join` gets `{"type":"error","message":"game is full"}`, followed by a Close
      frame with code `1008`. The page shows the message.
- [ ] **Auto-rejoin:** when the connection drops, the page reconnects with backoff (1 s, 2 s, 4 s, up to 10 s) and joins
      again with the same name, as a new player
- [ ] **Server-side move limit:** the server ignores `move` messages that arrive less than 40 ms after that player's previous one,
      so a modified page can't flood everyone else

## Definition of Done

- [ ] All 8 steps checked
- [ ] All seven Rules in the Spec hold
- [ ] You can answer these without notes:
  - Why does the browser send "I clicked here" instead of "I scored a point"? What could a player do if the server trusted the browser?
  - Two players click the same spark within the same millisecond. Walk through what the server does. What makes sure only one of them scores?
  - Why does a `click` carry the spark's id? What would go wrong without it, when a click arrives just after the spark moved?
  - When a player joins, the server subscribes them to the broadcast channel **before** reading the current state. What
    could the new player miss if it read the state first and subscribed afterwards?
  - Why is `welcome` sent only to the new player, but `players` to everyone? How does your code send to one player vs. to all?
  - `cursor` goes to everyone, including the sender, and the page ignores its own. What would it take for the server to skip
    the sender instead, and is it worth it?
  - Why does the page send at most about 20 moves per second? What would happen with 20 players if every `mousemove` were sent?
  - What happens on the server, step by step, when a player closes their tab? Which close code does the browser see when the
    **server** is stopped instead?
  - Which parts of this game would be hard to build with the SSE chatroom's design (`POST` up, SSE down), and why?
