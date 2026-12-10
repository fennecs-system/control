//! Static validation for typed port-graph workflows and runtime splices.

use crate::ir::{
    MAX_LAMBDA_TIMEOUT_SECONDS, MIN_LAMBDA_TIMEOUT_SECONDS, Node, NodeId, NodeKind, PortSpec, PortType, Program,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Direction of a port referenced by a [`ValidationError`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortDirection {
    Input,
    Output,
}

/// Static error discovered while validating a [`Program`] or splice operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "error", rename_all = "snake_case")]
pub enum ValidationError {
    EmptyProgramId,
    EmptyProgram,
    EmptyNodeId,
    DuplicateNodeId {
        node: NodeId,
    },
    EmptyPortName {
        node: NodeId,
        direction: PortDirection,
    },
    DuplicatePortName {
        node: NodeId,
        port: String,
        direction: PortDirection,
    },
    UnknownEdgeNode {
        edge_index: usize,
        node: NodeId,
    },
    UnknownEdgePort {
        edge_index: usize,
        node: NodeId,
        port: String,
        direction: PortDirection,
    },
    SelfLoopEdge {
        edge_index: usize,
        node: NodeId,
    },
    PortTypeMismatch {
        edge_index: usize,
        from_node: NodeId,
        from_port: String,
        from_ty: PortType,
        to_node: NodeId,
        to_port: String,
        to_ty: PortType,
    },
    CycleDetected {
        nodes: Vec<NodeId>,
    },
    InvalidBudget {
        field: String,
        reason: String,
    },
    ZeroUnfoldMaxSteps {
        node: NodeId,
    },
    InvalidUnfoldBody {
        node: NodeId,
        body_node: NodeId,
        reason: String,
    },
    InvalidParallel {
        node: NodeId,
        reason: String,
    },
    InvalidJoin {
        node: NodeId,
        reason: String,
    },
    InvalidDup {
        node: NodeId,
        reason: String,
    },
    InvalidLambda {
        node: NodeId,
        reason: String,
    },
    SpliceSlotPortMismatch {
        node: NodeId,
        direction: PortDirection,
        expected: Vec<PortType>,
        actual: Vec<PortType>,
    },
    SpliceSlotNotFound {
        slot: NodeId,
    },
    NotASpliceSlot {
        node: NodeId,
    },
    SpliceNodeIdCollision {
        node: NodeId,
    },
    SpliceBoundaryMismatch {
        slot: NodeId,
        direction: PortDirection,
        expected: Vec<PortType>,
        actual: Vec<PortType>,
    },
    SpliceSlotNotLive {
        slot: NodeId,
        reason: String,
    },
    SpliceBudgetExceeded {
        field: String,
        parent_limit: u64,
        requested: u64,
    },
    SubprogramInvalid {
        errors: Vec<ValidationError>,
    },
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyProgramId => f.write_str("program id must not be empty"),
            Self::EmptyProgram => f.write_str("program must contain at least one node"),
            Self::EmptyNodeId => f.write_str("node id must not be empty"),
            Self::DuplicateNodeId { node } => write!(f, "duplicate node id `{node}`"),
            Self::EmptyPortName { node, direction } => {
                write!(f, "node `{node}` has an empty {direction:?} port name")
            }
            Self::DuplicatePortName { node, port, direction } => {
                write!(f, "node `{node}` declares duplicate {direction:?} port `{port}`")
            }
            Self::UnknownEdgeNode { edge_index, node } => {
                write!(f, "edge #{edge_index} references unknown node `{node}`")
            }
            Self::UnknownEdgePort {
                edge_index,
                node,
                port,
                direction,
            } => write!(
                f,
                "edge #{edge_index} references unknown {direction:?} port `{port}` on node `{node}`"
            ),
            Self::SelfLoopEdge { edge_index, node } => {
                write!(f, "edge #{edge_index} forms a self-loop on node `{node}`")
            }
            Self::PortTypeMismatch {
                edge_index,
                from_node,
                from_port,
                from_ty,
                to_node,
                to_port,
                to_ty,
            } => write!(
                f,
                "edge #{edge_index} type mismatch: `{from_node}.{from_port}` ({from_ty:?}) -> `{to_node}.{to_port}` ({to_ty:?})"
            ),
            Self::CycleDetected { nodes } => {
                write!(f, "cycle detected involving nodes: {nodes:?}")
            }
            Self::InvalidBudget { field, reason } => {
                write!(f, "invalid budget `{field}`: {reason}")
            }
            Self::ZeroUnfoldMaxSteps { node } => {
                write!(f, "unfold node `{node}` must have max_steps > 0")
            }
            Self::InvalidUnfoldBody {
                node,
                body_node,
                reason,
            } => write!(f, "unfold node `{node}` has invalid body `{body_node}`: {reason}"),
            Self::InvalidParallel { node, reason } => {
                write!(f, "parallel node `{node}` is invalid: {reason}")
            }
            Self::InvalidJoin { node, reason } => {
                write!(f, "join node `{node}` is invalid: {reason}")
            }
            Self::InvalidDup { node, reason } => {
                write!(f, "dup node `{node}` is invalid: {reason}")
            }
            Self::InvalidLambda { node, reason } => {
                write!(f, "lambda node `{node}` is invalid: {reason}")
            }
            Self::SpliceSlotPortMismatch {
                node,
                direction,
                expected,
                actual,
            } => write!(
                f,
                "splice slot `{node}` {direction:?} ports {actual:?} do not match expected {expected:?}"
            ),
            Self::SpliceSlotNotFound { slot } => {
                write!(f, "splice slot `{slot}` was not found in parent program")
            }
            Self::NotASpliceSlot { node } => {
                write!(f, "node `{node}` is not a splice_slot")
            }
            Self::SpliceNodeIdCollision { node } => {
                write!(f, "sub-program node id `{node}` collides with parent program")
            }
            Self::SpliceBoundaryMismatch {
                slot,
                direction,
                expected,
                actual,
            } => write!(
                f,
                "splice into `{slot}` {direction:?} boundary mismatch: expected {expected:?}, got {actual:?}"
            ),
            Self::SpliceSlotNotLive { slot, reason } => {
                write!(f, "splice slot `{slot}` is not live: {reason}")
            }
            Self::SpliceBudgetExceeded {
                field,
                parent_limit,
                requested,
            } => write!(
                f,
                "splice budget `{field}` exceeded: requested {requested} > parent limit {parent_limit}"
            ),
            Self::SubprogramInvalid { errors } => {
                write!(f, "sub-program failed validation with {} error(s)", errors.len())
            }
        }
    }
}

