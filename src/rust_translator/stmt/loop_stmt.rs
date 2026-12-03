//! Loop and callback lowering: iter_callback / the four inlined forEach
//! shapes / for-of / for-in / emit_for_of_body, the entry-loop helpers,
//! exec-while and while. Pure move from stmt.rs; pub(crate) items
//! (arrow_writes_param / loop_body_writes_elem) stay crate-visible for
//! array_ops.rs via the stmt re-export.

mod classic;
mod entries;
mod for_of_in;
mod foreach;

pub(super) use classic::*;
pub(super) use entries::*;
pub(super) use for_of_in::*;
pub(super) use foreach::*;

pub(crate) use foreach::{arrow_writes_param, loop_body_writes_elem};
