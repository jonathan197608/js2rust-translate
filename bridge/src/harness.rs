//! harness.rs — std-only scaffolding for deeply recursive evaluation.
//!
//! Rhai's recursive-descent parser + deeply nested translated scripts
//! (js_index/js_add/js_truthy wrappers + long member chains) need far more
//! stack than the Windows 1MB main-thread default (and the small libtest
//! thread stacks). Production embedders of the global runtime and the test
//! suites share this constraint, so the big-stack spawn lives here instead
//! of being duplicated per test binary.
//!
//! tokio is intentionally NOT a dependency of this crate — callers that need
//! an async context build their runtime inside the closure (see
//! `<corpus>/tests/verify_semantic.rs`).

/// Stack size for script compilation/evaluation threads. 64MB comfortably
/// covers the deepest translated corpus scripts in debug builds.
pub const BIG_STACK_SIZE: usize = 64 * 1024 * 1024;

/// Run `f` on a dedicated 64MB-stack thread and join.
///
/// Panics if the thread cannot be spawned or if `f` panics (panic payload
/// resumed on the calling thread).
pub fn run_on_big_stack<F, T>(f: F) -> T
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    std::thread::Builder::new()
        .stack_size(BIG_STACK_SIZE)
        .spawn(f)
        .expect("spawn big-stack worker thread")
        .join()
        .expect("big-stack worker panicked")
}
