//! Derivation of model-visible history items from the engine event stream.
//!
//! The projector implementation lives in `rove-state` beside `TraceWriter`;
//! this module retains the crate-internal re-export path.

#[allow(unused_imports)]
pub(crate) use rove_state::state::history_projection::HistoryProjector;
