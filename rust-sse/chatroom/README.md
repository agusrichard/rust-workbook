# chatroom

A one-channel web chat. Messages are sent with HTTP `POST`, history is loaded with HTTP `GET`,
and new messages arrive in real time over **Server-Sent Events (SSE)**. The server is Rust
([Axum](https://github.com/tokio-rs/axum)); the client is one plain HTML page. Messages are
stored in a text file, so the chat survives restarts.

```
Browser                                   Server
───────                                   ──────
GET  /stream    (SSE, stays open)  ◀───── every new message, as it's saved
GET  /messages  (history, catch-up) ────▶ reads data/messages.jsonl
POST /messages  (send)              ────▶ validates, appends to the file, broadcasts
```

## Run it

Needs Rust 1.88 or newer.

```bash
cargo run
```

Then open <http://localhost:3000>, pick a name, and chat. Open a second tab (or another
browser) to see messages arrive live. The data file is created on startup if it doesn't exist.

| Env var | Default | Meaning |
|---|---|---|
| `CHAT_DATA_FILE` | `data/messages.jsonl` | Where messages are stored. Point it at a new path for an empty chat. |
| `CHAT_TEST_DROP` | not set | Test switch: close each `/stream` connection after `n` chat messages, to force browsers to reconnect and catch up. |

```bash
CHAT_DATA_FILE=/tmp/empty-chat.jsonl cargo run   # start with an empty chat
CHAT_TEST_DROP=3 cargo run                         # force a reconnect every 3 messages
```

The page has two modes (see [Design notes](#design-notes-get-catch-up-vs-last-event-id-replay)):

| URL | How missed messages are recovered |
|---|---|
| <http://localhost:3000/> | The page loads them with `GET /messages?after=N` (default) |
| <http://localhost:3000/?replay> | The stream replays them itself, using `Last-Event-ID` |

## Endpoints

| Method | Path | Request | Response |
|---|---|---|---|
| `GET` | `/` | | The chat page |
| `GET` | `/messages` | | `200`, the **last 50** messages |
| `GET` | `/messages?after=N` | | `200`, the **first 200** messages with `id > N` |
| `GET` | `/messages?before=N` | | `200`, the **last 50** messages with `id < N` |
| `POST` | `/messages` | `{"name":"ana","text":"hello!"}` | `201` with the stored message · `400` invalid input · `429` rate limited · `500` could not save |
| `GET` | `/stream` | | `200`, `text/event-stream`, stays open: new messages only |
| `GET` | `/stream?replay=true` | optional `Last-Event-ID` header or `last_id=N` | `200`, `text/event-stream`: history or missed messages first, then new ones |

All errors are JSON: `{"error":"<reason>"}`. Using `after` and `before` together, or a value
that isn't a whole number, is a `400`.

## Formats

### Message

```json
{ "id": 42, "name": "ana", "text": "hello!", "sent_at": 1765274400000 }
```

- `id`: assigned by the server, starting at 1, one higher for each message, never reused (also after a restart)
- `name`: 1–20 characters, `text`: 1–500 characters, both trimmed. Lengths count characters, not bytes.
- `sent_at`: when the server accepted it, in Unix time milliseconds

### Storage file

[JSON Lines](https://jsonlines.org/): one message per line, oldest first. New messages are only
ever appended. On startup the server reads the file to find the next id. Lines it can't read
are skipped with a warning.

```
{"id":1,"name":"ana","text":"hello","sent_at":1765274400000}
{"id":2,"name":"budi","text":"hi ana!","sent_at":1765274405120}
```

### History response

```json
{ "messages": [ { "id": 41, "...": "..." }, { "id": 42, "...": "..." } ], "has_more": false }
```

Messages are always oldest first. `has_more` says whether there's more in the direction you
asked: newer messages for `after=N` (ask again with the last id you got), older messages for the
default and `before=N`.

### SSE stream

Every connection starts with a reconnect delay for the browser:

```
retry: 3000

```

A new chat message is an **unnamed** event, so the browser's `onmessage` receives it. Its
`id:` is the message id:

```
id: 42
data: {"id":42,"name":"ana","text":"hello!","sent_at":1765274400000}

```

The number of open streams, sent to everyone whenever a stream opens or closes. It has no
`id:`, so it doesn't change the browser's Last-Event-ID:

```
event: presence
data: {"online":2}

```

Idle connections get a `:` comment line every 15 seconds, so proxies don't close them and the
server notices clients that are gone.

## Rules the server and page keep

1. A message is written to the file before the `201` and before it's sent over SSE.
2. Messages sent at the same moment never get the same id or a broken line in the file.
3. Every saved message reaches every open stream.
4. The page shows messages in id order with no gaps and no duplicates: after the first load,
   after a reconnect, and when a message arrives both through `GET` and the stream.
5. Names and text are shown as plain text. HTML in them is never run.
6. A message only appears once the server has saved it.
7. **Rate limit:** at most 5 messages per name in 10 seconds. The 6th gets `429 {"error":"slow down"}`.

## Try it with curl

Run these in a second terminal while `cargo run` is running.

Send messages:

```bash
curl -i -X POST localhost:3000/messages -H 'content-type: application/json' \
  -d '{"name":"ana","text":"hello"}'

curl -X POST localhost:3000/messages -H 'content-type: application/json' \
  -d '{"name":"ana","text":"   "}'     # 400: text is required
```

Read history:

```bash
curl localhost:3000/messages              # last 50
curl 'localhost:3000/messages?after=10'   # messages after id 10
curl 'localhost:3000/messages?before=10'  # the 50 messages before id 10
```

Watch the stream (`-N` shows events as they arrive). Leave it running and send a message from
another terminal:

```bash
curl -N localhost:3000/stream
```

Replay mode. Pretend to be a browser reconnecting after it last saw message 3. Every message
after id 3 is sent first, then new ones as they come:

```bash
curl -N -H 'Last-Event-ID: 3' 'localhost:3000/stream?replay=true'
```

Hit the rate limit:

```bash
for i in 1 2 3 4 5 6; do
  curl -s -o /dev/null -w '%{http_code}\n' -X POST localhost:3000/messages \
    -H 'content-type: application/json' -d "{\"name\":\"spam\",\"text\":\"$i\"}"
done   # 201 five times, then 429
```

Send 100 messages at once and check that every id is unique:

```bash
seq 100 | xargs -P 20 -I{} curl -s -o /dev/null -X POST localhost:3000/messages \
  -H 'content-type: application/json' -d '{"name":"bot{}","text":"msg {}"}'
```

(The names differ so the rate limit doesn't kick in.)

## Design notes: GET catch-up vs Last-Event-ID replay

When the stream drops and comes back, the page has to get the messages it missed. This
project implements both common ways to do that.

**GET catch-up (default, `/`).** The stream only ever carries new messages. Whenever it
(re)opens, the page calls `GET /messages?after=<highest id it has>` and keeps asking while
`has_more` is true. The page waits for the stream to open before calling `GET`, so a message
can arrive both ways but never neither way, and the page drops duplicates by id.

**Last-Event-ID replay (`/?replay`).** On its own reconnects, the browser sends the id of the
last event it received in a `Last-Event-ID` header. The server reads it, subscribes, and reads
the missed messages from the file under the same lock that new messages are saved under. It
sends those first, then new ones. The page never calls `GET` to catch up.

| | GET catch-up | Last-Event-ID replay |
|---|---|---|
| Extra requests after a reconnect | one `GET` per 200 missed messages | none |
| Who prevents gaps and duplicates | the page (request order and dedupe by id) | the server (one lock) |
| Page reload / brand-new connection | works: the page knows its last id | the browser doesn't send the header, so the page has to pass `?last_id=N` itself |
| History on first load | `GET /messages` | the stream must send it, because Last-Event-ID only follows ids that came **through the stream** |
| Very many missed messages | paged, 200 at a time | all sent at once (or you invent a paging protocol on the stream) |
| Debugging | plain `curl` on `/messages` | needs `curl -H 'Last-Event-ID: …'` |

**Preference: GET catch-up.** It handles every case the same way (first load, reconnect, page
reload, "load older"), it pages large gaps naturally, and the stream stays simple: it only
carries new messages. The replay design looks simpler at first, but its catches only show up
on the edges. The browser only tracks ids that arrived over SSE, so history loaded with `GET`
doesn't count. It forgets the id on a reload. And a big gap has to be sent in one go.
Last-Event-ID replay is a better fit when the client is a simple consumer of a feed, not a page
with its own history, for example a service following a stream of events.

## Known limitations

- The rate limit and "your own messages" use the name the browser sends. There are no accounts,
  so anyone can pick any name.
- "N online" counts open streams (tabs), not people.
- A connection that dies silently (laptop sleep, Wi-Fi switch) can look open to the browser for
  a long time. The keep-alive comments don't reach JavaScript, so the page can't use them to
  notice. A named heartbeat event plus a timer in the page would fix this.
- `GET /messages?after=N` and replay read the file from the start, which is fine for a small
  chat but gets slower as the file grows.