impl std::error::Error for ValidationError {}

/// Unbound input ports of `program`, in deterministic node-and-port order.
///
/// Internal `Unfold` body nodes are owned by their enclosing `Unfold` node and
/// are excluded from external boundary ports.
pub fn boundary_inputs(program: &Program) -> Vec<(NodeId, PortSpec)> {
    let owned_bodies = unfold_body_nodes(program);
    let bound: BTreeSet<(&NodeId, &str)> = program
        .edges
        .iter()
        .map(|edge| (&edge.to_node, edge.to_port.as_str()))
        .collect();
    let mut result = Vec::new();
    for node in &program.nodes {
        if owned_bodies.contains(&node.id) {
            continue;
        }
        for port in &node.inputs {
            if !bound.contains(&(&node.id, port.name.as_str())) {
                result.push((node.id.clone(), port.clone()));
            }
        }
    }
    result
}

/// Unbound output ports of `program`, in deterministic node-and-port order.
///
/// Internal `Unfold` body nodes are owned by their enclosing `Unfold` node and
/// are excluded from external boundary ports.
pub fn boundary_outputs(program: &Program) -> Vec<(NodeId, PortSpec)> {
    let owned_bodies = unfold_body_nodes(program);
    let bound: BTreeSet<(&NodeId, &str)> = program
        .edges
        .iter()
        .map(|edge| (&edge.from_node, edge.from_port.as_str()))
        .collect();
    let mut result = Vec::new();
    for node in &program.nodes {
        if owned_bodies.contains(&node.id) {
            continue;
        }
        for port in &node.outputs {
            if !bound.contains(&(&node.id, port.name.as_str())) {
                result.push((node.id.clone(), port.clone()));
            }
        }
    }
    result
}

