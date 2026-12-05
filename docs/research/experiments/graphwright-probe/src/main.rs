use graphwright::graph::NodeOptions;
use graphwright::{Engine, ExecutionContext, GraphBuilder, ModelDefinition, Node, Param, Result};
use graphwright_session::{Session, Status, View};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc::{self, Receiver, Sender},
};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(5);
const MEASUREMENT_HOLD: Duration = Duration::from_millis(50);

struct Arrival(&'static str, u32, Sender<()>);

struct Gate {
    start: Instant,
    arrivals: Sender<Arrival>,
    cheap_calls: Arc<AtomicUsize>,
    reads: Arc<AtomicUsize>,
}

impl Gate {
    fn hold(&self, name: &'static str, input: u32) -> std::result::Result<u32, &'static str> {
        let (reply, release) = mpsc::channel();
        if name == "directory" {
            self.reads.fetch_add(1, Ordering::SeqCst);
        }
        trace(self.start, format_args!("{name}({input}) started"));
        self.arrivals
            .send(Arrival(name, input, reply))
            .map_err(|_| "closed")?;
        release
            .recv_timeout(TIMEOUT)
            .map_err(|_| "gate timed out")?;
        trace(self.start, format_args!("{name}({input}) completed"));
        Ok(input)
    }
}

struct Plan {
    budget: Param<u32>,
    code: Param<u32>,
    cheap: Node<u32>,
    directory: Node<u32>,
    report: Node<u32>,
    allocations: Vec<Node<u32>>,
}

impl ModelDefinition for Plan {
    type Config = usize;

    fn build(builder: &mut GraphBuilder, groups: usize) -> Result<Self> {
        let root = builder.root("plan", "Plan", "research@1")?;
        let budget = builder.param(&root, "budget", "budget", Some(100_u32), Default::default())?;
        let code = builder.param(&root, "code", "code", Some(1_u32), Default::default())?;
        let cheap = builder.reserve(&root, "a", "cheap", NodeOptions::new("cheap@1"))?;
        let directory =
            builder.reserve(&root, "b", "directory", NodeOptions::new("directory@1"))?;
        let report = builder.reserve(&root, "report", "report", NodeOptions::new("report@1"))?;
        let gate = builder.context().resource::<Gate>()?;
        let report_gate = gate.clone();
        let cheap_calls = gate.cheap_calls.clone();
        let start = gate.start;
        builder.define(cheap, (budget,), move |budget: &u32| {
            cheap_calls.fetch_add(1, Ordering::SeqCst);
            trace(start, format_args!("cheap({budget}) started"));
            let result = 3 * budget;
            trace(start, format_args!("cheap({budget}) completed"));
            result
        })?;
        builder.try_define(directory, (code,), move |code: &u32| {
            gate.hold("directory", *code)
        })?;
        builder.try_define(report, (cheap,), move |total: &u32| {
            report_gate.hold("report", *total)
        })?;
        let allocations = (0..groups)
            .map(|key| {
                let key = format!("group-{key}");
                let group = builder.module(&root, &key, &key, "group@1")?;
                builder.compute(
                    &group,
                    "allocation",
                    NodeOptions::new("allocation@1"),
                    (budget,),
                    |budget: &u32| budget * 8,
                )
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            budget,
            code,
            cheap,
            directory,
            report,
            allocations,
        })
    }
}

fn trace(start: Instant, message: impl std::fmt::Display) {
    println!("{:>8} µs  {message}", start.elapsed().as_micros());
}

fn await_view(
    session: &Session<Plan>,
    updates: &Receiver<()>,
    condition: impl Fn(&View<Plan>) -> bool,
) -> Arc<View<Plan>> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let view = session.view();
        if condition(&view) {
            return view;
        }
        updates
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("expected view was not published");
    }
}

fn arrival(reads: &Receiver<Arrival>, name: &str, input: u32) -> Sender<()> {
    let Arrival(actual, value, release) = reads.recv_timeout(TIMEOUT).expect("gated operation");
    assert_eq!((actual, value), (name, input));
    release
}

