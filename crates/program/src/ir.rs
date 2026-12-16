//! Serializable, defunctionalized typed port-graph workflow IR.
//!
//! Zero runtime closures: every node, port, edge, loop bound, and resource
//! budget is plain data that can be validated statically, serialized to JSON,
//! persisted across restarts, and safely spliced at runtime.

use serde::{Deserialize, Serialize};
use std::fmt;

/// One immutable file within a published output. The receiving host must
/// authorize the selection before resolving it. No host path or grants travel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileRef {
    pub artifact: String,
    pub path: String,
}

/// Typed wire contract between ports in a workflow graph.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortType {
    Unit,
    Text,
    Json,
    Metric,
    Signal,
    Artifact,
    Verdict,
    Product(Vec<PortType>),
}

/// Named, typed port declared on a node.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PortSpec {
    pub name: String,
    pub ty: PortType,
}

impl PortSpec {
    pub fn new(name: impl Into<String>, ty: PortType) -> Self {
        Self { name: name.into(), ty }
    }
}

/// Unique identifier for a node within a [`Program`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NodeId(pub String);

impl NodeId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for NodeId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl From<String> for NodeId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

/// Directed connection from one node's output port to another node's input port.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Edge {
    pub from_node: NodeId,
    pub from_port: String,
    pub to_node: NodeId,
    pub to_port: String,
}

impl Edge {
    pub fn new(
        from_node: impl Into<NodeId>,
        from_port: impl Into<String>,
        to_node: impl Into<NodeId>,
        to_port: impl Into<String>,
    ) -> Self {
        Self {
            from_node: from_node.into(),
            from_port: from_port.into(),
            to_node: to_node.into(),
            to_port: to_port.into(),
        }
    }
}

/// Structured outcome reported by a completed turn or branch evaluation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Continue,
    #[default]
    Done,
    Reject,
}

pub const MIN_LAMBDA_TIMEOUT_SECONDS: u32 = 1;
pub const DEFAULT_MAX_LAMBDA_TIMEOUT_SECONDS: u32 = 60;
pub const DEFAULT_LAMBDA_TIMEOUT_SECONDS: u32 = 15;
pub const MIN_SCRIPT_LAMBDA_MEMORY_MB: u32 = 32;
pub const DEFAULT_SCRIPT_LAMBDA_MEMORY_MB: u32 = 128;
pub const MIN_RUST_LAMBDA_MEMORY_MB: u32 = 256;
pub const DEFAULT_RUST_LAMBDA_MEMORY_MB: u32 = 512;
pub const DEFAULT_MAX_LAMBDA_MEMORY_MB: u32 = 12_288;

/// Supported deterministic sandbox runtimes for [`NodeKind::Lambda`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LambdaRuntime {
    Sh,
    Python,
    Node,
    Rust,
}

impl LambdaRuntime {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sh => "sh",
            Self::Python => "python",
            Self::Node => "node",
            Self::Rust => "rust",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "sh" => Some(Self::Sh),
            "python" => Some(Self::Python),
            "node" => Some(Self::Node),
            "rust" => Some(Self::Rust),
            _ => None,
        }
    }

    pub const fn default_memory_mb(self) -> u32 {
        match self {
            Self::Sh | Self::Python | Self::Node => DEFAULT_SCRIPT_LAMBDA_MEMORY_MB,
            Self::Rust => DEFAULT_RUST_LAMBDA_MEMORY_MB,
        }
    }

    pub const fn min_memory_mb(self) -> u32 {
        match self {
            Self::Sh | Self::Python | Self::Node => MIN_SCRIPT_LAMBDA_MEMORY_MB,
            Self::Rust => MIN_RUST_LAMBDA_MEMORY_MB,
        }
    }

    pub const fn effective_memory_mb(self, requested: Option<u32>) -> u32 {
        match requested {
            Some(mb) => mb,
            None => self.default_memory_mb(),
        }
    }
}

const fn default_lambda_timeout_seconds() -> u32 {
    DEFAULT_LAMBDA_TIMEOUT_SECONDS
}

/// Defunctionalized behavior of a node in a workflow graph.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NodeKind {
    /// Fast deterministic reflex/watcher emitting `Signal` / `Metric` on threshold.
    Ganglion {
        watch_ref: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        threshold: Option<String>,
    },
    /// Slow deliberative LLM turn.
    Turn {
        role: String,
        prompt: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_hint: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_key: Option<String>,
    },
    /// Fast deterministic sandboxed code snippet (ephemeral container, zero LLM tokens).
    Lambda {
        runtime: LambdaRuntime,
        code_ref: String,
        #[serde(default = "default_lambda_timeout_seconds")]
        timeout_seconds: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        memory_mb: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_key: Option<String>,
    },
    /// Fan-out to multiple parallel branch nodes.
    Parallel { branches: Vec<NodeId> },
    /// Fan-in barrier waiting for `expected` inputs before firing.
    Join { expected: usize },
    /// Conditional router selecting an output branch by verdict or payload truthiness.
    Branch { on_verdict: bool },
    /// Content-addressed optimal sharing / memoization node.
    Dup { cache_key: String },
    /// Explicit cancellation propagation sink.
    Erase,
    /// Bounded loop repeating `body_node` until `Verdict::Done` or `max_steps`.
    Unfold { max_steps: u32, body_node: NodeId },
    /// Typed slot for organic runtime sub-program expansion.
    SpliceSlot {
        expected_in: Vec<PortType>,
        expected_out: Vec<PortType>,
    },
}

/// A single vertex in the typed port graph.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    pub id: NodeId,
    pub kind: NodeKind,
    #[serde(default)]
    pub inputs: Vec<PortSpec>,
    #[serde(default)]
    pub outputs: Vec<PortSpec>,
}

impl Node {
    pub fn new(id: impl Into<NodeId>, kind: NodeKind, inputs: Vec<PortSpec>, outputs: Vec<PortSpec>) -> Self {
        Self {
            id: id.into(),
            kind,
            inputs,
            outputs,
        }
    }

    pub fn input_port(&self, name: &str) -> Option<&PortSpec> {
        self.inputs.iter().find(|port| port.name == name)
    }

    pub fn output_port(&self, name: &str) -> Option<&PortSpec> {
        self.outputs.iter().find(|port| port.name == name)
    }
}

/// Hard execution bounds enforced by static validation and [`crate::machine::ProgramMachine`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramBudget {
    pub max_turns: u32,
    pub max_ganglion_ticks: u64,
    pub max_parallel: u16,
    pub max_splices: u16,
}

/// Complete defunctionalized workflow program.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Program {
    pub id: String,
    pub version: u32,
    pub nodes: Vec<Node>,
    #[serde(default)]
    pub edges: Vec<Edge>,
    pub budget: ProgramBudget,
}

impl Program {
    pub fn node(&self, id: &NodeId) -> Option<&Node> {
        self.nodes.iter().find(|node| &node.id == id)
    }
}
