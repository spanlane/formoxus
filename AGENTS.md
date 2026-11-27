# `formoxus` Workspace Instructions

Headless, statically typed Dioxus `0.8` facade over `formcore` targeting both Web WASM and Blitz Native.

## Architecture Invariants

- **`#![forbid(unsafe_code)]` & Platform Purity**: Depend only on the `dioxus` facade crate (`default-features = false, features = ["hooks", "signals", "html"]`) and `futures-timer = { version = "3.0", features = ["wasm-bindgen"] }`. Never add `web-sys`, `tokio`, or `VirtualDom`/`VNode` dependencies to library code.
- **Zero UI-Kit Coupling**: Maintain zero dependency on `monoxus` or `shadcn-dioxus`. DOM markup, ARIA wiring, and `<button type="reset">` click-to-`form.reset()` bindings remain caller/UI responsibilities.
- **`Copy + PartialEq` Handles & Deduplicated Slots**: `FormHandle<M, E>`, `FieldHandle<M, V, E>`, `CollectionHandle<M, I, E>`, `CollectionItemHandle<M, I, E>`, and `ItemFieldHandle<M, V, E>` are `Copy + Clone + PartialEq` with zero bounds on `M`/`V`/`E`. `FieldSlot<M, V>` caches `ReadSignal<V>` in a `OnceCell` under the owning scope's `Owner`.
- **4-Phase Borrow-Drop Discipline**: Never call `CopyValue::write()` on `FormRuntime` after construction. Every state mutation executes:
  1. Mutate `FormCore` + sync materialized `FieldSlot`s -> drop `FormCore` borrow.
  2. Execute `FormEffect`s against `TaskSpawner` -> drop task runner borrow.
  3. Snapshot dirty `Subscribers` from `DirtySet` -> drop `FormReactivity` & runtime borrows -> `mark_dirty()`.
  4. Clone matching listener callbacks -> drop all runtime borrows -> invoke via `try_borrow_mut()` with explicit re-entrancy diagnostics.
- **Owner-Only Cleanup & Out-of-Scope Re-Entry**: `use_form*` hooks register `use_hook_with_cleanup` exclusively on the owning component; child components receiving `Copy` handles never dispose the form. `DioxusTaskRunner` stores `(Option<Weak<Runtime>>, ScopeId)` with an `active` guard and enters `rt.in_scope(owner_scope, || dioxus::core::spawn(...))` when called outside an active VDOM scope.

## Validation Commands

- Library check: `cargo check --lib`
- WASM check: `cargo check --target wasm32-unknown-unknown`
- Zero `web-sys` check: `cargo tree -p formoxus -i web-sys`
- Integration tests (`tests/all.rs`): `cargo test`
