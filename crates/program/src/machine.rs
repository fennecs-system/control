//! Pure deterministic [`control_effect::machine::Machine`] reducer driving a
//! validated [`Program`] port graph.
//!
//! Zero clocks, zero I/O, zero locks: events go in, stamped [`Planned`]
//! [`Effect`]s come out.

use crate::ir::{Edge, LambdaRuntime, NodeId, NodeKind, Program, Verdict};
use crate::validate::{ValidationError, boundary_inputs, boundary_outputs, validate_program, validate_splice};
use control_effect::machine::{Durability, Machine, Now, Planned, Stamp};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Deterministic content-addressed cache key combining a logical `cache_key`
/// with canonical JSON serialization of the node's input value.
pub fn content_cache_key(cache_key: &str, input: &Value) -> String {
    let canonical = serde_json::to_string(input).unwrap_or_else(|_| "null".to_owned());
    format!("{cache_key}:{canonical}")
}

/// Overall execution status of a [`ProgramMachine`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgramStatus {
    #[default]
    Idle,
    Running,
    Completed,
    Failed,
    Cancelled,
}

/// Per-node lifecycle status inside [`ProgramState`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeStatus {
    #[default]
    Pending,
    Queued,
    Active,
    Completed,
    Failed,
    Cancelled,
}

/// Cached result for content-addressed `Dup` / `Turn` memoization.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MemoEntry {
    pub value: Value,
    pub verdict: Verdict,
}

/// Iteration progress for a bounded [`NodeKind::Unfold`] node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnfoldProgress {
    pub steps: u32,
    pub max_steps: u32,
}

/// Serializable runtime state of a [`ProgramMachine`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProgramState {
    pub status: ProgramStatus,
    pub generation: u64,
    pub revision: u64,
    pub last_timestamp_ms: u64,
    /// Monotonic counter issuing a unique `dispatch_id` for every emitted [`Effect::DispatchTurn`] or [`Effect::DispatchLambda`].
    pub next_dispatch_id: u64,
    pub turns_dispatched: u32,
    #[serde(default)]
    pub lambdas_dispatched: u32,
    pub ganglion_ticks: u64,
    pub splices_performed: u16,
    pub cache_hits: u64,
    pub node_status: BTreeMap<NodeId, NodeStatus>,
    /// Active dispatch fence per currently running `Turn` node (`node -> dispatch_id`).
    pub active_turn_dispatches: BTreeMap<NodeId, u64>,
    /// Active dispatch fence per currently running `Lambda` node (`node -> dispatch_id`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub active_lambda_dispatches: BTreeMap<NodeId, u64>,
    /// Buffered inputs per node, keyed by input port name -> `(value, verdict)`.
    pub port_inputs: BTreeMap<NodeId, BTreeMap<String, (Value, Verdict)>>,
    /// Saved activation `(input, verdict)` for an active `SpliceSlot` (e.g., an active `Unfold` body).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pending_slot_activations: BTreeMap<NodeId, (Value, Verdict)>,
    /// Buffered fan-in arrivals for [`NodeKind::Join`] nodes (supports multi-edge fan-in on one port).
    pub join_arrivals: BTreeMap<NodeId, Vec<(String, Value, Verdict)>>,
    /// Latest output produced by each completed node.
    pub outputs: BTreeMap<NodeId, Value>,
    /// Terminal outputs emitted via [`Effect::EmitOutput`].
    pub terminal_outputs: BTreeMap<NodeId, Value>,
    /// Bounded loop progress keyed by [`NodeKind::Unfold`] node ID.
    pub unfolds: BTreeMap<NodeId, UnfoldProgress>,
    /// Content-addressed memo table (`content_cache_key -> MemoEntry`).
    pub memo: BTreeMap<String, MemoEntry>,
    /// Content-addressed key for each currently in-flight cached `Turn`.
    pub in_flight_cache_keys: BTreeMap<NodeId, String>,
    /// Turns ready to run but waiting for a `budget.max_parallel` slot.
    pub turn_queue: VecDeque<(NodeId, Value)>,
    /// Lambdas ready to run but waiting for a `budget.max_parallel` slot.
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    pub lambda_queue: VecDeque<(NodeId, Value)>,
    /// Failure reason when `status == ProgramStatus::Failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
}

impl ProgramState {
    fn for_program(program: &Program) -> Self {
        let node_status = program
            .nodes
            .iter()
            .map(|node| (node.id.clone(), NodeStatus::Pending))
            .collect();
        Self {
            status: ProgramStatus::Idle,
            generation: 1,
            revision: 0,
            last_timestamp_ms: 0,
            next_dispatch_id: 0,
            turns_dispatched: 0,
            lambdas_dispatched: 0,
            ganglion_ticks: 0,
            splices_performed: 0,
            cache_hits: 0,
            node_status,
            active_turn_dispatches: BTreeMap::new(),
            active_lambda_dispatches: BTreeMap::new(),
            port_inputs: BTreeMap::new(),
            pending_slot_activations: BTreeMap::new(),
            join_arrivals: BTreeMap::new(),
            outputs: BTreeMap::new(),
            terminal_outputs: BTreeMap::new(),
            unfolds: BTreeMap::new(),
            memo: BTreeMap::new(),
            in_flight_cache_keys: BTreeMap::new(),
            turn_queue: VecDeque::new(),
            lambda_queue: VecDeque::new(),
            failure_reason: None,
        }
    }
}

/// External event fed into [`ProgramMachine`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Start,
    GanglionSignal {
        node: NodeId,
        payload: Value,
    },
    TurnCompleted {
        node: NodeId,
        dispatch_id: u64,
        output: Value,
        verdict: Verdict,
    },
    TurnFailed {
        node: NodeId,
        dispatch_id: u64,
        error: String,
    },
    LambdaCompleted {
        node: NodeId,
        dispatch_id: u64,
        output: Value,
        verdict: Verdict,
    },
    LambdaFailed {
        node: NodeId,
        dispatch_id: u64,
        error: String,
    },
    Cancel {
        node: NodeId,
    },
    SpliceRequested {
        slot: NodeId,
        subprogram: Program,
    },
}

/// Effect emitted by [`ProgramMachine`] for an external driver to execute.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "effect", rename_all = "snake_case")]
pub enum Effect {
    StartGanglion {
        node: NodeId,
        watch_ref: String,
    },
    StopGanglion {
        node: NodeId,
    },
    DispatchTurn {
        node: NodeId,
        dispatch_id: u64,
        role: String,
        prompt: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_hint: Option<String>,
        input: Value,
    },
    CancelTurn {
        node: NodeId,
    },
    DispatchLambda {
        node: NodeId,
        dispatch_id: u64,
        runtime: LambdaRuntime,
        code_ref: String,
        input: Value,
        timeout_seconds: u32,
        memory_mb: u32,
    },
    CancelLambda {
        node: NodeId,
    },
    EmitOutput {
        node: NodeId,
        value: Value,
    },
    ProgramCompleted {
        outputs: BTreeMap<NodeId, Value>,
    },
    ProgramFailed {
        reason: String,
    },
}

