//! What a worker tool's handler may do with Control's state, as its type.
//! The kind decides how long the state lock is held, so a handler cannot
//! choose: a `Pure` handler never sees state, a `Read` handler sees it only
//! through `&State` and builds its reply from an owned copy after release,
//! a `Write` handler mutates under the lock and stages its checkpoint
//! there, and its reply leaves once the checkpoint is durable, and `External` and `Family` handlers work
//! (containers, network, waits) only after the lock is released.
use super::authority::Caller;
use crate::store::{Guard, Store};
use crate::{State, tool_registry::AttemptTools};
use control_effect::spawn::{Spawner, Start};
use serde_json::Value;
use std::{borrow::Cow, path::Path};

/// A tool result and the concurrent work its call asks for, which the
/// dispatcher starts once the reply has left.
pub(super) type Reply = (Value, Vec<Start>);
/// A refusal the model reads as a failed tool result.
pub(super) type Refusal = Cow<'static, str>;
/// The stage a write persists through.
pub(super) type Save<'a, 'b> = &'a mut crate::store::Stage<'b>;
pub(super) type Shared = Store;

/// One `tools/call` request after the protocol and authority checks. It
/// borrows the request, never the state, so later steps may keep it.
pub(super) struct Call<'a> {
    /// The whole mailbox envelope, for brokers that read it themselves.
    pub envelope: &'a Value,
    pub name: &'a str,
    pub arguments: &'a Value,
    /// The delivery's idempotency nonce, when it has one.
    pub nonce: Option<&'a str>,
    /// The mailbox's workspace, already checked to be the attempt's.
    pub workspace: Option<&'a Path>,
    /// The clock reading the call is answered at.
    pub now: crate::design::UnixSeconds,
    /// Only for work the call waits on (a bounded lookup, a child's pipe
    /// readers); other concurrent work leaves as the reply's starts.
    pub spawner: &'a Spawner,
}
impl<'a> Call<'a> {
    pub(super) fn of(
        envelope: &'a Value,
        workspace: Option<&'a Path>,
        now: crate::design::UnixSeconds,
        spawner: &'a Spawner,
    ) -> Self {
        let params = &envelope["request"]["params"];
        Self {
            envelope,
            name: params["name"].as_str().unwrap_or(""),
            arguments: &params["arguments"],
            nonce: envelope["nonce"].as_str(),
            workspace,
            now,
            spawner,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Handler {
    /// Needs no state, only the server's integrations; runs after the lock is released.
    Pure(fn(&crate::integrations::Integrations, &Call<'_>) -> Value),
    /// Copies a view in one critical section; the reply is built after release.
    Read(&'static dyn ReadTool),
    /// Changes state and stages its checkpoint under the lock (`Save`);
    /// the reply leaves once the checkpoint is durable.
    Write(fn(&mut State, &Caller<'_>, &Call<'_>, Save<'_, '_>) -> Value),
    /// Prepares an owned plan under the lock, then works without it.
    External(&'static dyn ExternalTool),
    /// A family behind the `AttemptTools` host interface, which takes the
    /// lock itself when it needs it.
    Family(&'static dyn AttemptTools),
}
impl Handler {
    /// Answers `call` with a tool result, releasing `state` as the kind
    /// requires. The guard is moved in so no caller can keep it.
    pub(super) fn answer(
        &self,
        state: Guard<'_>,
        shared: &Shared,
        caller: &Caller<'_>,
        call: &Call<'_>,
        submit: impl FnMut(&mut State, crate::store::Staging) -> std::io::Result<crate::storage::Saving>,
    ) -> Reply {
        match self {
            Handler::Pure(run) => {
                drop(state);
                (run(shared.integrations(), call), Vec::new())
            }
            Handler::Read(tool) => (tool.answer(state, caller, call), Vec::new()),
            Handler::Write(apply) => (
                shared
                    .staged_in(state, |state, stage| apply(state, caller, call, stage), submit)
                    .wait()
                    .unwrap_or_else(|unsaved| control_mcp::failure(&unsaved.to_string())),
                Vec::new(),
            ),
            Handler::External(tool) => tool.answer(state, shared, caller, call),
            Handler::Family(tools) => {
                let generation = caller.generation(&state).unwrap_or_default().to_owned();
                drop(state);
                let host = crate::tool_registry::LocalHost(shared);
                let cx = crate::tool_registry::AttemptCall {
                    attempt: crate::tool_registry::AttemptRef {
                        run: caller.id(),
                        generation: &generation,
                        nonce: call.nonce.unwrap_or(""),
                    },
                    host: &host,
                    spawner: call.spawner,
                    now: call.now,
                };
                let answer = tools.call(&cx, call.name, call.arguments);
                (crate::toolbox::result(answer.result), answer.starts)
            }
        }
    }
}

mod sealed {
    pub trait Sealed {}
}
/// Implemented only by [`Read`]: the release between view and reply is its.
pub(super) trait ReadTool: sealed::Sealed + Sync {
    fn answer(&self, state: Guard<'_>, caller: &Caller<'_>, call: &Call<'_>) -> Value;
}
/// Implemented only by [`External`].
pub(super) trait ExternalTool: sealed::Sealed + Sync {
    fn answer(&self, state: Guard<'_>, shared: &Shared, caller: &Caller<'_>, call: &Call<'_>) -> Reply;
}

/// `view` reads under the lock; `reply` gets only that `'static` copy, so
/// it cannot borrow state, and runs after release.
pub(super) struct Read<V: 'static> {
    pub view: fn(&State, &Caller<'_>, &Call<'_>) -> V,
    pub reply: fn(V) -> Value,
}
impl<V: 'static> sealed::Sealed for Read<V> {}
impl<V: 'static> ReadTool for Read<V> {
    fn answer(&self, state: Guard<'_>, caller: &Caller<'_>, call: &Call<'_>) -> Value {
        let view = (self.view)(&state, caller, call);
        drop(state);
        (self.reply)(view)
    }
}

/// `prepare` checks and parses under the lock into an owned plan; `run`
/// gets the plan and the shared handle after release. A refusal from
/// `prepare` ends the call. `R` is what `run` answers: a tool result, or a
/// [`Reply`] when the call starts work.
pub(super) struct External<P: 'static, R: 'static = Value> {
    pub prepare: fn(&State, &Caller<'_>, &Call<'_>) -> Result<P, Refusal>,
    pub run: fn(P, &Shared, &Call<'_>) -> R,
}
impl<P: 'static, R: 'static> External<P, R> {
    fn answered(&self, state: Guard<'_>, shared: &Shared, caller: &Caller<'_>, call: &Call<'_>) -> Result<R, Refusal> {
        let plan = (self.prepare)(&state, caller, call);
        drop(state);
        plan.map(|plan| (self.run)(plan, shared, call))
    }
}
impl<P: 'static, R: 'static> sealed::Sealed for External<P, R> {}
impl<P: 'static> ExternalTool for External<P> {
    fn answer(&self, state: Guard<'_>, shared: &Shared, caller: &Caller<'_>, call: &Call<'_>) -> Reply {
        let value = self
            .answered(state, shared, caller, call)
            .unwrap_or_else(|refusal| control_mcp::failure(&refusal));
        (value, Vec::new())
    }
}
impl<P: 'static> ExternalTool for External<P, Reply> {
    fn answer(&self, state: Guard<'_>, shared: &Shared, caller: &Caller<'_>, call: &Call<'_>) -> Reply {
        self.answered(state, shared, caller, call)
            .unwrap_or_else(|refusal| (control_mcp::failure(&refusal), Vec::new()))
    }
}
