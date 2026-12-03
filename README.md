# formoxus

**Headless, statically typed form management and validation facade for Dioxus (Web WASM and Blitz Native), powered by `formcore`.**

[![Crates.io](https://img.shields.io/crates/v/formoxus.svg)](https://crates.io/crates/formoxus)
[![docs.rs](https://docs.rs/formoxus/badge.svg)](https://docs.rs/formoxus)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](https://github.com/techton7/formoxus/blob/main/LICENSE-MIT)

## Overview

`formoxus` provides a headless, statically typed form management layer for Dioxus (`0.8.0-alpha.4`) over [`formcore`](https://github.com/techton7/formcore). It targets both Web (WASM) and Blitz Native with `#![forbid(unsafe_code)]`, zero `web-sys`, and zero `tokio` dependencies in library code.

Key capabilities:

- **Fine-grained reactive handles (`handles`)**: `Copy + Clone + PartialEq` `FormHandle`, `FieldHandle`, `CollectionHandle`, `CollectionItemHandle`, and `ItemFieldHandle` isolate sibling re-renders per field and collection item.
- **Owner-scoped lifecycle hooks (`hooks`)**: `use_form`, `use_form_with`, `use_form_with_error`, `FormProvider`, `use_form_provider`, `use_form_context`, `try_use_form_context`, and `use_field_listener` ensure child unmounts never dispose the parent form runtime.
- **Managed async validation & submission (`submit`, `tasks`)**: Re-entrancy-safe 4-phase commit and async submission guards (`ManagedSubmitResult`, `DioxusTaskRunner`, `InlineTestSpawner`).
- **Re-exported `#[derive(Form)]` & `formcore` model types**: Single-crate import via `formoxus::prelude::*`.

## Workspace Crates

| Crate | Description |
|---|---|
| `formoxus` | Core Dioxus (`0.8.0-alpha.4`) headless form hooks, handles, reactive store, and managed async submission runtime. |
| `formoxus-fullstack` | Dioxus Fullstack submit lifecycle helpers (`FormHandleFullstackExt`, `ServerSubmitOutcome`, `FullstackSubmitResult`) and structured `ServerFnError` / `CapturedError` extractors. |

## Quick Start

```toml
[dependencies]
dioxus = "0.8.0-alpha.4"
formoxus = "0.1"
```

```rust
use dioxus::prelude::*;
use formoxus::prelude::*;

#[derive(Clone, Debug, Default, PartialEq, Form)]
struct LoginForm {
    email: String,
}

#[component]
fn App() -> Element {
    let form = use_form_with(LoginForm::default, |core| {
        core.register_sync_field_validator(
            LoginForm::fields().email(),
            ValidationTrigger::CHANGE,
            |email, _| {
                if email.contains('@') {
                    vec![]
                } else {
                    vec!["Enter a valid email address".to_owned()]
                }
            },
        );
    });

    let email = form.field(LoginForm::fields().email());
    let errors = email.visible_errors();

    rsx! {
        input {
            value: "{email.value()}",
            oninput: move |evt| email.set_value(evt.value()),
        }
        for err in errors {
            p { "{err}" }
        }
    }
}
```

## Feature Flags

### `formoxus`

- `default = []`
- `serde`: Enables `formcore/serde` and re-exports `FormStateSnapshot`.

### `formoxus-fullstack`

- `default = ["dioxus-fullstack"]`
- `dioxus-fullstack`: Enables Dioxus `0.8` `ServerFnError` and `dioxus::CapturedError` structured extractors via `dioxus-fullstack-core`.
- `vld`: Enables direct `vld` (`0.9`) / `formcore-vld` error extraction bridges (`extract_vld_server_error`, `extract_vld_error`, `extract_vld_error_submit_errors`).

## Related Crates

- [`formcore`](https://github.com/techton7/formcore) — Pure-Rust `#![no_std]` headless form state machine, typed paths, and validation adapters (`formcore-derive`, `formcore-garde`, `formcore-validator`, `formcore-vld`).

## License

Dual-licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](https://github.com/techton7/formoxus/blob/main/LICENSE-APACHE))
- MIT license ([LICENSE-MIT](https://github.com/techton7/formoxus/blob/main/LICENSE-MIT))

at your option.
