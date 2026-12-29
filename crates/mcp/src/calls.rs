//! The calls of tools that have no answer yet

use crate::{
    About, Call, Form, Output, Problem, Stop, Tools, describe_outcome, lock,
    message::INTERNAL_ERROR,
};
use serde_json::Value;
use std::{
    collections::VecDeque,
    sync::{Condvar, Mutex, PoisonError},
    time::Duration,
};

pub enum Refused {
    SameId,
    TooMany,
    Ended,
}

struct Job {
    id: Value,
    form: Form,
    call: Call,
}

#[derive(Default)]
struct State {
    waiting: VecDeque<Job>,
    running: Option<(Value, Stop)>,
    /// Nothing more happens.
    is_ended: bool,
}

#[derive(Default)]
pub struct Calls {
    state: Mutex<State>,
    changed: Condvar,
}

impl Calls {
    pub fn add(&self, id: &Value, form: Form, call: Call) -> Result<(), Refused> {
        let mut state = lock(&self.state);
        if state.is_ended {
            return Err(Refused::Ended);
        }
        let is_running = state.running.as_ref().is_some_and(|(own, _)| own == id);
        if is_running || state.waiting.iter().any(|job| job.id == *id) {
            return Err(Refused::SameId);
        }
        if state.waiting.len() >= crate::MAX_WAITING {
            return Err(Refused::TooMany);
        }
        let id = id.clone();
        state.waiting.push_back(Job { id, form, call });
        self.changed.notify_all();
        Ok(())
    }

    /// Nobody gets an answer to it, unless it is on its way already.
    pub fn cancel(&self, id: &Value) {
        let mut state = lock(&self.state);
        state.waiting.retain(|job| job.id != *id);
        if let Some((own, stop)) = &state.running
            && own == id
        {
            stop.set();
        }
    }

    /// Drops what waits, and gives what runs a moment to stop.
    pub fn end(&self, time: Duration) {
        let mut state = lock(&self.state);
        state.is_ended = true;
        state.waiting.clear();
        if let Some((_, stop)) = &state.running {
            stop.set();
        }
        self.changed.notify_all();
        let runs = |state: &mut State| state.running.is_some();
        drop(self.changed.wait_timeout_while(state, time, runs));
    }

    /// Does all calls until the end.
    pub fn work(&self, mut tools: impl Tools, about: &About, output: &Output) {
        let last = Last {
            calls: self,
            output,
        };
        while let Some(Job { id, form, call }) = self.next() {
            let stop = call.stop.clone();
            let outcome = tools.call(call);
            // Before the answer: whoever has it may use the id again.
            self.finish();
            if stop.is_set() {
                continue;
            }
            let result = form.complete(describe_outcome(&outcome), about);
            if output.result(&id, &result).is_err() {
                break;
            }
        }
        drop(last);
    }

    fn next(&self) -> Option<Job> {
        let is_idle = |state: &mut State| state.waiting.is_empty() && !state.is_ended;
        let state = self.changed.wait_while(lock(&self.state), is_idle);
        let mut state = state.unwrap_or_else(PoisonError::into_inner);
        let job = state.waiting.pop_front()?;
        state.running = Some((job.id.clone(), job.call.stop.clone()));
        Some(job)
    }

    fn finish(&self) {
        lock(&self.state).running = None;
        self.changed.notify_all();
    }
}

/// Also comes if a tool panics: then somebody still waits, and nobody else does
/// calls.
struct Last<'a> {
    calls: &'a Calls,
    output: &'a Output,
}

impl Drop for Last<'_> {
    fn drop(&mut self) {
        let mut state = lock(&self.calls.state);
        state.is_ended = true;
        let waiting = state.waiting.drain(..).map(|job| job.id);
        let mut left: Vec<_> = waiting.collect();
        left.extend(state.running.take().map(|(id, _)| id));
        drop(state);
        self.calls.changed.notify_all();
        for id in left {
            let problem = Problem::new(INTERNAL_ERROR, "the server has a fault");
            // The connection ends with the next message anyway.
            _ = self.output.problem(problem.with_id(id));
        }
    }
}