fn unfold_body_nodes(program: &Program) -> BTreeSet<NodeId> {
    program
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            NodeKind::Unfold { body_node, .. } => Some(body_node.clone()),
            _ => None,
        })
        .collect()
}

/// Statically validates a [`Program`]:
/// - non-empty program id and node set
/// - unique non-empty node IDs and unique port names per node direction
/// - valid edge endpoints and strict port-type compatibility (`from.ty == to.ty`)
/// - strict acyclicity (iteration is expressed solely via bounded `Unfold` with `max_steps > 0`)
/// - budget bounds (`max_turns > 0`, `max_parallel > 0`, and `max_ganglion_ticks > 0` if ganglions exist)
/// - `SpliceSlot`, `Parallel`, `Join`, `Dup`, and `Unfold` invariants
pub fn validate_program(program: &Program) -> Result<(), Vec<ValidationError>> {
    let mut errors = Vec::new();

    if program.id.trim().is_empty() {
        errors.push(ValidationError::EmptyProgramId);
    }
    if program.nodes.is_empty() {
        errors.push(ValidationError::EmptyProgram);
    }

    if program.budget.max_turns == 0 {
        errors.push(ValidationError::InvalidBudget {
            field: "max_turns".to_owned(),
            reason: "must be greater than 0".to_owned(),
        });
    }
    if program.budget.max_parallel == 0 {
        errors.push(ValidationError::InvalidBudget {
            field: "max_parallel".to_owned(),
            reason: "must be greater than 0".to_owned(),
        });
    }

    let has_ganglion = program
        .nodes
        .iter()
        .any(|node| matches!(node.kind, NodeKind::Ganglion { .. }));
    if has_ganglion && program.budget.max_ganglion_ticks == 0 {
        errors.push(ValidationError::InvalidBudget {
            field: "max_ganglion_ticks".to_owned(),
            reason: "must be greater than 0 when program contains ganglion nodes".to_owned(),
        });
    }

    let mut nodes_by_id: BTreeMap<NodeId, &Node> = BTreeMap::new();
    for node in &program.nodes {
        if node.id.0.trim().is_empty() {
            errors.push(ValidationError::EmptyNodeId);
            continue;
        }
        if nodes_by_id.insert(node.id.clone(), node).is_some() {
            errors.push(ValidationError::DuplicateNodeId { node: node.id.clone() });
        }

        validate_ports(&node.id, &node.inputs, PortDirection::Input, &mut errors);
        validate_ports(&node.id, &node.outputs, PortDirection::Output, &mut errors);
    }

    let mut incoming_edge_counts: BTreeMap<NodeId, usize> = BTreeMap::new();
    let mut outgoing_edge_counts: BTreeMap<NodeId, usize> = BTreeMap::new();
    let mut adjacency: BTreeMap<NodeId, BTreeSet<NodeId>> =
        nodes_by_id.keys().cloned().map(|id| (id, BTreeSet::new())).collect();

    for (edge_index, edge) in program.edges.iter().enumerate() {
        if edge.from_node == edge.to_node {
            errors.push(ValidationError::SelfLoopEdge {
                edge_index,
                node: edge.from_node.clone(),
            });
        }

        let from_node = nodes_by_id.get(&edge.from_node).copied();
        let to_node = nodes_by_id.get(&edge.to_node).copied();

        if from_node.is_none() {
            errors.push(ValidationError::UnknownEdgeNode {
                edge_index,
                node: edge.from_node.clone(),
            });
        }
        if to_node.is_none() && edge.to_node != edge.from_node {
            errors.push(ValidationError::UnknownEdgeNode {
                edge_index,
                node: edge.to_node.clone(),
            });
        }

        if let (Some(src), Some(dst)) = (from_node, to_node) {
            let from_spec = src.output_port(&edge.from_port);
            let to_spec = dst.input_port(&edge.to_port);

            if from_spec.is_none() {
                errors.push(ValidationError::UnknownEdgePort {
                    edge_index,
                    node: src.id.clone(),
                    port: edge.from_port.clone(),
                    direction: PortDirection::Output,
                });
            }
            if to_spec.is_none() {
                errors.push(ValidationError::UnknownEdgePort {
                    edge_index,
                    node: dst.id.clone(),
                    port: edge.to_port.clone(),
                    direction: PortDirection::Input,
                });
            }

            if let (Some(from_spec), Some(to_spec)) = (from_spec, to_spec)
                && from_spec.ty != to_spec.ty
            {
                errors.push(ValidationError::PortTypeMismatch {
                    edge_index,
                    from_node: src.id.clone(),
                    from_port: edge.from_port.clone(),
                    from_ty: from_spec.ty.clone(),
                    to_node: dst.id.clone(),
                    to_port: edge.to_port.clone(),
                    to_ty: to_spec.ty.clone(),
                });
            }

            *incoming_edge_counts.entry(dst.id.clone()).or_insert(0) += 1;
            *outgoing_edge_counts.entry(src.id.clone()).or_insert(0) += 1;
            if src.id != dst.id
                && let Some(neighbors) = adjacency.get_mut(&src.id)
            {
                neighbors.insert(dst.id.clone());
            }
        }
    }

    let mut claimed_unfold_bodies: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    for node in &program.nodes {
        match &node.kind {
            NodeKind::Unfold { max_steps, body_node } => {
                if *max_steps == 0 {
                    errors.push(ValidationError::ZeroUnfoldMaxSteps { node: node.id.clone() });
                }
                if body_node == &node.id {
                    errors.push(ValidationError::InvalidUnfoldBody {
                        node: node.id.clone(),
                        body_node: body_node.clone(),
                        reason: "body_node cannot reference the unfold node itself".to_owned(),
                    });
                } else if let Some(body) = nodes_by_id.get(body_node).copied() {
                    if matches!(
                        body.kind,
                        NodeKind::Ganglion { .. } | NodeKind::Parallel { .. } | NodeKind::Join { .. }
                    ) {
                        errors.push(ValidationError::InvalidUnfoldBody {
                            node: node.id.clone(),
                            body_node: body_node.clone(),
                            reason: "body_node must be a single-step node (turn, lambda, dup, branch, erase, unfold, or splice_slot)".to_owned(),
                        });
                    }
                    if incoming_edge_counts.get(body_node).copied().unwrap_or(0) > 0 {
                        errors.push(ValidationError::InvalidUnfoldBody {
                            node: node.id.clone(),
                            body_node: body_node.clone(),
                            reason:
                                "body_node is exclusively owned by unfold and cannot be the target of an external edge"
                                    .to_owned(),
                        });
                    }
                    if outgoing_edge_counts.get(body_node).copied().unwrap_or(0) > 0 {
                        errors.push(ValidationError::InvalidUnfoldBody {
                            node: node.id.clone(),
                            body_node: body_node.clone(),
                            reason:
                                "body_node is exclusively owned by unfold and cannot have outgoing edges; attach downstream edges to the unfold node instead"
                                    .to_owned(),
                        });
                    }
                    if let Some(previous_owner) = claimed_unfold_bodies.insert(body_node.clone(), node.id.clone()) {
                        errors.push(ValidationError::InvalidUnfoldBody {
                            node: node.id.clone(),
                            body_node: body_node.clone(),
                            reason: format!("body_node is already owned by unfold `{previous_owner}`"),
                        });
                    }
                    if let Some(neighbors) = adjacency.get_mut(&node.id) {
                        neighbors.insert(body_node.clone());
                    }
                } else {
                    errors.push(ValidationError::InvalidUnfoldBody {
                        node: node.id.clone(),
                        body_node: body_node.clone(),
                        reason: "body_node does not exist in program".to_owned(),
                    });
                }
            }
            NodeKind::Parallel { branches } => {
                if branches.is_empty() {
                    errors.push(ValidationError::InvalidParallel {
                        node: node.id.clone(),
                        reason: "branches must not be empty".to_owned(),
                    });
                }
                let mut seen = BTreeSet::new();
                for branch in branches {
                    if !seen.insert(branch) {
                        errors.push(ValidationError::InvalidParallel {
                            node: node.id.clone(),
                            reason: format!("duplicate branch `{branch}`"),
                        });
                        continue;
                    }
                    if branch == &node.id {
                        errors.push(ValidationError::InvalidParallel {
                            node: node.id.clone(),
                            reason: "branch cannot reference the parallel node itself".to_owned(),
                        });
                    } else if !nodes_by_id.contains_key(branch) {
                        errors.push(ValidationError::InvalidParallel {
                            node: node.id.clone(),
                            reason: format!("unknown branch node `{branch}`"),
                        });
                    } else if let Some(neighbors) = adjacency.get_mut(&node.id) {
                        neighbors.insert(branch.clone());
                    }
                }
            }
            NodeKind::Join { expected } => {
                if *expected == 0 {
                    errors.push(ValidationError::InvalidJoin {
                        node: node.id.clone(),
                        reason: "expected must be greater than 0".to_owned(),
                    });
                } else {
                    let incoming = incoming_edge_counts.get(&node.id).copied().unwrap_or(0);
                    if node.inputs.len() < *expected && incoming < *expected {
                        errors.push(ValidationError::InvalidJoin {
                            node: node.id.clone(),
                            reason: format!(
                                "expected {expected} inputs, but node declares {} input port(s) and receives {incoming} incoming edge(s)",
                                node.inputs.len()
                            ),
                        });
                    }
                }
            }
            NodeKind::Dup { cache_key } => {
                if cache_key.trim().is_empty() {
                    errors.push(ValidationError::InvalidDup {
                        node: node.id.clone(),
                        reason: "cache_key must not be empty".to_owned(),
                    });
                }
            }
            NodeKind::SpliceSlot {
                expected_in,
                expected_out,
            } => {
                let actual_in: Vec<PortType> = node.inputs.iter().map(|port| port.ty.clone()).collect();
                if actual_in != *expected_in {
                    errors.push(ValidationError::SpliceSlotPortMismatch {
                        node: node.id.clone(),
                        direction: PortDirection::Input,
                        expected: expected_in.clone(),
                        actual: actual_in,
                    });
                }
                let actual_out: Vec<PortType> = node.outputs.iter().map(|port| port.ty.clone()).collect();
                if actual_out != *expected_out {
                    errors.push(ValidationError::SpliceSlotPortMismatch {
                        node: node.id.clone(),
                        direction: PortDirection::Output,
                        expected: expected_out.clone(),
                        actual: actual_out,
                    });
                }
            }
            NodeKind::Lambda {
                runtime,
                code_ref,
                timeout_seconds,
                memory_mb,
                cache_key,
            } => {
                if code_ref.trim().is_empty() {
                    errors.push(ValidationError::InvalidLambda {
                        node: node.id.clone(),
                        reason: "code_ref must not be empty".to_owned(),
                    });
                }
                if !(MIN_LAMBDA_TIMEOUT_SECONDS..=MAX_LAMBDA_TIMEOUT_SECONDS).contains(timeout_seconds) {
                    errors.push(ValidationError::InvalidLambda {
                        node: node.id.clone(),
                        reason: format!(
                            "timeout_seconds ({timeout_seconds}) must be within {MIN_LAMBDA_TIMEOUT_SECONDS}..={MAX_LAMBDA_TIMEOUT_SECONDS}"
                        ),
                    });
                }
                let effective_memory_mb = runtime.effective_memory_mb(*memory_mb);
                let (min_mb, max_mb) = runtime.memory_range_mb();
                if !(min_mb..=max_mb).contains(&effective_memory_mb) {
                    errors.push(ValidationError::InvalidLambda {
                        node: node.id.clone(),
                        reason: format!(
                            "memory_mb ({effective_memory_mb}) must be within {min_mb}..={max_mb} for {runtime:?}"
                        ),
                    });
                }
                if let Some(key) = cache_key
                    && key.trim().is_empty()
                {
                    errors.push(ValidationError::InvalidLambda {
                        node: node.id.clone(),
                        reason: "cache_key must not be empty when set".to_owned(),
                    });
                }
            }
            NodeKind::Ganglion { .. } | NodeKind::Turn { .. } | NodeKind::Branch { .. } | NodeKind::Erase => {}
        }
    }

    for node in &program.nodes {
        if let NodeKind::Parallel { branches } = &node.kind {
            for branch in branches {
                if let Some(owner) = claimed_unfold_bodies.get(branch) {
                    errors.push(ValidationError::InvalidUnfoldBody {
                        node: owner.clone(),
                        body_node: branch.clone(),
                        reason: format!(
                            "body_node is exclusively owned by unfold `{owner}` and cannot appear in parallel `{}` branches",
                            node.id
                        ),
                    });
                }
            }
        }
    }

    if let Some(cycle_nodes) = detect_cycle(&adjacency) {
        errors.push(ValidationError::CycleDetected { nodes: cycle_nodes });
    }

    if errors.is_empty() { Ok(()) } else { Err(errors) }
}