fn cheap_ready(view: &View<Plan>, value: u32) -> bool {
    matches!(view.result(view.model().cheap).unwrap().status, Status::Ready(got) if *got == value)
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let baseline = args.iter().any(|arg| arg == "--baseline");
    if args.iter().any(|arg| arg == "--large") {
        return large_collection(baseline);
    }
    let start = Instant::now();
    let (arrivals, reads) = mpsc::channel();
    let (notify, updates) = mpsc::channel();
    let cheap_calls = Arc::new(AtomicUsize::new(0));
    let read_count = Arc::new(AtomicUsize::new(0));
    let repaint_count = Arc::new(AtomicUsize::new(0));
    let record_events = Arc::new(AtomicBool::new(true));
    let gate = Gate {
        start,
        arrivals,
        cheap_calls: cheap_calls.clone(),
        reads: read_count.clone(),
    };
    let engine = Engine::with_context(ExecutionContext::new().with_resource(gate, "gate@1")?);
    let initial = engine.create::<Plan>(0)?;
    let session = Session::new(engine.clone(), initial.clone(), {
        let repaint_count = repaint_count.clone();
        let record_events = record_events.clone();
        move || {
            repaint_count.fetch_add(1, Ordering::SeqCst);
            if record_events.load(Ordering::SeqCst) {
                trace(start, "session wake / repaint request");
            }
            let _ = notify.send(());
        }
    })?;
    let view = session.view();
    let mut batch = view.demand();
    batch.request(view.model().cheap)?;
    batch.request(view.model().directory)?;
    trace(start, "enqueue cheap and directory");
    let enqueued = Instant::now();
    session.submit(batch)?;
    let release = arrival(&reads, "directory", 1);

    // Check an intermediate publication while the independent target is held.
    let held = if baseline {
        assert_eq!(cheap_calls.load(Ordering::SeqCst), 1);
        session.view()
    } else {
        await_view(&session, &updates, |view| cheap_ready(view, 300))
    };
    trace(
        start,
        format_args!(
            "cheap while directory held: {:?}",
            held.result(held.model().cheap)?.status
        ),
    );
    assert_eq!(
        matches!(held.result(held.model().cheap)?.status, Status::Running),
        baseline
    );
    let early = (!baseline).then(|| enqueued.elapsed());
    std::thread::sleep(MEASUREMENT_HOLD.saturating_sub(enqueued.elapsed()));
    release.send(()).unwrap();
    await_view(&session, &updates, |view| cheap_ready(view, 300));
    trace(
        start,
        format_args!(
            "same-batch time to cheap publication: {} µs",
            early.unwrap_or_else(|| enqueued.elapsed()).as_micros()
        ),
    );
    let ready = await_view(&session, &updates, |view| {
        matches!(
            view.result(view.model().directory).unwrap().status,
            Status::Ready(&1)
        )
    });
    trace(start, "directory and cheap published");
    session.edit(ready.token(), |tx| tx.set(ready.model().budget, 110))?;
    let changed = session.view();
    let result = changed.result(changed.model().directory)?;
    trace(
        start,
        format_args!(
            "directory immediately after budget edit: {:?}",
            result.status
        ),
    );
    assert_eq!(matches!(result.status, Status::Missing), baseline);
    assert_eq!(result.outdated.map(|old| *old.value), baseline.then_some(1));
    let mut pending = changed.demand();
    pending.request(changed.model().directory)?;
    session.submit(pending)?;
    await_view(&session, &updates, |view| {
        matches!(
            view.result(view.model().directory).unwrap().status,
            Status::Ready(&1)
        )
    });
    assert!(
        reads.try_recv().is_err(),
        "normal edit reused directory after transient demotion"
    );

    record_events.store(false, Ordering::SeqCst);
    let mut edits = Vec::new();
    let mut demotions = 0;
    for budget in 200..328 {
        let view = session.view();
        let before = Instant::now();
        session.edit(view.token(), |tx| tx.set(view.model().budget, budget))?;
        edits.push(before.elapsed());
        let changed = session.view();
        if matches!(
            changed.result(changed.model().directory)?.status,
            Status::Missing
        ) {
            demotions += 1;
        }
        let mut demand = changed.demand();
        demand.request(changed.model().directory)?;
        session.submit(demand)?;
        await_view(&session, &updates, |view| {
            matches!(
                view.result(view.model().directory).unwrap().status,
                Status::Ready(&1)
            )
        });
    }
    record_events.store(true, Ordering::SeqCst);
    edits.sort_unstable();
    trace(
        start,
        format_args!(
            "128 budget edits, {} directory demotions, p50 {:.1} µs, p95 {:.1} µs",
            demotions,
            edits[64].as_secs_f64() * 1e6,
            edits[121].as_secs_f64() * 1e6,
        ),
    );
    assert_eq!(demotions, if baseline { 128 } else { 0 });
    assert_eq!(read_count.load(Ordering::SeqCst), 1);

    // A held request becomes obsolete following two budget-only commits.
    let reused = session.view();
    session.edit(reused.token(), |tx| tx.set(reused.model().code, 2))?;
    let view = session.view();
    let mut old = view.demand();
    old.request(view.model().directory)?;
    session.submit(old)?;
    let release = arrival(&reads, "directory", 2);
    for budget in [120, 130] {
        let view = session.view();
        session.edit(view.token(), |tx| tx.set(view.model().budget, budget))?;
    }
    let view = session.view();
    let mut current = view.demand();
    current.request(view.model().directory)?;
    current.request(view.model().cheap)?;
    trace(
        start,
        "enqueue cheap and directory in current view while old directory is held",
    );
    session.submit(current)?;
    if baseline {
        assert!(matches!(
            session.view().result(view.model().cheap)?.status,
            Status::Waiting
        ));
    } else {
        await_view(&session, &updates, |view| cheap_ready(view, 390));
    }
    release.send(()).unwrap();
    // Same inputs at the remote node, but the session reset its worker cache.
    if baseline {
        arrival(&reads, "directory", 2).send(()).unwrap();
    }
    let current = await_view(&session, &updates, |view| {
        matches!(
            view.result(view.model().directory).unwrap().status,
            Status::Ready(&2)
        )
    });
    assert!(matches!(
        current.result(current.model().cheap)?.status,
        Status::Ready(&390)
    ));
    trace(start, "current directory and cheap published");

    // Change the budget and force a new directory read, then add a cheap
    // request while this same scenario's lookup owns a worker.
    session.edit(current.token(), |tx| {
        tx.set(current.model().budget, 135)?;
        tx.invalidate(current.model().directory)
    })?;
    let view = session.view();
    let mut first = view.demand();
    first.request(view.model().directory)?;
    trace(start, "enqueue directory only");
    session.submit(first)?;
    let release = arrival(&reads, "directory", 2);
    let mut later = view.demand();
    later.request(view.model().cheap)?;
    trace(start, "enqueue cheap after directory started in same view");
    let enqueued = Instant::now();
    session.submit(later)?;
    let held = if baseline {
        session.view()
    } else {
        await_view(&session, &updates, |view| cheap_ready(view, 405))
    };
    trace(
        start,
        format_args!(
            "later cheap while held: {:?}",
            held.result(held.model().cheap)?.status
        ),
    );
    assert_eq!(
        matches!(held.result(held.model().cheap)?.status, Status::Waiting),
        baseline
    );
    let early = (!baseline).then(|| enqueued.elapsed());
    std::thread::sleep(MEASUREMENT_HOLD.saturating_sub(enqueued.elapsed()));
    release.send(()).unwrap();
    let current = await_view(&session, &updates, |view| {
        matches!(
            view.result(view.model().cheap).unwrap().status,
            Status::Ready(&405)
        )
    });
    trace(
        start,
        format_args!(
            "later time to cheap publication: {} µs",
            early.unwrap_or_else(|| enqueued.elapsed()).as_micros()
        ),
    );

    // Explicit historical report via the existing headless API and an app-owned thread.
    let target = initial.model().report;
    let runner = std::thread::spawn(move || engine.evaluate(&initial, target));
    let release = arrival(&reads, "report", 300);
    session.edit(current.token(), |tx| tx.set(current.model().budget, 140))?;
    release.send(()).unwrap();
    let completed = runner.join().unwrap()?;
    assert_eq!(*completed.get(target)?, 300);
    let live = session.view();
    assert_eq!(*live.get(live.model().budget)?, 140);
    trace(
        start,
        format_args!(
            "directory reads: {}, cheap calls: {}, repaint requests: {}",
            read_count.load(Ordering::SeqCst),
            cheap_calls.load(Ordering::SeqCst),
            repaint_count.load(Ordering::SeqCst)
        ),
    );
    assert_eq!(
        read_count.load(Ordering::SeqCst),
        if baseline { 4 } else { 3 }
    );
    #[cfg(feature = "scheduler-stats")]
    println!("{:?}", session.scheduler_stats());
    println!(
        "Graphwright {} assertions passed.",
        if baseline { "baseline" } else { "responsive" }
    );
    Ok(())
}

