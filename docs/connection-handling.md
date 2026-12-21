# How rusthttp handles connections

*…and why it protects your web app from floods.*

[← Back to README](../README.md)

---

## Contents

1. [The short version](#1-the-short-version)
2. [The cast: who does what](#2-the-cast-who-does-what)
3. [A day in the life of a connection](#3-a-day-in-the-life-of-a-connection)
4. [Measured: what the waiting room buys you](#4-measured-what-the-waiting-room-buys-you)
5. [What the waiting room does not do](#5-what-the-waiting-room-does-not-do)
6. [When requests flood in](#6-when-requests-flood-in)
7. [The workers are a dam](#7-the-workers-are-a-dam)
8. [How a server collapses from the inside out](#8-how-a-server-collapses-from-the-inside-out)
9. [The fix: long work becomes a background job](#9-the-fix-long-work-becomes-a-background-job)
10. [Questions that come up](#10-questions-that-come-up)
11. [Tuning cheat sheet](#11-tuning-cheat-sheet)

---

## 1. The short version

* rusthttp has **64 workers** (by default). A worker is a thread that reads a request, runs your handler and sends the response.
* A connection that is **waiting for the client** (between clicks, after the user walked away, while a slow client trickles in its request) **does not keep a worker**. It waits in a **parking lot** watched by a single thread.
* So 64 workers can serve hundreds or thousands of open connections, as long as each request's work is short.
* The 64-worker limit is also a **dam**: no matter how many requests arrive, at most 64 run at once. That protects your CPU, your database and the APIs you call from being flooded.
* If the dam fills up, the cause is almost always **inside your app**: something takes too long. Making the gate wider doesn't help; making the work shorter, or moving it to a background job, does.

---

## 2. The cast: who does what

```
                     ┌──────────────────────────────────────────┐
 browsers ──connect──►  ACCEPTOR      takes new connections    │
                     └───────────────┬──────────────────────────┘
                                     ▼
                     ┌──────────────────────────────────────────┐
                     │  PARKING LOT   one thread, watches every  │◄──────────┐
                     │                waiting connection at once │           │
                     └───────────────┬──────────────────────────┘           │
                                     │ "this one has bytes!"                 │ keep-alive:
                                     ▼                                       │ goes back to
                     ┌──────────────────────────────────────────┐           │ wait for the
                     │  WORKERS (64)  read request → run your    │───────────┘ next click
                     │                handler → send response    │
                     └──────────────────────────────────────────┘
```

| Who | Threads | Job |
|---|---|---|
| **Acceptor** | 1 per listening address | Accepts new TCP connections and hands them to the parking lot. |
| **Parking lot** | 1 | Holds every connection that is waiting for the client. Asks the operating system "tell me when any of these has data" (`WSAPoll` on Windows, `poll` on Linux/macOS). Sends ready connections to the workers. Closes connections that waited too long. |
| **Workers** | 64 (`workers`) | Take a ready connection, read the request, run **your handler**, send the response. Then hand the connection back to the parking lot and pick up the next ready one. |
| **Your handler** | runs on a worker | Your code: `fn route(ctx: &mut HttpContext)` or `fn route()`. |

In everyday terms: think of a government office. The **doorman** lets people in. The **waiting room** has one attendant watching all the seats; nobody is served while they're still filling in their form. When someone's form is ready, the attendant sends them to the next free **clerk** (a worker). The clerk processes the form, hands back the answer, and the visitor returns to the waiting room in case they have another form.

The important part: **clerks never sit and watch someone fill in a form.** They only work on complete requests.

---

## 3. A day in the life of a connection

### Example 1: a visitor clicks around, then leaves

```
time      what happens                                            who holds the connection
──────    ─────────────────────────────────────────────────────   ─────────────────────────
0.000 s   Browser connects.                                       acceptor → parking lot
0.002 s   Browser sends "GET /products".                          parking lot sees bytes
0.002 s   Worker #7 takes it, reads the request.                  worker #7
0.005 s   Handler runs (3 ms), response sent.                     worker #7
0.005 s   Keep-alive: the browser may send more on this           parking lot
          connection. Worker #7 is free again.
          … the user reads the page for 4 seconds …               parking lot (no worker!)
4.005 s   User clicks: "GET /products/42".                        parking lot sees bytes
4.005 s   Worker #22 takes it (any free worker).                  worker #22
4.009 s   Response sent. Back to waiting.                         parking lot
          … the user closes the tab without closing the           parking lot
          connection; nothing more ever arrives …
9.009 s   keep_alive_timeout (5 s) passes: parking lot closes it. closed
```

Workers held this connection for **7 ms out of 9 seconds**. For the other 99.9% of the time it cost a slot in the parking lot's list, a few kilobytes.

### Example 2: a client that never speaks

Someone opens a connection and sends nothing (a broken script, a browser pre-connecting, or an attacker opening thousands of sockets). The connection goes straight to the parking lot, and after `header_timeout` (10 s) the parking lot closes it. **No worker is ever involved.**

### Example 3: a client that speaks very slowly

A client sends `GET /pa`, … waits … `ge HTTP/1.1\r\n`, … waits … (the "slowloris" attack). Each fragment wakes the parking lot, a worker reads the fragment in microseconds, sees the request isn't complete, and hands the connection back. If the whole request head hasn't arrived within `header_timeout`, the client gets `408 Request Timeout` and is disconnected.

### Without the parking lot

With `park_idle_connections = false`, each worker keeps its connection for the connection's whole life. In Example 1, worker #7 would have been blocked for all 9 seconds. That's simpler (no OS polling), but every idle visitor occupies a worker.

---

## 4. Measured: what the waiting room buys you

Same machine (localhost, release build), 64 workers, a handler that answers immediately. Each client sends one request and then keeps its connection open, idle, for 3 seconds, like a visitor reading a page.

| Clients | Without parking | With parking |
|---|---|---|
| 100 | 64 served at once; **36 waited ~3 s** for a worker to free up | all served, slowest **4 ms** |
| 1,000 | served in 3-second waves of 64; **296 clients gave up** after 30 s | **all 1,000 served**, slowest 0.6 s |

Without parking, workers were busy doing nothing: holding idle connections. With parking, they were free for whoever had a request ready.

---

## 5. What the waiting room does not do

Here is the same test with one change: **the handler takes 200 ms of real work.**

| 100 clients, handler takes 200 ms | Without parking | With parking |
|---|---|---|
| First 64 finish at | ~200 ms | ~200 ms |
| Remaining 36 finish at | ~400 ms | ~400 ms |

**No difference at all.** The parking lot removes the cost of *waiting for the client*. It cannot remove the cost of *your handler's work*. 64 workers each doing 200 ms of work finish 320 requests per second, and no connection-handling design changes that.

The general rule:

```
requests completed per second  =  workers  ÷  seconds of work per request

64 workers,  0.005 s per request  →  12,800 per second
64 workers,  0.2 s per request    →     320 per second
64 workers, 10 s per request      →       6.4 per second
```

**Opening the front gate wider doesn't make the work finish sooner.** Whatever takes 10 seconds still takes 10 seconds, whether the server is synchronous or asynchronous, has 64 workers or 64,000 open connections. The front gate decides how many people can *wait*. The work decides how fast they're *served*.

---

## 6. When requests flood in

Suppose a page takes 10 seconds to generate, and visitors request it 20 times per second.

```
capacity:  64 workers ÷ 10 s = 6.4 requests finished per second
arriving:  20 requests per second
backlog:   grows by 20 − 6.4 = 13.6 requests every second

after 10 s:     136 waiting      the newest waits ~21 s
after 60 s:     816 waiting      the newest waits ~2 minutes
after 10 min: 8,160 waiting      the newest waits ~21 minutes
```

The backlog never shrinks while arrivals exceed capacity. It only grows. Where it grows depends on the design:

| Design | Where the flood collects |
|---|---|
| rusthttp | in front of the workers: connections queued, waiting their turn. Your app keeps working at full speed on 64 at a time. |
| Fully asynchronous server with no limit | **inside your app**: thousands of requests all "in progress" at once, all competing for the same CPU, database and APIs. |

The second design looks more capable ("it accepted everything!"), but accepting work isn't finishing it. It just moves the flood further inside, where it does more damage.

---

## 7. The workers are a dam

The 64-worker limit was chosen for simplicity, but it has a valuable side effect: **it's a dam between the flood outside and the machinery inside.** The river can rise as high as it likes outside; downstream, the flow is never more than 64 requests at a time.

What it protects:

### 7.1 The CPU

Real computation (building a report, resizing images, number crunching) needs CPU time, and the machine has a fixed number of cores.

* **With the dam:** at most 64 jobs compete for, say, 8 cores. Each job gets a reasonable share and finishes; the next one starts. Early arrivals finish early.
* **Without a dam:** 2,000 jobs compete for the same 8 cores. Each gets 1/250 of a core, so **every** job becomes slow, including the first ones. Memory fills with half-finished work. Nobody finishes on time.

A queue where some people wait is better than a crowd where nobody gets served.

### 7.2 The things your app calls: database, external APIs, files

If the work is mostly *waiting* (a database query, a payment API, a file on a network drive), you might think: "waiting is free, let everything in." But the thing being waited **on** isn't free.

* A database has a limited connection pool and a limited number of queries it can run well at once. If the database offers 128 connections, then even on an asynchronous server accepting thousands of requests, that 128-connection pool simply becomes the new dam. Pushing 2,000 simultaneous queries through makes every query slow, locks tables longer, and can bring down **every other app** sharing that database.
* An external API has rate limits. Flooding it gets you throttled, blocked, or billed.
* The flood doesn't disappear when it gets past your front gate. **If it doesn't flood your app, it floods whatever your app calls.**

With the dam, your app sends at most 64 concurrent queries or API calls, a load the downstream systems can usually absorb.

---

## 8. How a server collapses from the inside out

When a server accepts more work than it can finish, failure doesn't stay put. It spreads outward in a loop:

```
   ① the app is slow (CPU busy, database slow, API slow)
          │
          ▼
   ② requests take longer, so more are in progress at once
          │
          ▼
   ③ the browser shows a spinner with no news:
     "is it working? is it stuck?"
          │
          ▼
   ④ users press refresh, reload, click again; apps retry automatically
     (the first request is still being processed!)
          │
          ▼
   ⑤ more requests arrive than before, and the server still computes
     answers for the abandoned requests: work nobody will ever read
          │
          └──────────► back to ①, worse each time
```

Each turn of the loop makes the server busier and less useful. In the end it's 100% busy and almost nothing reaches a user in time: **congestive collapse.** It starts deep inside (one slow query, one heavy page) and cascades out to every visitor.

The worker dam breaks the loop at step ②: no matter how many refreshes arrive, the app never works on more than 64 requests at once, so the inside doesn't get slower as the outside gets angrier.

### `max_connections`: the spillway

A real dam has a **spillway**: when the reservoir is full, excess water is released in a controlled way instead of overtopping the wall. rusthttp's spillway is `max_connections` (default 10,000). Beyond it, new connections immediately get:

```
HTTP/1.1 503 Service Unavailable
```

That's a kindness, not a failure. A user who sees "busy, try again" in one millisecond is better off than one who stares at a spinner for two minutes and then refreshes, feeding the loop above.

### A full dam is a message

If workers are always busy or the spillway starts releasing, **rusthttp is working correctly. It's telling you something inside your app is slow.** The real optimisation is in the app, not the server:

| Symptom | Where to look |
|---|---|
| CPU at 100% | a heavy computation in a request handler: cache the result, or move it to a background job |
| CPU low, requests slow | waiting on something: slow database queries (missing indexes?), a slow external API, a lock |
| Only some pages slow | that handler: profile it |
| Slow only at certain times | a scheduled job or another app competing for the database |

Raising `workers` from 64 to 640 only helps when the work is mostly waiting **and** the thing being waited on can take 10× the load. Otherwise it just moves the flood downstream.

---

## 9. The fix: long work becomes a background job

**Rule of thumb:** if a task predictably takes longer than about **5–10 seconds**, it shouldn't run inside a request. Restructure it into three layers:

```
 browser                    request handler                 background workers (e.g. 4)
 ───────                    ───────────────                 ───────────────────────────
 POST /report/start  ────►  (a) create job #17 in tracker
                            put #17 on the job queue  ───►  (b) worker takes #17, starts
 ◄── 202 {"id":17}          (answers in microseconds)           the 10 s of real work
 connection free

 every 2 s:
 GET /report/status?id=17 ► read tracker row #17               updates tracker:
 ◄── {"progress":30}        (microseconds)                     progress 10%… 30%… 60%…

 GET /report/status?id=17 ►
 ◄── {"status":"done",                                          #17 finished,
      "result":"…"}                                             result saved
```

**(a) Task tracker:** a record per job: `id`, `status` (queued / running / done / failed), `progress`, `result`. Keep it in memory (a `HashMap` behind a `Mutex`) for simple cases, or in a **database table** when jobs must survive a restart or be visible to several servers.

**(b) Background workers:** a **fixed number** of threads that take jobs from a queue, do the real work, and update the tracker as they go. This number is a second, deliberate dam, sized for the resource the job uses: CPU cores for computation, or what the database or external API can handle.

**(c) Status endpoint plus polling:** the request that starts the job returns at once with the job id. The page then asks for the status every few seconds with a tiny, fast request.

```javascript
async function startReport() {
  const r = await fetch('/report/start', { method: 'POST' });
  const job = await r.json();
  if (!r.ok) { show(job.error); return; }              // 503: job queue full, try later
  const timer = setInterval(async () => {
    const s = await (await fetch('/report/status?id=' + job.id)).json();
    show(`${s.status} ${s.progress}% ${s.result}`);
    if (s.status === 'done' || s.status === 'failed') clearInterval(timer);
  }, 2000);
}
```

A complete, runnable version is in [`examples/background_jobs.rs`](../examples/background_jobs.rs) (`cargo run --example background_jobs`, then open `http://127.0.0.1:8086`). Its core:

```rust,ignore
const BACKGROUND_WORKERS: usize = 4;   // how many long jobs run at once: the second dam
const QUEUE_CAPACITY: usize = 100;     // how many may wait; beyond this, refuse with 503

fn start_report(ctx: &mut HttpContext) {
    let id = new_job_id();
    tracker_insert(id, Job { status: "queued", progress: 0, result: String::new() });
    if job_queue.try_send(id).is_ok() {
        ctx.response.status_code = 202;                       // accepted, work happens later
        ctx.response.write(format!(r#"{{"id":{id}}}"#));
    } else {
        ctx.response.status_code = 503;                       // job queue full: say so at once
        ctx.response.set_header("Retry-After", "30");
    }
}
```

### What this changes, and what it doesn't

The job **still takes 10 seconds**. Nothing makes real work faster. What changes:

| | Long work inside the request | Background job |
|---|---|---|
| HTTP worker held | 10 s | microseconds |
| Connection held | 10 s (or until the user gives up) | closed after a few ms |
| What the user sees | a spinner, no news | "queued", "running 30%", "done" |
| User refreshes | starts the work **again** (step ④ of the collapse loop) | just reads the status again |
| Other visitors | slower, workers are tied up | unaffected |
| How many run at once | up to 64, accidentally | exactly what you chose (`BACKGROUND_WORKERS`) |
| Overload | slow everywhere, then collapse | an immediate, honest "busy, try again" |

### Housekeeping

* Remove finished jobs from an in-memory tracker after a while (e.g. 10 minutes), or it grows forever.
* Let only the user who started a job read its status (check a session or user id).
* With a database tracker, a restarted server can resume or mark interrupted jobs as failed.

---

## 10. Questions that come up

### "If my handler waits for an external API, does it hold a worker?"

Yes. While your handler waits for the API to answer, that worker waits too: it's one of the 64. Ten handlers each waiting 3 seconds for an API hold ten workers for 3 seconds.

Would it help to free the worker while it waits (what asynchronous frameworks do)? It frees the *thread*, but the request still isn't done until the API answers. **The API doesn't answer sooner because your server waits more efficiently.** And if freed workers let more requests in, they all call the same API, which is now the flooded town downstream (section 7.2).

The useful fixes are the same as before: call the API less (cache its answers), call it from a background job with a small, fixed number of workers (so the API never sees more than, say, 4 calls at once), or raise `workers` if, and only if, the API can handle that many concurrent calls.

### "Do background jobs use up my 64 workers?"

**No.** Background workers are **separate threads you create** (in the example, 4 of them, started at program launch). The flow is:

1. An HTTP worker runs `start_report`: it records the job, puts its id on the queue and returns. Total time: microseconds. The HTTP worker immediately serves the next request.
2. A **background** thread takes the job from the queue and spends the 10 seconds on it.
3. Status checks are separate, tiny HTTP requests, each also taking microseconds of an HTTP worker's time.

```
threads in a running app with the background-jobs pattern

  1 acceptor  +  1 parking lot  +  64 HTTP workers  +  4 background workers
                                    ▲ short requests     ▲ long jobs
                                    │ only               │ only
```

One warning: don't start a **new** thread per job (`std::thread::spawn` inside the handler). That works for a few jobs, but under a flood it creates thousands of threads competing for the CPU: exactly the uncontrolled flood the dam was protecting you from, just moved to a different place. Use a fixed pool with a bounded queue, as in the example, and answer `503` when the queue is full.

### "Shouldn't I just use an async framework instead?"

Use one if your app relies heavily on **Server-Sent Events (SSE), WebSockets, or many simultaneous long-lived streams** (chat, live dashboards), or if it fans out I/O at very high concurrency. Each open SSE stream in rusthttp holds one of the HTTP workers until the stream closes, so an application built around thousands of concurrent SSE connections is the wrong fit for rusthttp and belongs on an async server.

For normal web requests and slow multi-step tasks (such as a database query, PDF generation, and cloud storage upload taking more than 5 seconds), good UX already pushes you to return `202` ("in progress") immediately and move the work to a background worker, even in an async framework. Once the HTTP layer only queues the job and answers short status polls, sync and async behave essentially the same: both finish the HTTP request in microseconds and free the worker right away.

Async makes *waiting* cheaper. It doesn't make *work* faster, and it doesn't come with a dam: without explicit limits, an async server lets the flood straight into your app. Whatever you use, the questions are the same: how long does the work take, what does it depend on, and where does the queue form when demand exceeds capacity?

---

## 11. Tuning cheat sheet

| Your situation | What to do |
|---|---|
| Normal website, fast handlers (< 100 ms) | defaults are fine |
| Many visitors keeping connections open | defaults are fine: idle connections wait in the parking lot |
| Handlers mostly *wait* (database, APIs) and those systems have spare capacity | raise `workers` (e.g. 128–256) |
| Handlers do heavy *CPU* work | more workers won't help (cores are the limit); move the work to a background job sized to the core count |
| A task takes more than 5–10 seconds | background job + status polling (section 9) |
| Behind nginx/IIS as a reverse proxy | defaults are fine; the proxy holds the browser connections |
| Want to cap total open connections lower | lower `max_connections`; excess gets `503` |
| Very many idle connections (10,000+) or long-lived streams | consider an `epoll`/IOCP event-loop server: the parking lot checks every parked socket on each wake-up, which suits hundreds to a few thousand |
| Need the simplest possible model | `park_idle_connections = false`: one worker per connection for its whole life |

---

[← Back to README](../README.md)