fn validate_ports(node: &NodeId, ports: &[PortSpec], direction: PortDirection, errors: &mut Vec<ValidationError>) {
    let mut seen = BTreeSet::new();
    for port in ports {
        if port.name.trim().is_empty() {
            errors.push(ValidationError::EmptyPortName {
                node: node.clone(),
                direction,
            });
            continue;
        }
        if !seen.insert(port.name.as_str()) {
            errors.push(ValidationError::DuplicatePortName {
                node: node.clone(),
                port: port.name.clone(),
                direction,
            });
        }
    }
}

/// Deterministic Kahn's topological sort; returns remaining nodes if a cycle exists.
fn detect_cycle(adjacency: &BTreeMap<NodeId, BTreeSet<NodeId>>) -> Option<Vec<NodeId>> {
    let mut in_degree: BTreeMap<NodeId, usize> = adjacency.keys().cloned().map(|id| (id, 0)).collect();
    for targets in adjacency.values() {
        for target in targets {
            if let Some(deg) = in_degree.get_mut(target) {
                *deg += 1;
            }
        }
    }

    let mut ready: BTreeSet<NodeId> = in_degree
        .iter()
        .filter(|(_, deg)| **deg == 0)
        .map(|(id, _)| id.clone())
        .collect();
    let mut visited = 0usize;

    while let Some(node) = ready.pop_first() {
        visited += 1;
        if let Some(targets) = adjacency.get(&node) {
            for target in targets {
                if let Some(deg) = in_degree.get_mut(target) {
                    *deg -= 1;
                    if *deg == 0 {
                        ready.insert(target.clone());
                    }
                }
            }
        }
    }

    if visited == adjacency.len() {
        None
    } else {
        let remaining = in_degree
            .into_iter()
            .filter_map(|(id, deg)| (deg > 0).then_some(id))
            .collect();
        Some(remaining)
    }
}

