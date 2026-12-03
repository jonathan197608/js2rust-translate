//! The static-scanner family: every scan_* / collect_* pass installed via
//! `install_body_hints` plus their walkers. The pub(crate) items are consumed by
//! mod.rs / nested_fn.rs / lib_fn.rs through `pub(crate) use self::scan::*;` (via
//! stmt.rs re-export); the internal collect_*/is_* helpers stay private.

mod borrow_use;
mod json_hints;
mod mut_targets;
mod num_str_hints;
mod rust_spelling;
mod terminates;
mod usage;

pub(super) use json_hints::*;
pub(super) use usage::*;

pub(crate) use borrow_use::{RefSite, ident_dead_after, scan_for_of_consume, scan_ident_ref_spans};
pub(crate) use terminates::{
    body_never_falls_through, every_arm_ends_in_return, try_tail_diverges,
};

pub(crate) use json_hints::{
    install_body_hints, scan_date_set_roots, scan_date_set_roots_spans, scan_json_arr_hints,
    scan_json_index_hints, scan_json_map_hints, scan_json_slot_hints, scan_json_var_hints,
    scan_json_vec_hints, scan_member_write_hints, scan_null_arr_hints,
};
pub(crate) use mut_targets::expression_write_roots as scan_expression_write_roots;
pub(crate) use mut_targets::lvalue_root;
pub(crate) use mut_targets::member_root;
pub(crate) use mut_targets::{
    WbEntry, scan_alias_write_pairs, scan_iter_write_through_roots,
    scan_iter_write_through_roots_spans, scan_member_vec_part_writes, scan_mut_binding_layout,
    scan_mut_targets, scan_names_writeback, scan_param_writeback,
};
pub(crate) use num_str_hints::{scan_float_var_hints, scan_num_var_hints, scan_str_var_hints};
pub(crate) use rust_spelling::{binding_spelling, scan_rust_spelling};
pub(crate) use usage::{scan_local_fn_names, scan_template_vars};
