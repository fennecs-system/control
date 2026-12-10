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

pub use ir::{Edge, LambdaRuntime, Node, NodeId, NodeKind, PortSpec, PortType, Program, ProgramBudget, Verdict};
pub use machine::{Effect, Event, MemoEntry, NodeStatus, ProgramMachine, ProgramState, ProgramStatus, UnfoldProgress};
pub use validate::{
    PortDirection, ValidationError, boundary_inputs, boundary_outputs, validate_program, validate_splice,
};

#[cfg(test)]
mod tests;