/// Per-step scratchpad keeping synchronous `Unfold` progression iterative in O(1) stack.
struct StepCtx<'a> {
    out: &'a mut Vec<Planned<String, Effect>>,
    terminal_done: bool,
    pending_unfolds: VecDeque<(NodeId, Value, Verdict)>,
}

impl<'a> StepCtx<'a> {
    fn new(out: &'a mut Vec<Planned<String, Effect>>) -> Self {
        Self {
            out,
            terminal_done: false,
            pending_unfolds: VecDeque::new(),
        }
    }
}

/// Pure deterministic state machine executing a validated [`Program`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProgramMachine {
    program: Program,
    state: ProgramState,
}

impl ProgramMachine {
    /// Creates a new [`ProgramMachine`] after statically validating `program`.
    pub fn new(program: Program) -> Result<Self, Vec<ValidationError>> {
        validate_program(&program)?;
        let state = ProgramState::for_program(&program);
        Ok(Self { program, state })
    }

    /// Reconstructs a [`ProgramMachine`] from persisted `(program, state)` parts.
    pub fn from_parts(program: Program, state: ProgramState) -> Result<Self, Vec<ValidationError>> {
        validate_program(&program)?;
        Ok(Self { program, state })
    }

    pub fn program(&self) -> &Program {
        &self.program
    }

    pub fn state(&self) -> &ProgramState {
        &self.state
    }

    /// Pre-populates the content-addressed memo table for a `(cache_key, input)` pair.
    pub fn seed_cache(&mut self, cache_key: &str, input: &Value, value: Value, verdict: Verdict) {
        let key = content_cache_key(cache_key, input);
        self.state.memo.insert(key, MemoEntry { value, verdict });
    }

    /// Validates whether `sub` may be spliced into `slot` given both static
    /// port/budget rules and remaining runtime budgets.
    pub fn validate_live_splice(&self, slot: &NodeId, sub: &Program) -> Result<(), Vec<ValidationError>> {
        let mut errors = match validate_splice(&self.program, slot, sub) {
            Ok(()) => Vec::new(),
            Err(errs) => errs,
        };

        if let Some(status @ (NodeStatus::Cancelled | NodeStatus::Completed | NodeStatus::Failed)) =
            self.state.node_status.get(slot).copied()
        {
            errors.push(ValidationError::SpliceSlotNotLive {
                slot: slot.clone(),
                reason: format!("slot is already {status:?} and cannot be revived"),
            });
        }

        let has_budget_error = |errs: &[ValidationError], field: &str| {
            errs.iter()
                .any(|err| matches!(err, ValidationError::SpliceBudgetExceeded { field: f, .. } if f == field))
        };

        if self.state.splices_performed >= self.program.budget.max_splices && !has_budget_error(&errors, "max_splices")
        {
            errors.push(ValidationError::SpliceBudgetExceeded {
                field: "max_splices".to_owned(),
                parent_limit: u64::from(self.program.budget.max_splices),
                requested: u64::from(self.state.splices_performed).saturating_add(1),
            });
        }

        let projected_turns = u64::from(self.state.turns_dispatched).saturating_add(u64::from(sub.budget.max_turns));
        if projected_turns > u64::from(self.program.budget.max_turns) && !has_budget_error(&errors, "max_turns") {
            errors.push(ValidationError::SpliceBudgetExceeded {
                field: "max_turns".to_owned(),
                parent_limit: u64::from(self.program.budget.max_turns),
                requested: projected_turns,
            });
        }

        let projected_ticks = self.state.ganglion_ticks.saturating_add(sub.budget.max_ganglion_ticks);
        if projected_ticks > self.program.budget.max_ganglion_ticks && !has_budget_error(&errors, "max_ganglion_ticks")
        {
            errors.push(ValidationError::SpliceBudgetExceeded {
                field: "max_ganglion_ticks".to_owned(),
                parent_limit: self.program.budget.max_ganglion_ticks,
                requested: projected_ticks,
            });
        }

        if errors.is_empty() { Ok(()) } else { Err(errors) }
    }

    /// Convenience wrapper around [`Machine::step`] returning unwrapped [`Effect`]s.
    pub fn step_effects(&mut self, event: Event, now: Now) -> Vec<Effect> {
        self.step(event, now)
            .into_iter()
            .map(|planned| planned.effect)
            .collect()
    }

    fn plan(&mut self, effect: Effect, out: &mut Vec<Planned<String, Effect>>) {
        self.state.revision = self.state.revision.saturating_add(1);
        let durability = match effect {
            Effect::StartGanglion { .. }
            | Effect::DispatchTurn { .. }
            | Effect::DispatchLambda { .. }
            | Effect::ProgramCompleted { .. }
            | Effect::ProgramFailed { .. } => Durability::Intent,
            Effect::StopGanglion { .. }
            | Effect::CancelTurn { .. }
            | Effect::CancelLambda { .. }
            | Effect::EmitOutput { .. } => Durability::None,
        };
        out.push(Planned {
            stamp: Stamp {
                resource: self.program.id.clone(),
                generation: self.state.generation,
                revision: self.state.revision,
            },
            durability,
            effect,
        });
    }

    fn is_terminal_program(&self) -> bool {
        matches!(
            self.state.status,
            ProgramStatus::Completed | ProgramStatus::Failed | ProgramStatus::Cancelled
        )
    }

    fn root_nodes(&self) -> Vec<NodeId> {
        let mut owned: BTreeSet<&NodeId> = BTreeSet::new();
        for edge in &self.program.edges {
            owned.insert(&edge.to_node);
        }
        for node in &self.program.nodes {
            match &node.kind {
                NodeKind::Unfold { body_node, .. } => {
                    owned.insert(body_node);
                }
                NodeKind::Parallel { branches } => {
                    for branch in branches {
                        owned.insert(branch);
                    }
                }
                _ => {}
            }
        }
        self.program
            .nodes
            .iter()
            .filter(|node| !owned.contains(&node.id))
            .map(|node| node.id.clone())
            .collect()
    }

    fn active_dispatch_count(&self) -> usize {
        self.program
            .nodes
            .iter()
            .filter(|node| {
                matches!(node.kind, NodeKind::Turn { .. } | NodeKind::Lambda { .. })
                    && self.state.node_status.get(&node.id) == Some(&NodeStatus::Active)
            })
            .count()
    }

    fn active_ganglions(&self) -> Vec<NodeId> {
        self.program
            .nodes
            .iter()
            .filter(|node| {
                matches!(node.kind, NodeKind::Ganglion { .. })
                    && self.state.node_status.get(&node.id) == Some(&NodeStatus::Active)
            })
            .map(|node| node.id.clone())
            .collect()
    }

    fn outgoing_edges(&self, from: &NodeId) -> Vec<Edge> {
        self.program
            .edges
            .iter()
            .filter(|edge| &edge.from_node == from)
            .cloned()
            .collect()
    }