/// Validates grafting `sub` into `slot` of `parent`:
/// - `slot` exists in `parent` and is a `NodeKind::SpliceSlot`
/// - `sub` itself passes `validate_program`
/// - zero node ID collisions between `parent` and `sub`
/// - `sub` boundary input and output port types match `slot`'s `expected_in` and `expected_out`
/// - `sub`'s budget fits within `parent`'s `ProgramBudget` (and `parent.budget.max_splices > 0`)
pub fn validate_splice(parent: &Program, slot: &NodeId, sub: &Program) -> Result<(), Vec<ValidationError>> {
    let mut errors = Vec::new();

    let Some(slot_node) = parent.node(slot) else {
        errors.push(ValidationError::SpliceSlotNotFound { slot: slot.clone() });
        return Err(errors);
    };

    let (expected_in, expected_out) = match &slot_node.kind {
        NodeKind::SpliceSlot {
            expected_in,
            expected_out,
        } => (expected_in, expected_out),
        _ => {
            errors.push(ValidationError::NotASpliceSlot { node: slot.clone() });
            return Err(errors);
        }
    };

    if let Err(sub_errors) = validate_program(sub) {
        errors.push(ValidationError::SubprogramInvalid { errors: sub_errors });
    }

    let parent_ids: BTreeSet<&NodeId> = parent.nodes.iter().map(|node| &node.id).collect();
    for sub_node in &sub.nodes {
        if parent_ids.contains(&sub_node.id) {
            errors.push(ValidationError::SpliceNodeIdCollision {
                node: sub_node.id.clone(),
            });
        }
    }

    let actual_in: Vec<PortType> = boundary_inputs(sub).into_iter().map(|(_, spec)| spec.ty).collect();
    if actual_in != *expected_in {
        errors.push(ValidationError::SpliceBoundaryMismatch {
            slot: slot.clone(),
            direction: PortDirection::Input,
            expected: expected_in.clone(),
            actual: actual_in,
        });
    }

    let actual_out: Vec<PortType> = boundary_outputs(sub).into_iter().map(|(_, spec)| spec.ty).collect();
    if actual_out != *expected_out {
        errors.push(ValidationError::SpliceBoundaryMismatch {
            slot: slot.clone(),
            direction: PortDirection::Output,
            expected: expected_out.clone(),
            actual: actual_out,
        });
    }

    if let Some(owner_unfold) = parent.nodes.iter().find(|node| {
        matches!(
            &node.kind,
            NodeKind::Unfold { body_node, .. } if body_node == slot
        )
    }) {
        let sub_bodies = unfold_body_nodes(sub);
        let top_level: Vec<&Node> = sub.nodes.iter().filter(|node| !sub_bodies.contains(&node.id)).collect();
        if top_level.len() != 1
            || matches!(
                top_level[0].kind,
                NodeKind::Ganglion { .. } | NodeKind::Parallel { .. } | NodeKind::Join { .. }
            )
        {
            errors.push(ValidationError::InvalidUnfoldBody {
                node: owner_unfold.id.clone(),
                body_node: slot.clone(),
                reason: "sub-program spliced into an unfold body must have a single top-level single-step node"
                    .to_owned(),
            });
        }
        let has_external_edge = parent
            .edges
            .iter()
            .any(|edge| &edge.to_node == slot || &edge.from_node == slot);
        let in_parallel = parent.nodes.iter().any(|node| {
            matches!(
                &node.kind,
                NodeKind::Parallel { branches } if branches.contains(slot)
            )
        });
        if has_external_edge || in_parallel {
            errors.push(ValidationError::InvalidUnfoldBody {
                node: owner_unfold.id.clone(),
                body_node: slot.clone(),
                reason: "unfold body slot must be exclusively owned by its unfold node".to_owned(),
            });
        }
    }

    if parent.budget.max_splices == 0 {
        errors.push(ValidationError::SpliceBudgetExceeded {
            field: "max_splices".to_owned(),
            parent_limit: 0,
            requested: 1,
        });
    }
    if sub.budget.max_turns > parent.budget.max_turns {
        errors.push(ValidationError::SpliceBudgetExceeded {
            field: "max_turns".to_owned(),
            parent_limit: u64::from(parent.budget.max_turns),
            requested: u64::from(sub.budget.max_turns),
        });
    }
    if sub.budget.max_ganglion_ticks > parent.budget.max_ganglion_ticks {
        errors.push(ValidationError::SpliceBudgetExceeded {
            field: "max_ganglion_ticks".to_owned(),
            parent_limit: parent.budget.max_ganglion_ticks,
            requested: sub.budget.max_ganglion_ticks,
        });
    }
    if sub.budget.max_parallel > parent.budget.max_parallel {
        errors.push(ValidationError::SpliceBudgetExceeded {
            field: "max_parallel".to_owned(),
            parent_limit: u64::from(parent.budget.max_parallel),
            requested: u64::from(sub.budget.max_parallel),
        });
    }
    if sub.budget.max_splices > parent.budget.max_splices {
        errors.push(ValidationError::SpliceBudgetExceeded {
            field: "max_splices".to_owned(),
            parent_limit: u64::from(parent.budget.max_splices),
            requested: u64::from(sub.budget.max_splices),
        });
    }

    if errors.is_empty() { Ok(()) } else { Err(errors) }
}
