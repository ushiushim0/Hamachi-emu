//! Hayate's vCPU (docs/CPU.md): its state, faults in translated code, and (next) the translator
//! and dispatcher.
pub mod cache;
pub mod dispatch;
pub mod enter;
pub mod fault;
pub mod memop;
pub mod operands;
pub mod state;
pub mod sys;
pub mod translate;