    fn required_input_ports(&self, node_id: &NodeId) -> BTreeSet<String> {
        self.program
            .edges
            .iter()
            .filter(|edge| &edge.to_node == node_id)
            .map(|edge| edge.to_port.clone())
            .collect()
    }

    fn owning_unfold(&self, body_id: &NodeId) -> Option<NodeId> {
        self.program.nodes.iter().find_map(|node| match &node.kind {
            NodeKind::Unfold { body_node, .. }
                if body_node == body_id && self.state.node_status.get(&node.id) == Some(&NodeStatus::Active) =>
            {
                Some(node.id.clone())
            }
            _ => None,
        })
    }

    fn has_cached_actor_with_key(&self, key: &str) -> bool {
        self.program.nodes.iter().any(|node| match &node.kind {
            NodeKind::Turn {
                cache_key: Some(node_key),
                ..
            }
            | NodeKind::Lambda {
                cache_key: Some(node_key),
                ..
            } => node_key == key,
            _ => false,
        })
    }

    /// Unified completion helper for both synchronous and asynchronous nodes.
    ///
    /// Records `Completed` status and output, then either enqueues advancement
    /// of any active owning `Unfold` or propagates downstream along outgoing edges.
    fn complete_node(
        &mut self,
        node_id: &NodeId,
        only_port: Option<&str>,
        value: Value,
        verdict: Verdict,
        ctx: &mut StepCtx<'_>,
    ) {
        self.state.node_status.insert(node_id.clone(), NodeStatus::Completed);
        self.state.outputs.insert(node_id.clone(), value.clone());

        if let Some(unfold_id) = self.owning_unfold(node_id) {
            ctx.pending_unfolds.push_back((unfold_id, value, verdict));
        } else {
            self.propagate_from(node_id, only_port, value, verdict, ctx);
        }
    }

    /// Iteratively drains pending synchronous `Unfold` steps and queued turns
    /// until no further synchronous progress can be made.
    fn drain_work(&mut self, ctx: &mut StepCtx<'_>) {
        loop {
            let mut progressed = false;
            while !self.is_terminal_program() {
                let Some((unfold_id, output, verdict)) = ctx.pending_unfolds.pop_front() else {
                    break;
                };
                progressed = true;
                self.advance_unfold(&unfold_id, output, verdict, ctx);
            }
            let before_turns = self.state.turn_queue.len();
            let before_lambdas = self.state.lambda_queue.len();
            let before_unfolds = ctx.pending_unfolds.len();
            self.drain_dispatch_queues(ctx);
            if self.state.turn_queue.len() != before_turns
                || self.state.lambda_queue.len() != before_lambdas
                || ctx.pending_unfolds.len() != before_unfolds
            {
                progressed = true;
            }
            if !progressed || self.is_terminal_program() {
                break;
            }
        }
    }

    fn handle_start(&mut self, out: &mut Vec<Planned<String, Effect>>) {
        if self.state.status != ProgramStatus::Idle {
            return;
        }
        self.state.status = ProgramStatus::Running;
        let roots = self.root_nodes();
        let mut ctx = StepCtx::new(out);
        for root in roots {
            if self.is_terminal_program() {
                break;
            }
            self.activate_node(&root, Value::Null, Verdict::Done, &mut ctx);
        }
        self.drain_work(&mut ctx);
        self.maybe_complete(ctx.terminal_done, ctx.out);
    }

    fn handle_ganglion_signal(&mut self, node: NodeId, payload: Value, out: &mut Vec<Planned<String, Effect>>) {
        if self.state.status != ProgramStatus::Running {
            return;
        }
        let is_ganglion = self
            .program
            .node(&node)
            .is_some_and(|n| matches!(n.kind, NodeKind::Ganglion { .. }));
        if !is_ganglion || self.state.node_status.get(&node) != Some(&NodeStatus::Active) {
            return;
        }

        self.state.ganglion_ticks = self.state.ganglion_ticks.saturating_add(1);
        if self.state.ganglion_ticks > self.program.budget.max_ganglion_ticks {
            self.fail_program("ganglion tick budget exceeded".to_owned(), out);
            return;
        }

        self.state.outputs.insert(node.clone(), payload.clone());
        let mut ctx = StepCtx::new(out);
        self.propagate_from(&node, None, payload, Verdict::Done, &mut ctx);
        self.drain_work(&mut ctx);
        self.maybe_complete(ctx.terminal_done, ctx.out);
    }

    fn handle_turn_completed(
        &mut self,
        node: NodeId,
        dispatch_id: u64,
        output: Value,
        verdict: Verdict,
        out: &mut Vec<Planned<String, Effect>>,
    ) {
        if self.state.status != ProgramStatus::Running {
            return;
        }
        let is_turn = self
            .program
            .node(&node)
            .is_some_and(|n| matches!(n.kind, NodeKind::Turn { .. }));
        if !is_turn
            || self.state.node_status.get(&node) != Some(&NodeStatus::Active)
            || self.state.active_turn_dispatches.get(&node).copied() != Some(dispatch_id)
        {
            return;
        }

        self.state.active_turn_dispatches.remove(&node);
        if let Some(memo_key) = self.state.in_flight_cache_keys.remove(&node) {
            self.state.memo.insert(
                memo_key,
                MemoEntry {
                    value: output.clone(),
                    verdict,
                },
            );
        }

        let mut ctx = StepCtx::new(out);
        self.complete_node(&node, None, output, verdict, &mut ctx);
        self.drain_work(&mut ctx);
        self.maybe_complete(ctx.terminal_done, ctx.out);
    }

    fn handle_turn_failed(
        &mut self,
        node: NodeId,
        dispatch_id: u64,
        error: String,
        out: &mut Vec<Planned<String, Effect>>,
    ) {
        if self.state.status != ProgramStatus::Running {
            return;
        }
        let is_turn = self
            .program
            .node(&node)
            .is_some_and(|n| matches!(n.kind, NodeKind::Turn { .. }));
        if !is_turn
            || self.state.node_status.get(&node) != Some(&NodeStatus::Active)
            || self.state.active_turn_dispatches.get(&node).copied() != Some(dispatch_id)
        {
            return;
        }

        self.state.active_turn_dispatches.remove(&node);
        self.state.in_flight_cache_keys.remove(&node);
        self.state.node_status.insert(node.clone(), NodeStatus::Failed);
        self.fail_program(format!("turn `{node}` failed: {error}"), out);
    }

    fn handle_lambda_completed(
        &mut self,
        node: NodeId,
        dispatch_id: u64,
        output: Value,
        verdict: Verdict,
        out: &mut Vec<Planned<String, Effect>>,
    ) {
        if self.state.status != ProgramStatus::Running {
            return;
        }
        let is_lambda = self
            .program
            .node(&node)
            .is_some_and(|n| matches!(n.kind, NodeKind::Lambda { .. }));
        if !is_lambda
            || self.state.node_status.get(&node) != Some(&NodeStatus::Active)
            || self.state.active_lambda_dispatches.get(&node).copied() != Some(dispatch_id)
        {
            return;
        }

        self.state.active_lambda_dispatches.remove(&node);
        if let Some(memo_key) = self.state.in_flight_cache_keys.remove(&node) {
            self.state.memo.insert(
                memo_key,
                MemoEntry {
                    value: output.clone(),
                    verdict,
                },
            );
        }

        let mut ctx = StepCtx::new(out);
        self.complete_node(&node, None, output, verdict, &mut ctx);
        self.drain_work(&mut ctx);
        self.maybe_complete(ctx.terminal_done, ctx.out);
    }

