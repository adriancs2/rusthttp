# Server-Sent Events with rusthttp

Engineering tips and proposed patterns. rusthttp has no SSE-specific API: an SSE stream is a normal streamed response (`flush()`, see the README, section 8). Everything below is application-level practice built on top of it, not a rule.

## Contents

1. [What an SSE stream is, in rusthttp terms](#1-what-an-sse-stream-is-in-rusthttp-terms)
2. [A minimal stream](#2-a-minimal-stream)
3. [Cost: one worker per open stream](#3-cost-one-worker-per-open-stream)
4. [Noticing that the client left: heartbeats](#4-noticing-that-the-client-left-heartbeats)
5. [Stalled clients and `io_timeout`](#5-stalled-clients-and-io_timeout)
6. [Where events come from: a small broadcaster](#6-where-events-come-from-a-small-broadcaster)
7. [Reconnects and `Last-Event-ID`](#7-reconnects-and-last-event-id)
8. [Behind a reverse proxy](#8-behind-a-reverse-proxy)
9. [Browser side](#9-browser-side)
10. [When SSE outgrows rusthttp](#10-when-sse-outgrows-rusthttp)

---

## 1. What an SSE stream is, in rusthttp terms

SSE is one long HTTP response with `Content-Type: text/event-stream`, sent piece by piece. Each event is a few text lines ending with a blank line:

```text
id: 42
event: order
data: {"id":7,"status":"paid"}

: this line is a comment, used as a heartbeat

```

In rusthttp:

| SSE needs | rusthttp |
|---|---|
| headers before the first byte | headers are buffered until the first `flush()` |
| a body with no known length | the first `flush()` switches to `Transfer-Encoding: chunked` (close-delimited for HTTP/1.0) |
| each event delivered now | `flush()` writes the chunk and flushes the socket; `TCP_NODELAY` is on |
| detect a gone client | `flush()` returns `Err` |
| end the stream | return from the handler: the terminating chunk is sent |

## 2. A minimal stream

```rust,ignore
use rusthttp::HttpContext;
use std::time::Duration;

fn clock(ctx: &mut HttpContext) {
    ctx.response.content_type = "text/event-stream".to_string();
    ctx.response.set_header("Cache-Control", "no-cache");
    ctx.response.write("retry: 3000\n\n");             // browser reconnect delay (ms)

    for n in 1.. {
        ctx.response.write(format!("id: {n}\ndata: tick {n}\n\n"));
        if ctx.response.flush().is_err() {
            return;                                     // client gone: free the worker
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}
```

Rules of thumb:

* Every event ends with `\n\n`. A `data:` value cannot contain a newline; send several `data:` lines or JSON on one line.
* Always check the result of `flush()` and return on `Err`. That is the only way the loop ends when the browser tab closes.
* Set `Cache-Control: no-cache` so no cache in between holds the stream.

## 3. Cost: one worker per open stream

The handler runs on a worker thread, and the worker stays busy until the handler returns. An open stream is a busy worker.

With the default `workers = 64`, 64 open streams leave no worker for ordinary requests. Size the pool for both:

```text
workers ≈ expected open streams + workers needed for normal traffic
```

For tens or a few hundred streams, raising `workers` (for example to 256 or 512) is fine: a blocked thread costs memory, not CPU. Consider a cap of your own (an `AtomicUsize` counter) and answer `503` when the stream budget is full, so streams can never take every worker.

## 4. Noticing that the client left: heartbeats

Nothing reads the socket while your handler runs. When the user closes the tab, the server only finds out at the next write. A handler that waits a long time between events keeps a dead connection, and a worker, for that whole time.

Send a comment line regularly. It is ignored by the browser and turns a silent disconnect into a failed `flush()`:

```rust,ignore
ctx.response.write(": ping\n\n");
if ctx.response.flush().is_err() { return; }
```

Every 15–30 seconds is common. Heartbeats also keep proxies and load balancers from closing the connection as idle.

## 5. Stalled clients and `io_timeout`

Every write waits at most `io_timeout` (default 30 s). A client that stops reading (a frozen tab, a dead network) fills the socket buffers, the next write times out, `flush()` returns `Err`, and the connection closes.

For SSE this is usually the right behaviour: a stuck reader cannot hold a worker forever. If your events are large or clients are on slow links, raise `io_timeout` rather than lowering the event rate.

## 6. Where events come from: a small broadcaster

Sleeping and polling works for a clock. For real events (an order was paid, a job finished) the stream should wait on a channel. A proposed broadcaster with only `std`:

```rust,ignore
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::Duration;

static SUBSCRIBERS: Mutex<Vec<Sender<String>>> = Mutex::new(Vec::new());

fn subscribe() -> Receiver<String> {
    let (tx, rx) = channel();
    SUBSCRIBERS.lock().unwrap().push(tx);
    rx
}

/// Call from anywhere: a handler, a background job.
pub fn publish(event: &str) {
    // Sending to a receiver that was dropped fails; drop that subscriber.
    SUBSCRIBERS.lock().unwrap().retain(|tx| tx.send(event.to_string()).is_ok());
}

fn events(ctx: &mut rusthttp::HttpContext) {
    ctx.response.content_type = "text/event-stream".to_string();
    ctx.response.set_header("Cache-Control", "no-cache");
    let rx = subscribe();
    if ctx.response.flush().is_err() { return; }

    loop {
        // Wait for an event, or send a heartbeat after 20 s of silence.
        match rx.recv_timeout(Duration::from_secs(20)) {
            Ok(data) => ctx.response.write(format!("data: {data}\n\n")),
            Err(RecvTimeoutError::Timeout) => ctx.response.write(": ping\n\n"),
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if ctx.response.flush().is_err() {
            return; // rx is dropped here; publish() removes this subscriber
        }
    }
}
```

`recv_timeout` gives you the event wait and the heartbeat in one place. For topics (per user, per room), keep a `HashMap<String, Vec<Sender<String>>>` instead of one `Vec`.

## 7. Reconnects and `Last-Event-ID`

When the connection drops, the browser reconnects by itself after the `retry:` delay and sends the last `id:` it received:

```rust,ignore
let last_id: u64 = ctx.request.header("last-event-id")
    .and_then(|v| v.parse().ok())
    .unwrap_or(0);
// send events newer than last_id first, then continue live
```

Only useful if your events have ids you can look up again (a database sequence, a ring buffer of recent events). Otherwise skip `id:` and treat each connection as a fresh start.

## 8. Behind a reverse proxy

A proxy that buffers responses holds your events until its buffer fills or the stream ends, and the browser sees nothing.

* **nginx** buffers by default. Either set it for the location:

  ```nginx
  location /events {
      proxy_pass http://127.0.0.1:8080;
      proxy_http_version 1.1;
      proxy_set_header Connection "";
      proxy_buffering off;
      proxy_read_timeout 1h;
  }
  ```

  or send `X-Accel-Buffering: no` from the handler, which turns buffering off for that response only.
* **Caddy** passes `text/event-stream` through without buffering; no setting needed.
* Proxies and load balancers often close connections that are silent for 60 s or so. Heartbeats (section 4) prevent it.

## 9. Browser side

```js
const source = new EventSource("/events");
source.onmessage = e => console.log("event", e.data);
source.addEventListener("order", e => showOrder(JSON.parse(e.data))); // for "event: order"
source.onerror = () => console.log("disconnected, the browser will retry");
```

* Over HTTP/1.1 a browser opens at most about 6 connections per host. Each `EventSource` keeps one open, so several tabs of the same site can use them all up and ordinary requests stall. Use one stream per tab, close it with `source.close()` when it is no longer needed, and avoid many streams per page.
* `EventSource` only does `GET` and cannot set custom headers; authenticate with the session cookie.

## 10. When SSE outgrows rusthttp

The thread-per-stream model is simple and suits tens to a few hundred streams: dashboards, progress bars, admin notifications. For thousands of concurrent streams, a thread per stream becomes the cost.

Two directions:

* **A stream hub (a possible future rusthttp feature):** the handler sends the headers and hands the socket to one dedicated thread that polls all streams and writes events to them, so workers return at once. This is the same technique as the idle-connection parking lot and needs no async runtime. It is not implemented.
* **An async server** for applications built around very many long-lived connections with per-connection logic (chat, WebSockets).

See also: [How rusthttp handles connections](connection-handling.md), in particular the sections on workers and background jobs.
