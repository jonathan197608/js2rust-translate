//! Array-method lowering: search/map/reduce/sort/concat families over the
//! receiver JsValue shapes (Vec<String>, JsonVec, CardJson, projection
//! struct lists), incl. the JSON array-source recognisers shared with stmt.rs.
//! Pure move from expr.rs; item visibility unchanged (pub(crate) items are
//! re-exported from expr via `pub(crate) use self::array_ops::*;`).

mod map;
mod reduce;
mod search;
mod sort;
mod sources;

pub(super) use map::*;
pub(super) use reduce::*;
pub(super) use search::*;
pub(super) use sort::*;

pub(crate) use sort::translate_json_chain_sort_stmt;
pub(super) use sources::*;
pub(crate) use sources::{
    json_array_source, json_array_source_mut, struct_list_foreach_source, StructForeachSource,
};
