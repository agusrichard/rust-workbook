# chatroom: One-Channel Chat with HTTP + SSE (One-Day Plan)

## Main Idea

Build `chatroom`, a web chat with a single shared channel. Anyone who opens the page picks a
name and can talk to everyone else who has the page open. Messages are saved in a text file,
so the chat survives server restarts.

The app uses three channels, each for one job:

| Job | How |
|---|---|
| **Load history**: on page load and after a lost connection | Normal HTTP `GET` |
| **Send a message** | Normal HTTP `POST` |
| **Receive new messages in real time** | SSE |

What you'll practice:

- Serving an SSE stream from Axum and sending one message to many clients
- Splitting work between plain HTTP (history, sending) and SSE (live updates)
- Catching up after a disconnect without gaps or duplicates
- Using an append-only text file as a simple database
- The browser's `EventSource` client and its automatic reconnection
- Validating input and showing user text safely

Reading material: [sse-guide.html](sse-guide.html)

### Stack

- **Server:** Rust with `axum` 0.8, `tokio`, `tokio-stream`, `futures`, `serde`, `serde_json`
- **Storage:** one text file in [JSON Lines](https://jsonlines.org/) format (no database, no extra crates)
- **Client:** one `static/index.html` file with plain HTML, CSS and JavaScript (no framework, no build step)

---

## Spec

This section is the contract. Every step below builds part of it.

### Message

```json
{ "id": 42, "name": "ana", "text": "hello!", "sent_at": 1765274400000 }
```

| Field | Meaning |
|---|---|
| `id` | Assigned by the server. Starts at `1` for the first message ever and goes up by 1 for each message. **Never reused**, including after restarts. |
| `name` | The sender's name, with leading and trailing spaces removed, 1–20 characters |
| `text` | The message, with leading and trailing spaces removed, 1–500 characters |
| `sent_at` | When the server accepted it, in Unix time milliseconds |

### Storage file

- Location: the path in the env var `CHAT_DATA_FILE`, or `data/messages.jsonl` if it isn't set
- Format: **one message per line**, as compact JSON (the Message shape above), oldest first:
  ```
  {"id":1,"name":"ana","text":"hello","sent_at":1765274400000}
  {"id":2,"name":"budi","text":"hi ana!","sent_at":1765274405120}
  ```
- New messages are **appended** to the end. Existing lines are never changed or removed.
- If the file or its folder doesn't exist, the server creates them
- The file keeps **every** message forever

### Endpoints

| Method | Path | Request | Response |
|---|---|---|---|
| `GET` | `/` | | `200`, the page from `static/index.html` |
| `GET` | `/messages` | | `200`, history with the **last 50** messages, oldest first |
| `GET` | `/messages?after=N` | | `200`, history with the **first 200** messages whose `id` is greater than N, oldest first |
| `POST` | `/messages` | JSON `{"name":"ana","text":"hello!"}` | `201`, the stored message as JSON · `400` with `{"error":"<reason>"}` for invalid input |
| `GET` | `/events` | | `200`, `content-type: text/event-stream`, stays open |

History response shape:

```json
{ "messages": [ { "id": 41, ... }, { "id": 42, ... } ], "has_more": false }
```

- For `GET /messages`: `has_more` is `true` when **older** messages exist before the first one returned
- For `GET /messages?after=N`: `has_more` is `true` when **newer** messages exist after the last one returned
  (call again with `after=<last id returned>` to get them)
- A non-numeric `after` value responds `400`

### SSE stream (`GET /events`)

- The first thing sent on every connection is a retry line, so browsers reconnect after 3 seconds:
  ```
  retry: 3000

  ```
- Each new message is sent as an **unnamed** event, so the browser's `onmessage` receives it:
  ```
  id: 42
  data: {"id":42,"name":"ana","text":"hello!","sent_at":1765274400000}

  ```
- The stream sends **only messages accepted after the connection opened**. It never sends history.
- An idle connection receives a keep-alive comment line (`:`) at least every 15 seconds.

### Rules

1. **Saved before shown:** a message is written to the storage file before the `201` response is sent and
   before it's sent over SSE. Any message a client has seen is still there after a restart.
2. **One line per message:** sending many messages at the same time never produces two messages with the same id,
   or a broken or mixed-up line in the file.
3. Every accepted message is delivered over SSE to every connected client, exactly as stored.
4. The page always shows messages sorted by `id`, with **no gaps and no duplicates**: after the first load,
   after a reconnect, and when a message arrives over both `GET` and SSE.
5. Message text and names are displayed as plain text. HTML in them is shown as written, never run.
6. A message only appears in the page once the server has accepted it (no "optimistic" display).

---

## Steps

### Step 1: Project Setup (~20 min)

**Goal:** An Axum server that runs and serves a web page.

**Build**

- [x] A Cargo project named `chatroom` in `rust-sse/chatroom/`
- [x] The server listens on `127.0.0.1:3000` and prints `listening on http://127.0.0.1:3000` at startup
- [x] `GET /` returns `static/index.html`, which for now only contains a `<h1>Chatroom</h1>` heading
- [x] `data/` is in `chatroom/.gitignore`, so chat messages are never committed

**Done when**

- [x] `cargo run` prints the listening line
- [x] `curl localhost:3000` returns HTML that contains `Chatroom`
- [x] `cargo build` shows no warnings

---

### Step 2: Sending & Saving Messages (`POST /messages`) (~1h)

**Goal:** The server accepts, checks, numbers and saves messages to the file.

**Build**

- [x] `POST /messages` accepts `{"name":"...","text":"..."}` and responds `201` with the stored message (Spec shape)
- [x] Leading and trailing spaces are removed from `name` and `text` before checking and storing
- [x] Invalid input responds `400` with `{"error":"<reason>"}` and saves nothing:
  - name empty or longer than 20 characters
  - text empty or longer than 500 characters
  - body isn't valid JSON, or a field is missing
- [x] Lengths count **characters**, not bytes (`"héllo"` is 5)
- [x] Each accepted message is appended to the storage file as one line (Spec format) **before** the `201` is sent (Rule 1)
- [x] If writing the file fails, the response is `500` with `{"error":"could not save message"}`, and the id isn't used up
- [x] Rule 2 holds when many messages are sent at the same time

**Done when**

- [x] `curl -i -X POST localhost:3000/messages -H 'content-type: application/json' -d '{"name":"ana","text":"hello"}'`
      returns `201` and `{"id":1,"name":"ana","text":"hello","sent_at":...}`
- [x] `cat data/messages.jsonl` shows that message as one line
- [x] Sending it again returns `"id":2`, and the file now has 2 lines
- [x] `-d '{"name":"  ana  ","text":"  hi  "}'` stores `"name":"ana"` and `"text":"hi"`
- [x] `-d '{"name":"ana","text":"   "}'` returns `400` with an `error` field, and the file is unchanged
- [x] A 501-character text returns `400`, and a 500-character text returns `201`
- [x] `-d 'hello'` returns `400`, and the server keeps running
- [x] Sending 100 messages **in parallel** gives 100 lines with ids that have no duplicates and no gaps:
  ```bash
  seq 100 | xargs -P 20 -I{} curl -s -o /dev/null -X POST localhost:3000/messages \
    -H 'content-type: application/json' -d '{"name":"bot","text":"msg {}"}'
  ```
  Check: `wc -l data/messages.jsonl`, and every line is valid JSON with a unique `id`

---

### Step 3: Loading History & Restarting (`GET /messages`) (~1h)

**Goal:** Clients can load history, and the server picks up where it left off after a restart.

**Build**

- [x] **On startup**, the server reads the storage file. The next message id is the highest id in the file + 1
      (or `1` if the file is empty or missing).
- [x] A line that can't be read as a Message (broken JSON, blank line) is skipped with a warning printed
      to the terminal. It never stops the server from starting.
- [x] `GET /messages` returns the last 50 messages, oldest first, with `has_more` as in the Spec
- [x] `GET /messages?after=N` returns the first 200 messages with `id > N`, oldest first, with `has_more` as in the Spec
- [x] `after` greater than the newest id returns `"messages":[]` and `"has_more":false`
- [x] A non-numeric `after` (e.g. `?after=abc`) returns `400`

**Done when**

- [x] With no file, `curl localhost:3000/messages` prints `{"messages":[],"has_more":false}`
- [x] After 250 messages:
  - `GET /messages` returns ids **201 to 250** and `"has_more":true`
  - `GET /messages?after=0` returns ids **1 to 200** and `"has_more":true`
  - `GET /messages?after=200` returns ids **201 to 250** and `"has_more":false`
  - `GET /messages?after=999` returns `"messages":[]` and `"has_more":false`
- [x] **Restart test:** stop the server, start it again, and `GET /messages` returns the same messages.
      The next `POST` gets id **251**, not 1.
- [x] **Broken line test:** stop the server, run `echo 'not json' >> data/messages.jsonl`, and start it again.
      It starts, prints a warning, and all 250 messages are still returned.
- [x] `CHAT_DATA_FILE=/tmp/test-chat.jsonl cargo run` uses that file instead (a handy way to start with an empty chat)

---

### Step 4: Real-Time Stream (`GET /events`) (~1h)

**Goal:** Every new message reaches every connected client immediately.

**Build**

- [ ] `GET /events` responds `200` with `content-type: text/event-stream` and keeps the connection open
- [ ] Each connection starts with `retry: 3000`
- [ ] Each accepted message is sent to **every** connected client as an unnamed event with `id:` and `data:` (Spec format)
- [ ] A message is sent over SSE only **after** it has been saved to the file (Rule 1)
- [ ] The stream never sends messages from before the connection opened
- [ ] Idle connections receive a keep-alive comment at least every 15 seconds
- [ ] Sending messages works when nobody is connected to `/events`
- [ ] A client that disconnects doesn't cause errors or affect other clients

**Done when**

- [ ] `curl -N localhost:3000/events` prints `retry: 3000` and then waits (no old messages appear)
- [ ] With `curl -N` running in terminal A, a `POST` from terminal B appears in A within a second
- [ ] Two `curl -N` terminals both receive every message
- [ ] After about 15 seconds of no messages, a line starting with `:` appears
- [ ] Pressing Ctrl-C on one `curl -N` doesn't stop the other from receiving messages

---

### Step 5: Browser UI (~1.5h)

**Goal:** A working chat page.

**Build**

- [ ] **Name:** on first visit, the page asks for a name (an input on the page, not a browser `prompt()`).
      The name is remembered across page reloads, and there's a way to change it.
- [ ] **Message list:** each message shows the name, the time (`HH:MM` from `sent_at`) and the text.
      Your own messages look different from other people's (e.g. aligned right or a different color).
- [ ] **On page load:** the page shows the last 50 messages from `GET /messages`, then shows live messages from SSE
- [ ] **Sending:** a text box and a Send button. Pressing Enter sends too.
  - Empty or spaces-only text isn't sent
  - The text box clears only after the server responds `201`
  - On `400` or `500`, the server's `error` text is shown near the text box and the typed text stays
- [ ] The page follows Rule 6: a sent message only appears when it arrives from the server
- [ ] The page follows Rule 5: a message `<b>hi</b>` shows those exact characters, not bold text
- [ ] The list scrolls to the newest message when one arrives, if the user was already at the bottom
- [ ] **Connection indicator:** "● Live" (green) while connected, "● Reconnecting…" (grey) after a drop.
      It goes back to "Live" by itself.

**Done when**

- [ ] In two tabs with different names, messages from either tab appear in both
- [ ] Reloading a tab shows the recent history and keeps the chosen name
- [ ] Restarting the server and reloading the page still shows the old messages
- [ ] Sending `<script>alert(1)</script>` shows that text, and no alert pops up
- [ ] Sending a 501-character message shows the error, and the text stays in the box
- [ ] Stopping the server turns the indicator grey. Starting it again turns it green with no reload.

---

### Step 6: Catching Up After a Disconnect (~1.5h)

**Goal:** When the SSE connection drops and comes back, the page fills in every message it missed using
`GET /messages?after=N`, following Rule 4.

**Build**

- [ ] When the SSE connection reopens after a drop, the page loads the missed messages with
      `GET /messages?after=<highest id the page has>` and adds them
- [ ] If the response has `"has_more":true`, the page keeps asking (with the new highest id) until it has everything
- [ ] No message is missing, even one sent in the moment between the drop and the reconnect
- [ ] No message is shown twice, even if it arrives over both `GET` and SSE
- [ ] Messages are always shown in `id` order, even if they arrive out of order
- [ ] **Test switch:** when the server starts with the env var `CHAT_TEST_DROP=<n>`, it closes each `/events`
      connection after sending `<n>` messages. Browsers then reconnect after 3 seconds and miss whatever is sent
      in between. Without the variable, connections stay open.

**Done when**

- [ ] With `CHAT_TEST_DROP=3 cargo run` and two tabs, sending 10 messages quickly from tab B leaves tab A with
      all 10, in order, with no duplicates
- [ ] DevTools → Network in tab A shows the `/events` connection reopening, followed by a `GET /messages?after=...` request
- [ ] **More than one page missed:** stop the server, add 300 messages to the file with a script or another
      server instance (`CHAT_DATA_FILE` pointing at the same file), then start the server. A tab that was
      open catches up on all 300 when it reconnects.
- [ ] Turning Wi-Fi off for 10 seconds while someone else sends messages, then on again: all missed messages appear
- [ ] Restarting the server while a tab is open: the tab reconnects, misses nothing, and new messages continue
      from the next id

---

### Step 7: Polish (~30 min)

**Goal:** The project is clean and someone else can run it.

**Build**

- [ ] `cargo clippy -- -D warnings` passes
- [ ] No request (bad JSON, huge body, odd query string) can crash the server
- [ ] `chatroom/README.md` covers how to run it, the endpoint table, the message, file and event formats,
      and the curl commands from this plan

**Done when**

- [ ] A fresh clone, then `cargo run`, then opening `localhost:3000` gives a working chat with no other steps
      (the data file is created on the first message)
- [ ] Every curl command in the README works as written

---

## Stretch Goals (if time remains)

- [ ] **Load older messages:** a "Load older" button at the top of the list. `GET /messages?before=N` returns
      the 50 messages just before id N, oldest first, with `has_more` as for `GET /messages`. The button
      hides when `has_more` is `false`. Since the file keeps everything, you can scroll back to message 1.
- [ ] **Online count:** an SSE event named `presence` with data `{"online":N}` goes to everyone whenever someone
      connects or disconnects. The page shows "N online".
- [ ] **Rate limit:** more than 5 messages in 10 seconds from the same name responds `429 Too Many Requests`
      with `{"error":"slow down"}`, and the page shows it
- [ ] **Compare with Last-Event-ID:** add a mode where the server reads the `Last-Event-ID` header on `/events`
      and replays the missed messages itself, so the page needs no `GET` after reconnecting. Write down which
      design you prefer and why.

## Definition of Done

- [ ] All 7 steps checked
- [ ] All six Rules in the Spec hold
- [ ] You can answer these without notes:
  - Why is history loaded with `GET` instead of being sent over the SSE stream?
  - Why does `onmessage` work in this app, when it didn't in the poll plan?
  - If the page loaded history first and then opened SSE, which messages could be lost? If it opened SSE
    first and then loaded history, what could happen instead? Which order did you choose, and how do you handle it?
  - Why must a message be saved to the file **before** it's sent over SSE? What could a user see if it were the other way around and the server crashed?
  - Why do message ids have to keep counting after a restart instead of starting at 1 again?
    What would happen to an open tab if you deleted `data/messages.jsonl` while the server was stopped?
  - What stops two messages sent at the same moment from getting the same id or mixing up their lines in the file?
  - Why must user text be shown as plain text?
