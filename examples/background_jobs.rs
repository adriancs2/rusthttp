//! Long work as a background job: start it, poll its progress, read the result.
//!
//!     cargo run --example background_jobs
//!     open http://127.0.0.1:8086
//!
//! Three layers:
//!   (a) a task tracker: job id -> status/progress/result, kept in memory here
//!       (use a database table instead when jobs must survive a restart);
//!   (b) a fixed pool of background workers that do the real work and update the tracker;
//!   (c) two small endpoints: POST /report/start (returns an id at once) and
//!       GET /report/status?id=N (the page polls it every 2 seconds).
//!
//! The HTTP worker that receives "start" only records the job and returns in microseconds,
//! so none of rusthttp's request workers is ever held by the 10 seconds of work.

use rusthttp::{HttpContext, HttpServer, ServerOptions};
use std::collections::HashMap;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

/// How many long jobs run at the same time. This is the dam in front of the CPU, the
/// database or the external API that the job uses.
const BACKGROUND_WORKERS: usize = 4;
/// How many jobs may wait for a background worker. Beyond this, "start" answers 503.
const QUEUE_CAPACITY: usize = 100;

// ---- (a) the task tracker --------------------------------------------------------------

#[derive(Clone)]
struct Job {
    status: &'static str, // queued | running | done
    progress: u8,         // 0..=100
    result: String,
}

struct Jobs {
    next_id: Mutex<u64>,
    table: Mutex<HashMap<u64, Job>>,
    queue: SyncSender<u64>,
}

static JOBS: OnceLock<Jobs> = OnceLock::new();

fn jobs() -> &'static Jobs {
    JOBS.get().expect("background workers not started")
}

fn update(id: u64, f: impl FnOnce(&mut Job)) {
    if let Some(job) = jobs().table.lock().unwrap().get_mut(&id) {
        f(job);
    }
}

// ---- (b) the background workers --------------------------------------------------------

fn start_background_workers() {
    let (queue, rx) = sync_channel::<u64>(QUEUE_CAPACITY);
    let _ = JOBS.set(Jobs {
        next_id: Mutex::new(0),
        table: Mutex::new(HashMap::new()),
        queue,
    });
    let rx: Arc<Mutex<Receiver<u64>>> = Arc::new(Mutex::new(rx));
    for _ in 0..BACKGROUND_WORKERS {
        let rx = Arc::clone(&rx);
        thread::spawn(move || loop {
            let next = rx.lock().unwrap().recv();
            match next {
                Ok(id) => run_job(id),
                Err(_) => return,
            }
        });
    }
}

/// The real work: 10 steps of 1 second. Replace with the actual computation or API calls.
fn run_job(id: u64) {
    update(id, |j| j.status = "running");
    for step in 1..=10u8 {
        thread::sleep(Duration::from_secs(1));
        update(id, |j| j.progress = step * 10);
    }
    update(id, |j| {
        j.status = "done";
        j.result = format!("Report #{id} is ready.");
    });
}

// ---- (c) the endpoints -----------------------------------------------------------------

fn main() -> std::io::Result<()> {
    start_background_workers();
    let server = HttpServer::bind(ServerOptions::new("127.0.0.1:8086"))?;
    println!("Background jobs → http://{}", server.local_addrs()[0]);
    server.run(route)
}

fn route(ctx: &mut HttpContext) {
    match ctx.request.path().as_str() {
        "/" => ctx.response.write(PAGE),
        "/report/start" => start_report(ctx),
        "/report/status" => report_status(ctx),
        _ => {
            ctx.response.status_code = 404;
            ctx.response.write("Not found");
        }
    }
}

/// Records the job, queues it, and answers at once with its id.
fn start_report(ctx: &mut HttpContext) {
    ctx.response.content_type = "application/json".to_string();
    if !ctx.request.is_post() {
        ctx.response.status_code = 405;
        ctx.response.write(r#"{"error":"use POST"}"#);
        return;
    }
    let id = {
        let mut n = jobs().next_id.lock().unwrap();
        *n += 1;
        *n
    };
    let job = Job { status: "queued", progress: 0, result: String::new() };
    jobs().table.lock().unwrap().insert(id, job);

    if jobs().queue.try_send(id).is_ok() {
        ctx.response.status_code = 202; // Accepted: the work happens later
        ctx.response.write(format!(r#"{{"id":{id},"status":"queued"}}"#));
    } else {
        // The job queue is full: refuse quickly instead of letting work pile up.
        jobs().table.lock().unwrap().remove(&id);
        ctx.response.status_code = 503;
        ctx.response.set_header("Retry-After", "30");
        ctx.response.write(r#"{"error":"Busy, please try again in a moment."}"#);
    }
}

/// Answers in microseconds: just reads the tracker.
fn report_status(ctx: &mut HttpContext) {
    ctx.response.content_type = "application/json".to_string();
    ctx.response.cache_control = Some("no-store".to_string());
    let id: u64 = ctx.request.query_string()["id"].parse().unwrap_or(0);
    let job = jobs().table.lock().unwrap().get(&id).cloned();
    match job {
        Some(j) => ctx.response.write(format!(
            r#"{{"id":{id},"status":"{}","progress":{},"result":"{}"}}"#,
            j.status, j.progress, j.result
        )),
        None => {
            ctx.response.status_code = 404;
            ctx.response.write(r#"{"error":"no such job"}"#);
        }
    }
}

const PAGE: &str = r#"<!DOCTYPE html>
<html><head><meta charset="utf-8"><title>Background jobs</title></head>
<body style="font-family:sans-serif;max-width:640px;margin:2em auto">
<h1>Generate a report (10 seconds of work)</h1>
<button onclick="startReport()">Start</button>
<p id="out">Not started.</p>
<script>
async function startReport() {
  const r = await fetch('/report/start', { method: 'POST' });
  const job = await r.json();
  if (!r.ok) { out.textContent = job.error; return; }
  out.textContent = 'Queued as job #' + job.id;
  const timer = setInterval(async () => {
    const s = await (await fetch('/report/status?id=' + job.id)).json();
    out.textContent = `#${s.id}: ${s.status} ${s.progress}% ${s.result}`;
    if (s.status === 'done') clearInterval(timer);
  }, 2000);
}
</script>
</body></html>"#;