    fn handle_lambda_failed(
        &mut self,
        node: NodeId,
        dispatch_id: u64,
        error: String,
        out: &mut Vec<Planned<String, Effect>>,
    ) {
        if self.state.status != ProgramStatus::Running {
            return;
        }
        let is_lambda = self
            .program
            .node(&node)
            .is_some_and(|n| matches!(n.kind, NodeKind::Lambda { .. }));
        if !is_lambda
            || self.state.node_status.get(&node) != Some(&NodeStatus::Active)
            || self.state.active_lambda_dispatches.get(&node).copied() != Some(dispatch_id)
        {
            return;
        }

        self.state.active_lambda_dispatches.remove(&node);
        self.state.in_flight_cache_keys.remove(&node);
        self.state.node_status.insert(node.clone(), NodeStatus::Failed);
        self.fail_program(format!("lambda `{node}` failed: {error}"), out);
    }

    fn handle_cancel(&mut self, node: NodeId, out: &mut Vec<Planned<String, Effect>>) {
        if self.is_terminal_program() || self.program.node(&node).is_none() {
            return;
        }
        self.cascade_cancel(&node, out);
        if self.state.status == ProgramStatus::Running && !self.has_remaining_work() {
            self.state.status = ProgramStatus::Cancelled;
        }
    }

    fn handle_splice_requested(&mut self, slot: NodeId, sub: Program, out: &mut Vec<Planned<String, Effect>>) {
        if self.is_terminal_program() {
            return;
        }
        if self.validate_live_splice(&slot, &sub).is_err() {
            // Invalid or over-budget splice: reject without mutating state.
            return;
        }

        let Some(slot_node) = self.program.node(&slot).cloned() else {
            return;
        };
        let sub_in = boundary_inputs(&sub);
        let sub_out = boundary_outputs(&sub);

        let mut in_map: BTreeMap<String, (NodeId, String)> = BTreeMap::new();
        for (slot_port, (sub_node, sub_port)) in slot_node.inputs.iter().zip(sub_in.iter()) {
            in_map.insert(slot_port.name.clone(), (sub_node.clone(), sub_port.name.clone()));
        }

        let mut out_map: BTreeMap<String, (NodeId, String)> = BTreeMap::new();
        for (slot_port, (sub_node, sub_port)) in slot_node.outputs.iter().zip(sub_out.iter()) {
            out_map.insert(slot_port.name.clone(), (sub_node.clone(), sub_port.name.clone()));
        }

        let sub_unfold_bodies: BTreeSet<NodeId> = sub
            .nodes
            .iter()
            .filter_map(|node| match &node.kind {
                NodeKind::Unfold { body_node, .. } => Some(body_node.clone()),
                _ => None,
            })
            .collect();
        let sub_parallel_branches: BTreeSet<NodeId> = sub
            .nodes
            .iter()
            .filter_map(|node| match &node.kind {
                NodeKind::Parallel { branches } => Some(branches.iter().cloned()),
                _ => None,
            })
            .flatten()
            .collect();
        let sub_entries: Vec<NodeId> = sub
            .nodes
            .iter()
            .filter(|node| {
                !sub_unfold_bodies.contains(&node.id)
                    && !sub_parallel_branches.contains(&node.id)
                    && !sub.edges.iter().any(|edge| edge.to_node == node.id)
            })
            .map(|node| node.id.clone())
            .collect();
        let single_entry = sub_in
            .first()
            .map(|(id, _)| id.clone())
            .or_else(|| sub_entries.first().cloned());

        let owned_by_active_unfold = self.owning_unfold(&slot).is_some();

        // Rewire incoming and outgoing edges that attached to `slot`.
        for edge in &mut self.program.edges {
            if edge.to_node == slot
                && let Some((target_node, target_port)) = in_map.get(&edge.to_port)
            {
                edge.to_node = target_node.clone();
                edge.to_port = target_port.clone();
            }
            if edge.from_node == slot
                && let Some((source_node, source_port)) = out_map.get(&edge.from_port)
            {
                edge.from_node = source_node.clone();
                edge.from_port = source_port.clone();
            }
        }

        // Update any structural references (`Unfold.body_node`, `Parallel.branches`).
        for node in &mut self.program.nodes {
            match &mut node.kind {
                NodeKind::Unfold { body_node, .. } if body_node == &slot => {
                    if let Some(entry) = &single_entry {
                        *body_node = entry.clone();
                    }
                }
                NodeKind::Parallel { branches } if branches.iter().any(|branch| branch == &slot) => {
                    let replacement: Vec<NodeId> = if !sub_entries.is_empty() {
                        sub_entries.clone()
                    } else {
                        single_entry.iter().cloned().collect()
                    };
                    let mut expanded = Vec::with_capacity(branches.len() + replacement.len());
                    for branch in branches.drain(..) {
                        if branch == slot {
                            expanded.extend(replacement.iter().cloned());
                        } else {
                            expanded.push(branch);
                        }
                    }
                    *branches = expanded;
                }
                _ => {}
            }
        }

        // Replace `slot` with `sub`'s nodes and append `sub`'s internal edges.
        self.program.nodes.retain(|node| node.id != slot);
        let sub_node_ids: Vec<NodeId> = sub.nodes.iter().map(|node| node.id.clone()).collect();
        self.program.nodes.extend(sub.nodes);
        self.program.edges.extend(sub.edges);

        // Update runtime state.
        self.state.generation = self.state.generation.saturating_add(1);
        self.state.splices_performed = self.state.splices_performed.saturating_add(1);
        let slot_was_active = self.state.node_status.remove(&slot) == Some(NodeStatus::Active);
        for id in &sub_node_ids {
            self.state.node_status.insert(id.clone(), NodeStatus::Pending);
        }

        let buffered = self.state.port_inputs.remove(&slot).unwrap_or_default();
        let pending_activation = self.state.pending_slot_activations.remove(&slot);

        if self.state.status != ProgramStatus::Running {
            return;
        }

        let mut ctx = StepCtx::new(out);
        if !buffered.is_empty() {
            for (slot_port, (value, verdict)) in buffered {
                if let Some((target_node, target_port)) = in_map.get(&slot_port) {
                    self.deliver_to_port(target_node, target_port, value, verdict, &mut ctx);
                }
            }
        } else if owned_by_active_unfold {
            let (input, verdict) = pending_activation.unwrap_or((Value::Null, Verdict::Done));
            if let Some(entry) = &single_entry {
                self.activate_node(entry, input, verdict, &mut ctx);
            }
        } else if slot_was_active {
            let (input, verdict) = pending_activation.unwrap_or((Value::Null, Verdict::Done));
            if !sub_entries.is_empty() {
                for entry in &sub_entries {
                    if self.is_terminal_program() {
                        break;
                    }
                    self.activate_node(entry, input.clone(), verdict, &mut ctx);
                }
            } else if let Some(entry) = &single_entry {
                self.activate_node(entry, input, verdict, &mut ctx);
            }
        } else {
            // Activate any newly spliced root nodes that have no incoming edges.
            let roots: BTreeSet<NodeId> = self.root_nodes().into_iter().collect();
            for id in sub_node_ids {
                if self.is_terminal_program() {
                    break;
                }
                if roots.contains(&id) {
                    self.activate_node(&id, Value::Null, Verdict::Done, &mut ctx);
                }
            }
        }
        self.drain_work(&mut ctx);
        self.maybe_complete(ctx.terminal_done, ctx.out);
    }

