//! Defunctionalized typed port-graph workflow IR, static validator, and pure
//! [`control_effect::machine::Machine`] reducer.
//!
//! Workflow programs are serializable, inspectable port graphs with zero
//! runtime closures. Dual-speed actors (`Ganglion` fast reflexes and `Turn`
//! deliberative LLM steps), optimal sharing (`Dup`), explicit cancellation
//! (`Erase`), bounded iteration (`Unfold`), and typed runtime expansion
//! (`SpliceSlot`) all execute through a deterministic pure state machine.

pub mod ir;
pub mod machine;
pub mod validate;

pub use ir::{
    DEFAULT_LAMBDA_TIMEOUT_SECONDS, DEFAULT_RUST_LAMBDA_MEMORY_MB, DEFAULT_SCRIPT_LAMBDA_MEMORY_MB, Edge,
    LambdaRuntime, MAX_LAMBDA_TIMEOUT_SECONDS, MAX_RUST_LAMBDA_MEMORY_MB, MAX_SCRIPT_LAMBDA_MEMORY_MB,
    MIN_LAMBDA_TIMEOUT_SECONDS, MIN_RUST_LAMBDA_MEMORY_MB, MIN_SCRIPT_LAMBDA_MEMORY_MB, Node, NodeId, NodeKind,
    PortSpec, PortType, Program, ProgramBudget, Verdict,
};
pub use machine::{Effect, Event, MemoEntry, NodeStatus, ProgramMachine, ProgramState, ProgramStatus, UnfoldProgress};
pub use validate::{
    PortDirection, ValidationError, boundary_inputs, boundary_outputs, validate_program, validate_splice,
};

#[cfg(test)]
mod tests;
