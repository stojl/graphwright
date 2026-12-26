//! Evaluation on several threads. The calling thread owns all bookkeeping and
//! hands independent operations to workers, so results and evidence match a
//! sequential run.

use super::{Computed, Resolution, Run, compute};
use crate::{engine::cache::CacheKey, graph::Computation, value::Erased};
use std::{
    any::Any,
    num::NonZeroUsize,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

struct Task {
    index: u32,
    branch: Option<u32>,
    key: Arc<CacheKey>,
}

struct Job<'a> {
    task: Task,
    operation: &'a Computation,
    arguments: Vec<Erased>,
}

impl Job<'_> {
    fn run(self) -> Finished {
        let arguments: Vec<_> = self.arguments.iter().collect();
        let started = Instant::now();
        let result = compute(self.operation, &arguments);
        (self.task, result, started.elapsed())
    }
}

type Finished = (Task, Computed, Duration);
type Batch<T> = Vec<T>;

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Unseen,
    Select,
    Apply(Option<u32>),
}

/// What each demanded node still waits for.
struct Schedule {
    stages: Vec<Stage>,
    missing: Vec<u32>,
    waiters: Vec<Vec<u32>>,
    ready: Vec<u32>,
    pending: Vec<Task>,
}

impl Run<'_> {
    pub(super) fn demand_parallel(&mut self, targets: &[u32], workers: NonZeroUsize) {
        let graph = self.graph;
        let nodes = graph.order().len();
        let mut schedule = Schedule {
            stages: vec![Stage::Unseen; nodes],
            missing: vec![0; nodes],
            waiters: vec![Vec::new(); nodes],
            ready: Vec::new(),
            pending: Vec::new(),
        };
        self.discover(&mut schedule, targets.iter().rev().copied().collect());
        thread::scope(|scope| {
            let (jobs, queue) = mpsc::channel::<Batch<Job<'_>>>();
            let queue = Arc::new(Mutex::new(queue));
            let (results, finished) = mpsc::channel();
            let mut spawned = 0;
            let mut active = 0;
            loop {
                self.advance(&mut schedule);
                let inline = active == 0 && schedule.pending.len() == 1;
                let batch = schedule
                    .pending
                    .len()
                    .div_ceil(workers.get().saturating_mul(4))
                    .max(1);
                let mut tasks = std::mem::take(&mut schedule.pending)
                    .into_iter()
                    .map(|task| Job {
                        operation: graph
                            .node_at(task.index)
                            .operation
                            .as_ref()
                            .expect("computed node"),
                        arguments: graph
                            .node_at(task.index)
                            .operands(task.branch)
                            .map(|index| self.value(index).clone())
                            .collect(),
                        task,
                    })
                    .peekable();
                let mut done = Vec::new();
                while tasks.peek().is_some() {
                    let jobs_in_batch: Batch<_> = tasks.by_ref().take(batch).collect();
                    // Grow the pool with the available parallelism. A chain
                    // of operations stays on this thread.
                    if !inline && spawned < workers.get() && spawned <= active {
                        let worker = {
                            let queue = queue.clone();
                            let results = results.clone();
                            move || work(&queue, &results)
                        };
                        if thread::Builder::new().spawn_scoped(scope, worker).is_ok() {
                            spawned += 1;
                        }
                    }
                    if inline || spawned == 0 {
                        done.extend(jobs_in_batch.into_iter().map(Job::run));
                    } else {
                        jobs.send(jobs_in_batch)
                            .expect("the queue outlives its senders");
                        active += 1;
                    }
                }
                if done.is_empty() {
                    if active == 0 {
                        break;
                    }
                    let first = finished.recv().expect("this thread holds a sender");
                    for batch in std::iter::once(first).chain(finished.try_iter()) {
                        active -= 1;
                        done.extend(batch.unwrap_or_else(|panic| resume_unwind(panic)));
                    }
                }
                for (Task { index, branch, key }, result, duration) in done {
                    let step = self.computed(index, branch, key, result, duration, None);
                    self.finish(step);
                    schedule.release(index);
                }
            }
        });
    }

    /// Start waiting for every node on the stack and its known dependencies.
    fn discover(&mut self, schedule: &mut Schedule, mut stack: Vec<u32>) {
        while let Some(index) = stack.pop() {
            if schedule.stages[index as usize] != Stage::Unseen || self.visit(index).is_some() {
                continue;
            }
            if let Some(source) = self.source(index) {
                self.finish(source);
                schedule.release(index);
                continue;
            }
            let node = self.graph.node_at(index);
            let (stage, dependencies) = if node.is_conditional() {
                (Stage::Select, &node.arguments[..1])
            } else {
                (Stage::Apply(None), &node.arguments[..])
            };
            schedule.stages[index as usize] = stage;
            for &dependency in dependencies {
                self.wait(schedule, index, dependency);
            }
            if schedule.missing[index as usize] == 0 {
                schedule.ready.push(index);
            }
            stack.extend(dependencies.iter().rev());
        }
    }

    fn wait(&self, schedule: &mut Schedule, index: u32, dependency: u32) {
        if self.visit(dependency).is_none() {
            schedule.waiters[dependency as usize].push(index);
            schedule.missing[index as usize] += 1;
        }
    }

    /// Finish every ready node that needs no operation and collect the rest.
    fn advance(&mut self, schedule: &mut Schedule) {
        while let Some(index) = schedule.ready.pop() {
            let step = match schedule.stages[index as usize] {
                Stage::Unseen => unreachable!("ready nodes are demanded"),
                Stage::Select => match self.select(index) {
                    Ok(arm) => {
                        schedule.stages[index as usize] = Stage::Apply(Some(arm));
                        let chosen = self.graph.node_at(index).arguments[arm as usize + 1];
                        self.wait(schedule, index, chosen);
                        if schedule.missing[index as usize] == 0 {
                            schedule.ready.push(index);
                        } else {
                            self.discover(schedule, vec![chosen]);
                        }
                        continue;
                    }
                    Err(visit) => (visit, None),
                },
                Stage::Apply(branch) => match self.resolve(index, branch) {
                    Resolution::Done(step) => step,
                    Resolution::Compute(key) => {
                        schedule.pending.push(Task { index, branch, key });
                        continue;
                    }
                },
            };
            self.finish(step);
            schedule.release(index);
        }
    }
}

impl Schedule {
    fn release(&mut self, index: u32) {
        for waiter in std::mem::take(&mut self.waiters[index as usize]) {
            let missing = &mut self.missing[waiter as usize];
            *missing -= 1;
            if *missing == 0 {
                self.ready.push(waiter);
            }
        }
    }
}

type Outcome = std::result::Result<Batch<Finished>, Box<dyn Any + Send>>;

fn work(queue: &Mutex<mpsc::Receiver<Batch<Job<'_>>>>, results: &mpsc::Sender<Outcome>) {
    loop {
        // Waiting under the lock is fine: only idle workers contend for it.
        let batch = queue.lock().expect("no worker panics here").recv();
        let Ok(batch) = batch else { return };
        let run = || batch.into_iter().map(Job::run).collect();
        if results.send(catch_unwind(AssertUnwindSafe(run))).is_err() {
            return;
        }
    }
}