    fn activate_node(&mut self, node_id: &NodeId, input: Value, verdict: Verdict, ctx: &mut StepCtx<'_>) {
        if self.is_terminal_program() {
            return;
        }
        if self.state.node_status.get(node_id) == Some(&NodeStatus::Cancelled) {
            return;
        }
        let Some(node) = self.program.node(node_id).cloned() else {
            return;
        };

        match node.kind {
            NodeKind::Ganglion { watch_ref, .. } => {
                if self.state.node_status.get(node_id) == Some(&NodeStatus::Active) {
                    return;
                }
                self.state.node_status.insert(node_id.clone(), NodeStatus::Active);
                self.plan(
                    Effect::StartGanglion {
                        node: node_id.clone(),
                        watch_ref,
                    },
                    ctx.out,
                );
            }
            NodeKind::Turn {
                role,
                prompt,
                model_hint,
                cache_key,
            } => {
                // Coalesce/ignore duplicate triggers while a turn is already Active or Queued:
                // preserves `active_turns <= max_parallel` and never clobbers an active `dispatch_id`.
                if matches!(
                    self.state.node_status.get(node_id),
                    Some(NodeStatus::Active | NodeStatus::Queued)
                ) {
                    return;
                }

                if let Some(key) = &cache_key {
                    let full_key = content_cache_key(key, &input);
                    if let Some(cached) = self.state.memo.get(&full_key).cloned() {
                        self.state.cache_hits = self.state.cache_hits.saturating_add(1);
                        self.complete_node(node_id, None, cached.value, cached.verdict, ctx);
                        return;
                    }
                }

                if self.active_dispatch_count() >= usize::from(self.program.budget.max_parallel) {
                    self.state.node_status.insert(node_id.clone(), NodeStatus::Queued);
                    self.state.turn_queue.push_back((node_id.clone(), input));
                    return;
                }

                self.dispatch_turn(node_id, role, prompt, model_hint, cache_key, input, ctx.out);
            }
            NodeKind::Lambda {
                runtime,
                code_ref,
                timeout_seconds,
                memory_mb,
                cache_key,
            } => {
                if matches!(
                    self.state.node_status.get(node_id),
                    Some(NodeStatus::Active | NodeStatus::Queued)
                ) {
                    return;
                }

                if let Some(key) = &cache_key {
                    let full_key = content_cache_key(key, &input);
                    if let Some(cached) = self.state.memo.get(&full_key).cloned() {
                        self.state.cache_hits = self.state.cache_hits.saturating_add(1);
                        self.complete_node(node_id, None, cached.value, cached.verdict, ctx);
                        return;
                    }
                }

                if self.active_dispatch_count() >= usize::from(self.program.budget.max_parallel) {
                    self.state.node_status.insert(node_id.clone(), NodeStatus::Queued);
                    self.state.lambda_queue.push_back((node_id.clone(), input));
                    return;
                }

                self.dispatch_lambda(
                    node_id,
                    runtime,
                    code_ref,
                    timeout_seconds,
                    memory_mb,
                    cache_key,
                    input,
                    ctx.out,
                );
            }
            NodeKind::Parallel { branches } => {
                self.state.node_status.insert(node_id.clone(), NodeStatus::Completed);
                self.state.outputs.insert(node_id.clone(), input.clone());
                let edges = self.outgoing_edges(node_id);
                let edged_targets: BTreeSet<NodeId> = edges.iter().map(|edge| edge.to_node.clone()).collect();

                for edge in edges {
                    if self.is_terminal_program() {
                        break;
                    }
                    self.deliver_to_port(&edge.to_node, &edge.to_port, input.clone(), verdict, ctx);
                }
                for branch in branches {
                    if self.is_terminal_program() {
                        break;
                    }
                    if !edged_targets.contains(&branch) {
                        self.activate_node(&branch, input.clone(), verdict, ctx);
                    }
                }
            }
            NodeKind::Join { .. } => {
                self.complete_node(node_id, None, input, verdict, ctx);
            }
            NodeKind::Branch { on_verdict } => {
                let take_true = if on_verdict {
                    matches!(verdict, Verdict::Done)
                } else {
                    is_truthy(&input)
                };
                if self.owning_unfold(node_id).is_some() {
                    let branch_verdict = if take_true { Verdict::Done } else { Verdict::Continue };
                    self.complete_node(node_id, None, input, branch_verdict, ctx);
                } else {
                    self.state.node_status.insert(node_id.clone(), NodeStatus::Completed);
                    self.state.outputs.insert(node_id.clone(), input.clone());
                    let selected_port = select_branch_port(&node.outputs, take_true);
                    if let Some(port_name) = selected_port {
                        self.propagate_from(node_id, Some(&port_name), input, verdict, ctx);
                    }
                }
            }
            NodeKind::Dup { cache_key } => {
                let full_key = content_cache_key(&cache_key, &input);
                if let Some(cached) = self.state.memo.get(&full_key).cloned() {
                    self.state.cache_hits = self.state.cache_hits.saturating_add(1);
                    if self.owning_unfold(node_id).is_some() {
                        self.complete_node(node_id, None, cached.value, cached.verdict, ctx);
                    } else {
                        self.state.node_status.insert(node_id.clone(), NodeStatus::Completed);
                        self.state.outputs.insert(node_id.clone(), cached.value.clone());
                        self.propagate_dup_hit(node_id, &cache_key, cached.value, cached.verdict, ctx);
                    }
                } else {
                    if !self.has_cached_actor_with_key(&cache_key) {
                        self.state.memo.insert(
                            full_key,
                            MemoEntry {
                                value: input.clone(),
                                verdict,
                            },
                        );
                    }
                    self.complete_node(node_id, None, input, verdict, ctx);
                }
            }
            NodeKind::Erase => {
                let owner = self.owning_unfold(node_id);
                self.cascade_cancel(node_id, ctx.out);
                if let Some(unfold_id) = owner {
                    self.state.node_status.insert(unfold_id, NodeStatus::Cancelled);
                }
            }
            NodeKind::Unfold { max_steps, body_node } => {
                if self.state.node_status.get(node_id) == Some(&NodeStatus::Active)
                    || matches!(
                        self.state.node_status.get(&body_node),
                        Some(NodeStatus::Active | NodeStatus::Queued)
                    )
                {
                    return;
                }
                self.state.node_status.insert(node_id.clone(), NodeStatus::Active);
                self.state
                    .unfolds
                    .insert(node_id.clone(), UnfoldProgress { steps: 1, max_steps });
                self.state.node_status.insert(body_node.clone(), NodeStatus::Pending);
                self.activate_node(&body_node, input, verdict, ctx);
            }
            NodeKind::SpliceSlot { .. } => {
                // Mark Active and retain activation input until `Event::SpliceRequested` grafts a sub-program.
                self.state.node_status.insert(node_id.clone(), NodeStatus::Active);
                self.state
                    .pending_slot_activations
                    .insert(node_id.clone(), (input, verdict));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_turn(
        &mut self,
        node_id: &NodeId,
        role: String,
        prompt: String,
        model_hint: Option<String>,
        cache_key: Option<String>,
        input: Value,
        out: &mut Vec<Planned<String, Effect>>,
    ) {
        if self.state.turns_dispatched >= self.program.budget.max_turns {
            self.fail_program("max_turns budget exceeded".to_owned(), out);
            return;
        }
        self.state.next_dispatch_id = self.state.next_dispatch_id.saturating_add(1);
        let dispatch_id = self.state.next_dispatch_id;
        self.state.turns_dispatched = self.state.turns_dispatched.saturating_add(1);
        self.state.node_status.insert(node_id.clone(), NodeStatus::Active);
        self.state.active_turn_dispatches.insert(node_id.clone(), dispatch_id);
        if let Some(key) = cache_key {
            let full_key = content_cache_key(&key, &input);
            self.state.in_flight_cache_keys.insert(node_id.clone(), full_key);
        }
        self.plan(
            Effect::DispatchTurn {
                node: node_id.clone(),
                dispatch_id,
                role,
                prompt,
                model_hint,
                input,
            },
            out,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_lambda(
        &mut self,
        node_id: &NodeId,
        runtime: LambdaRuntime,
        code_ref: String,
        timeout_seconds: u32,
        memory_mb: u32,
        cache_key: Option<String>,
        input: Value,
        out: &mut Vec<Planned<String, Effect>>,
    ) {
        self.state.next_dispatch_id = self.state.next_dispatch_id.saturating_add(1);
        let dispatch_id = self.state.next_dispatch_id;
        self.state.lambdas_dispatched = self.state.lambdas_dispatched.saturating_add(1);
        self.state.node_status.insert(node_id.clone(), NodeStatus::Active);
        self.state.active_lambda_dispatches.insert(node_id.clone(), dispatch_id);
        if let Some(key) = cache_key {
            let full_key = content_cache_key(&key, &input);
            self.state.in_flight_cache_keys.insert(node_id.clone(), full_key);
        }
        self.plan(
            Effect::DispatchLambda {
                node: node_id.clone(),
                dispatch_id,
                runtime,
                code_ref,
                input,
                timeout_seconds,
                memory_mb,
            },
            out,
        );
    }

    fn drain_dispatch_queues(&mut self, ctx: &mut StepCtx<'_>) {
        // Prefer deterministic lambdas before turns when freeing parallel slots,
        // since lambdas are cheap and often feed or gate downstream turns.
        while !self.is_terminal_program()
            && self.active_dispatch_count() < usize::from(self.program.budget.max_parallel)
        {
            if let Some((node_id, input)) = self.state.lambda_queue.pop_front() {
                if self.state.node_status.get(&node_id) != Some(&NodeStatus::Queued) {
                    continue;
                }
                let Some(node) = self.program.node(&node_id).cloned() else {
                    continue;
                };
                if let NodeKind::Lambda {
                    runtime,
                    code_ref,
                    timeout_seconds,
                    memory_mb,
                    cache_key,
                } = node.kind
                {
                    if let Some(key) = &cache_key {
                        let full_key = content_cache_key(key, &input);
                        if let Some(cached) = self.state.memo.get(&full_key).cloned() {
                            self.state.cache_hits = self.state.cache_hits.saturating_add(1);
                            self.complete_node(&node_id, None, cached.value, cached.verdict, ctx);
                            continue;
                        }
                    }
                    self.dispatch_lambda(
                        &node_id,
                        runtime,
                        code_ref,
                        timeout_seconds,
                        memory_mb,
                        cache_key,
                        input,
                        ctx.out,
                    );
                }
                continue;
            }
            let Some((node_id, input)) = self.state.turn_queue.pop_front() else {
                break;
            };
            if self.state.node_status.get(&node_id) != Some(&NodeStatus::Queued) {
                continue;
            }
            let Some(node) = self.program.node(&node_id).cloned() else {
                continue;
            };
            if let NodeKind::Turn {
                role,
                prompt,
                model_hint,
                cache_key,
            } = node.kind
            {
                if let Some(key) = &cache_key {
                    let full_key = content_cache_key(key, &input);
                    if let Some(cached) = self.state.memo.get(&full_key).cloned() {
                        self.state.cache_hits = self.state.cache_hits.saturating_add(1);
                        self.complete_node(&node_id, None, cached.value, cached.verdict, ctx);
                        continue;
                    }
                }
                self.dispatch_turn(&node_id, role, prompt, model_hint, cache_key, input, ctx.out);
            }
        }
    }

    fn advance_unfold(&mut self, unfold_id: &NodeId, output: Value, verdict: Verdict, ctx: &mut StepCtx<'_>) {
        if self.state.node_status.get(unfold_id) != Some(&NodeStatus::Active) {
            return;
        }
        let Some(node) = self.program.node(unfold_id).cloned() else {
            return;
        };
        let NodeKind::Unfold { max_steps, body_node } = node.kind else {
            return;
        };
        let current_steps = self.state.unfolds.get(unfold_id).map_or(1, |progress| progress.steps);

        if matches!(verdict, Verdict::Done | Verdict::Reject) || current_steps >= max_steps {
            let final_verdict = match verdict {
                Verdict::Reject => Verdict::Reject,
                Verdict::Done | Verdict::Continue => Verdict::Done,
            };
            self.complete_node(unfold_id, None, output, final_verdict, ctx);
        } else {
            if matches!(
                self.state.node_status.get(&body_node),
                Some(NodeStatus::Active | NodeStatus::Queued)
            ) {
                return;
            }
            let next_steps = current_steps.saturating_add(1);
            self.state.unfolds.insert(
                unfold_id.clone(),
                UnfoldProgress {
                    steps: next_steps,
                    max_steps,
                },
            );
            self.state.node_status.insert(body_node.clone(), NodeStatus::Pending);
            self.activate_node(&body_node, output, Verdict::Continue, ctx);
        }
    }

    fn propagate_dup_hit(
        &mut self,
        dup_id: &NodeId,
        cache_key: &str,
        value: Value,
        verdict: Verdict,
        ctx: &mut StepCtx<'_>,
    ) {
        let edges = self.outgoing_edges(dup_id);
        if edges.is_empty() {
            self.emit_terminal_output(dup_id, value, verdict, ctx);
            return;
        }

        for edge in edges {
            if self.is_terminal_program() {
                break;
            }
            let short_circuit_actor = self.program.node(&edge.to_node).is_some_and(|target| {
                matches!(
                    &target.kind,
                    NodeKind::Turn {
                        cache_key: Some(node_key),
                        ..
                    }
                    | NodeKind::Lambda {
                        cache_key: Some(node_key),
                        ..
                    } if node_key == cache_key
                )
            });
            if short_circuit_actor {
                if matches!(
                    self.state.node_status.get(&edge.to_node),
                    Some(NodeStatus::Active | NodeStatus::Queued)
                ) {
                    continue;
                }
                self.complete_node(&edge.to_node, None, value.clone(), verdict, ctx);
            } else {
                self.deliver_to_port(&edge.to_node, &edge.to_port, value.clone(), verdict, ctx);
            }
        }
    }

    fn propagate_from(
        &mut self,
        from_node: &NodeId,
        only_port: Option<&str>,
        value: Value,
        verdict: Verdict,
        ctx: &mut StepCtx<'_>,
    ) {
        let edges: Vec<Edge> = self
            .outgoing_edges(from_node)
            .into_iter()
            .filter(|edge| only_port.is_none_or(|port| edge.from_port == port))
            .collect();

        if edges.is_empty() {
            self.emit_terminal_output(from_node, value, verdict, ctx);
            return;
        }

        for edge in edges {
            if self.is_terminal_program() {
                break;
            }
            self.deliver_to_port(&edge.to_node, &edge.to_port, value.clone(), verdict, ctx);
        }
    }

    fn emit_terminal_output(&mut self, node_id: &NodeId, value: Value, verdict: Verdict, ctx: &mut StepCtx<'_>) {
        self.state.terminal_outputs.insert(node_id.clone(), value.clone());
        self.plan(
            Effect::EmitOutput {
                node: node_id.clone(),
                value,
            },
            ctx.out,
        );
        if matches!(verdict, Verdict::Done | Verdict::Reject) {
            ctx.terminal_done = true;
        }
    }

    fn deliver_to_port(
        &mut self,
        target_id: &NodeId,
        target_port: &str,
        value: Value,
        verdict: Verdict,
        ctx: &mut StepCtx<'_>,
    ) {
        if self.is_terminal_program() {
            return;
        }
        if self.state.node_status.get(target_id) == Some(&NodeStatus::Cancelled) {
            return;
        }
        let Some(target) = self.program.node(target_id).cloned() else {
            return;
        };

        if let NodeKind::Join { expected } = target.kind {
            let arrivals = self.state.join_arrivals.entry(target_id.clone()).or_default();
            arrivals.push((target_port.to_owned(), value, verdict));
            if arrivals.len() >= expected {
                let drained = std::mem::take(arrivals);
                let mut combined_verdict = Verdict::Done;
                let mut values = Vec::with_capacity(drained.len());
                for (_, val, v) in drained {
                    if v == Verdict::Reject {
                        combined_verdict = Verdict::Reject;
                    } else if v == Verdict::Continue && combined_verdict != Verdict::Reject {
                        combined_verdict = Verdict::Continue;
                    }
                    values.push(val);
                }
                self.activate_node(target_id, Value::Array(values), combined_verdict, ctx);
            }
            return;
        }

        let required = self.required_input_ports(target_id);
        let entry = self.state.port_inputs.entry(target_id.clone()).or_default();
        entry.insert(target_port.to_owned(), (value, verdict));

        if matches!(target.kind, NodeKind::SpliceSlot { .. }) {
            // Buffer inputs until the slot is spliced.
            return;
        }

        let all_ready = required.iter().all(|port| entry.contains_key(port));
        if !all_ready {
            return;
        }

        let consumed = self.state.port_inputs.remove(target_id).unwrap_or_default();
        let (assembled_input, combined_verdict) = assemble_node_input(&target.inputs, consumed);
        self.activate_node(target_id, assembled_input, combined_verdict, ctx);
    }

    fn cascade_cancel(&mut self, start_node: &NodeId, out: &mut Vec<Planned<String, Effect>>) {
        let mut visited: BTreeSet<NodeId> = BTreeSet::new();
        let mut queue: VecDeque<NodeId> = VecDeque::new();
        visited.insert(start_node.clone());
        queue.push_back(start_node.clone());

        while let Some(current) = queue.pop_front() {
            let Some(node) = self.program.node(&current).cloned() else {
                continue;
            };
            let prev_status = self
                .state
                .node_status
                .insert(current.clone(), NodeStatus::Cancelled)
                .unwrap_or(NodeStatus::Pending);

            self.state.active_turn_dispatches.remove(&current);
            self.state.active_lambda_dispatches.remove(&current);
            self.state.port_inputs.remove(&current);
            self.state.pending_slot_activations.remove(&current);
            self.state.join_arrivals.remove(&current);
            self.state.in_flight_cache_keys.remove(&current);
            self.state.turn_queue.retain(|(queued_id, _)| queued_id != &current);
            self.state.lambda_queue.retain(|(queued_id, _)| queued_id != &current);

            if prev_status == NodeStatus::Active {
                match &node.kind {
                    NodeKind::Ganglion { .. } => {
                        self.plan(Effect::StopGanglion { node: current.clone() }, out);
                    }
                    NodeKind::Turn { .. } => {
                        self.plan(Effect::CancelTurn { node: current.clone() }, out);
                    }
                    NodeKind::Lambda { .. } => {
                        self.plan(Effect::CancelLambda { node: current.clone() }, out);
                    }
                    _ => {}
                }
            }

            // Enqueue downstream neighbors in deterministic order.
            let mut next_nodes: BTreeSet<NodeId> = self
                .program
                .edges
                .iter()
                .filter(|edge| edge.from_node == current)
                .map(|edge| edge.to_node.clone())
                .collect();
            match &node.kind {
                NodeKind::Parallel { branches } => {
                    for branch in branches {
                        next_nodes.insert(branch.clone());
                    }
                }
                NodeKind::Unfold { body_node, .. } => {
                    next_nodes.insert(body_node.clone());
                }
                _ => {}
            }
            for next in next_nodes {
                if visited.insert(next.clone()) {
                    queue.push_back(next);
                }
            }
        }
    }

    fn fail_program(&mut self, reason: String, out: &mut Vec<Planned<String, Effect>>) {
        if self.is_terminal_program() {
            return;
        }
        // Cancel all remaining active ganglions, turns, and lambdas cleanly.
        #[derive(Clone, Copy)]
        enum ActiveKind {
            Ganglion,
            Turn,
            Lambda,
        }
        let active_nodes: Vec<(NodeId, ActiveKind)> = self
            .program
            .nodes
            .iter()
            .filter_map(|node| {
                if self.state.node_status.get(&node.id) != Some(&NodeStatus::Active) {
                    return None;
                }
                match node.kind {
                    NodeKind::Ganglion { .. } => Some((node.id.clone(), ActiveKind::Ganglion)),
                    NodeKind::Turn { .. } => Some((node.id.clone(), ActiveKind::Turn)),
                    NodeKind::Lambda { .. } => Some((node.id.clone(), ActiveKind::Lambda)),
                    _ => None,
                }
            })
            .collect();

        for (id, kind) in active_nodes {
            self.state.node_status.insert(id.clone(), NodeStatus::Cancelled);
            self.state.active_turn_dispatches.remove(&id);
            self.state.active_lambda_dispatches.remove(&id);
            self.state.in_flight_cache_keys.remove(&id);
            match kind {
                ActiveKind::Ganglion => self.plan(Effect::StopGanglion { node: id }, out),
                ActiveKind::Turn => self.plan(Effect::CancelTurn { node: id }, out),
                ActiveKind::Lambda => self.plan(Effect::CancelLambda { node: id }, out),
            }
        }
        self.state.turn_queue.clear();
        self.state.lambda_queue.clear();
        self.state.status = ProgramStatus::Failed;
        self.state.failure_reason = Some(reason.clone());
        self.plan(Effect::ProgramFailed { reason }, out);
    }

    fn has_active_non_ganglion_work(&self) -> bool {
        if !self.state.turn_queue.is_empty() || !self.state.lambda_queue.is_empty() {
            return true;
        }
        for node in &self.program.nodes {
            let status = self
                .state
                .node_status
                .get(&node.id)
                .copied()
                .unwrap_or(NodeStatus::Pending);
            match node.kind {
                NodeKind::Ganglion { .. } => {}
                NodeKind::SpliceSlot { .. } => {
                    if status == NodeStatus::Active
                        || (status != NodeStatus::Cancelled && self.state.port_inputs.contains_key(&node.id))
                    {
                        return true;
                    }
                }
                _ => {
                    if matches!(status, NodeStatus::Active | NodeStatus::Queued) {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn has_remaining_work(&self) -> bool {
        self.has_active_non_ganglion_work() || !self.active_ganglions().is_empty()
    }

    fn maybe_complete(&mut self, terminal_done: bool, out: &mut Vec<Planned<String, Effect>>) {
        if self.state.status != ProgramStatus::Running {
            return;
        }
        if self.has_active_non_ganglion_work() {
            return;
        }

        let active_ganglions = self.active_ganglions();
        if !active_ganglions.is_empty() && !terminal_done {
            return;
        }

        // If any unspliced root SpliceSlot is still waiting for a splice, stay running.
        let root_slots_waiting = self.root_nodes().into_iter().any(|root_id| {
            self.program
                .node(&root_id)
                .is_some_and(|node| matches!(node.kind, NodeKind::SpliceSlot { .. }))
                && self.state.node_status.get(&root_id) == Some(&NodeStatus::Pending)
        });
        if root_slots_waiting {
            return;
        }

        for ganglion in active_ganglions {
            self.state.node_status.insert(ganglion.clone(), NodeStatus::Completed);
            self.plan(Effect::StopGanglion { node: ganglion }, out);
        }

        self.state.status = ProgramStatus::Completed;
        let outputs = self.state.terminal_outputs.clone();
        self.plan(Effect::ProgramCompleted { outputs }, out);
    }
}

impl Machine for ProgramMachine {
    type Resource = String;
    type Event = Event;
    type Effect = Effect;

    fn step(&mut self, event: Event, now: Now) -> Vec<Planned<String, Effect>> {
        let mut planned = Vec::new();
        if matches!(event, Event::SpliceRequested { .. }) {
            // Do not touch timestamp or any state if splice is rejected!
            let Event::SpliceRequested { slot, subprogram } = event else {
                unreachable!();
            };
            if self.is_terminal_program() || self.validate_live_splice(&slot, &subprogram).is_err() {
                return planned;
            }
            self.state.last_timestamp_ms = now.0;
            self.handle_splice_requested(slot, subprogram, &mut planned);
            return planned;
        }

        if self.is_terminal_program() {
            return planned;
        }

        self.state.last_timestamp_ms = now.0;
        match event {
            Event::Start => self.handle_start(&mut planned),
            Event::GanglionSignal { node, payload } => self.handle_ganglion_signal(node, payload, &mut planned),
            Event::TurnCompleted {
                node,
                dispatch_id,
                output,
                verdict,
            } => self.handle_turn_completed(node, dispatch_id, output, verdict, &mut planned),
            Event::TurnFailed {
                node,
                dispatch_id,
                error,
            } => self.handle_turn_failed(node, dispatch_id, error, &mut planned),
            Event::LambdaCompleted {
                node,
                dispatch_id,
                output,
                verdict,
            } => self.handle_lambda_completed(node, dispatch_id, output, verdict, &mut planned),
            Event::LambdaFailed {
                node,
                dispatch_id,
                error,
            } => self.handle_lambda_failed(node, dispatch_id, error, &mut planned),
            Event::Cancel { node } => self.handle_cancel(node, &mut planned),
            Event::SpliceRequested { .. } => unreachable!(),
        }
        planned
    }
}

fn assemble_node_input(
    declared_inputs: &[crate::ir::PortSpec],
    mut consumed: BTreeMap<String, (Value, Verdict)>,
) -> (Value, Verdict) {
    let mut combined_verdict = Verdict::Done;
    for (_, verdict) in consumed.values() {
        if *verdict == Verdict::Reject {
            combined_verdict = Verdict::Reject;
        } else if *verdict == Verdict::Continue && combined_verdict != Verdict::Reject {
            combined_verdict = Verdict::Continue;
        }
    }

    if consumed.len() == 1 && declared_inputs.len() <= 1 {
        let (_, (value, _)) = consumed.into_iter().next().unwrap();
        return (value, combined_verdict);
    }

    let mut map = serde_json::Map::new();
    for spec in declared_inputs {
        if let Some((value, _)) = consumed.remove(&spec.name) {
            map.insert(spec.name.clone(), value);
        }
    }
    for (name, (value, _)) in consumed {
        map.insert(name, value);
    }
    (Value::Object(map), combined_verdict)
}

fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

fn select_branch_port(outputs: &[crate::ir::PortSpec], take_true: bool) -> Option<String> {
    const TRUE_NAMES: [&str; 5] = ["true", "then", "done", "yes", "ok"];
    const FALSE_NAMES: [&str; 6] = ["false", "else", "continue", "reject", "no", "err"];

    let preferred = if take_true {
        TRUE_NAMES.as_slice()
    } else {
        FALSE_NAMES.as_slice()
    };
    if let Some(port) = outputs.iter().find(|port| preferred.contains(&port.name.as_str())) {
        return Some(port.name.clone());
    }
    if take_true {
        outputs.first().map(|port| port.name.clone())
    } else {
        outputs.get(1).map(|port| port.name.clone())
    }
}