fn large_collection(baseline: bool) -> Result<()> {
    let (arrivals, _reads) = mpsc::channel();
    let (notify, updates) = mpsc::channel();
    let gate = Gate {
        start: Instant::now(),
        arrivals,
        cheap_calls: Arc::default(),
        reads: Arc::default(),
    };
    let engine = Engine::with_context(ExecutionContext::new().with_resource(gate, "gate@1")?);
    let scenario = engine.create::<Plan>(512)?;
    let session = Session::new(engine, scenario, move || {
        let _ = notify.send(());
    })?;
    let settle = || -> Result<()> {
        let limit = Instant::now() + TIMEOUT;
        loop {
            let view = session.view();
            if view
                .model()
                .allocations
                .iter()
                .all(|node| matches!(view.result(*node).unwrap().status, Status::Ready(&800)))
            {
                return Ok(());
            }
            let mut demand = view.demand();
            for node in &view.model().allocations {
                demand.request(*node)?;
            }
            session.submit(demand)?;
            updates
                .recv_timeout(limit.saturating_duration_since(Instant::now()))
                .expect("allocation results");
        }
    };
    settle()?;
    let mut edits = Vec::new();
    for code in 2..34 {
        let before = session.view();
        let start = Instant::now();
        session.edit(before.token(), |tx| tx.set(before.model().code, code))?;
        edits.push(start.elapsed());
        let after = session.view();
        assert_eq!(
            matches!(
                after.result(after.model().allocations[0])?.status,
                Status::Ready(&800)
            ),
            !baseline
        );
        settle()?;
    }
    edits.sort_unstable();
    println!(
        "512 group allocations across 32 unrelated commits: p50 {:.3} ms, p95 {:.3} ms",
        edits[16].as_secs_f64() * 1000.0,
        edits[30].as_secs_f64() * 1000.0
    );
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status
            .lines()
            .filter(|line| line.starts_with("VmRSS:") || line.starts_with("VmHWM:"))
        {
            println!("{line}");
        }
    }
    #[cfg(feature = "scheduler-stats")]
    println!("{:?}", session.scheduler_stats());
    Ok(())
}
