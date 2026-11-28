#![allow(non_snake_case)]

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use dioxus::prelude::*;
use formcore::{
    ExternalPathSchema, Form as FormModel, SubmissionSnapshot, SubmitErrors, SubmitIntent,
    ValidationTrigger,
};
use formcore_garde::GardeValidationExt;
use formcore_validator::ValidatorValidationExt;
use formcore_vld::VldValidationExt;
use formoxus::{
    CollectionHandle, CollectionItemHandle, FieldHandle, Form, FormHandle, use_form_with,
};
use formoxus_fullstack::{
    FormHandleFullstackExt, FullstackSubmitResult, ServerFnError, ServerSubmitOutcome,
    extract_vld_server_errors, server_fn_error_to_submit_errors,
};
use serde::{Deserialize, Serialize};
use validator::Validate as _;

const PLAYGROUND_STYLE: &str = r#"
* { box-sizing: border-box; }
body {
    margin: 0;
    padding: 20px;
    font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
    background: #f8fafc;
    color: #0f172a;
    line-height: 1.4;
}
.container {
    max-width: 820px;
    margin: 0 auto;
    display: flex;
    flex-direction: column;
    gap: 16px;
}
h1 {
    margin: 0 0 4px 0;
    font-size: 22px;
}
h2 {
    margin: 0 0 10px 0;
    font-size: 15px;
    color: #1e293b;
}
.section {
    background: #ffffff;
    border: 1px solid #cbd5e1;
    border-radius: 8px;
    padding: 14px 16px;
    display: flex;
    flex-direction: column;
    gap: 10px;
}
.field-row {
    display: flex;
    flex-direction: column;
    gap: 4px;
}
.field-header {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
}
label {
    font-weight: 600;
    font-size: 13px;
}
input {
    padding: 7px 10px;
    border: 1px solid #94a3b8;
    border-radius: 6px;
    font-size: 14px;
    background: #ffffff;
    color: #0f172a;
}
button {
    padding: 7px 12px;
    border: 1px solid #64748b;
    border-radius: 6px;
    background: #f1f5f9;
    color: #0f172a;
    font-size: 13px;
    cursor: pointer;
}
button.primary {
    background: #2563eb;
    border-color: #1d4ed8;
    color: #ffffff;
}
.badge {
    display: inline-block;
    padding: 2px 7px;
    border-radius: 999px;
    font-size: 12px;
    background: #e2e8f0;
    color: #334155;
}
.error {
    color: #dc2626;
    font-size: 12px;
    min-height: 16px;
}
.meta-grid {
    display: flex;
    flex-wrap: wrap;
    gap: 10px;
    font-size: 12px;
    color: #334155;
}
.actions {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
    align-items: center;
}
.item-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 8px;
}
.item-row {
    border: 1px solid #e2e8f0;
    border-radius: 6px;
    padding: 10px;
    display: flex;
    flex-direction: column;
    gap: 6px;
    background: #f8fafc;
}
"#;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Form, garde::Validate, validator::Validate)]
struct LineItem {
    #[garde(length(min = 2))]
    #[validate(length(min = 2, message = "Title must be at least 2 characters"))]
    title: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Form, garde::Validate, validator::Validate)]
struct PlaygroundForm {
    #[garde(length(min = 3))]
    #[validate(length(min = 3, message = "Username must be at least 3 characters"))]
    username: String,

    #[garde(contains("@"))]
    #[validate(email(message = "Invalid email address"))]
    email: String,

    #[garde(range(min = 18, max = 120))]
    #[validate(range(min = 18, max = 120, message = "Age must be between 18 and 120"))]
    age: u32,

    #[garde(length(min = 6))]
    #[validate(length(min = 6, message = "Password must be at least 6 characters"))]
    password: String,

    #[garde(skip)]
    confirm: String,

    #[garde(dive)]
    #[validate(nested)]
    items: Vec<LineItem>,
}

impl Default for PlaygroundForm {
    fn default() -> Self {
        Self {
            username: "alice".to_owned(),
            email: "alice@example.com".to_owned(),
            age: 30,
            password: "secret123".to_owned(),
            confirm: "secret123".to_owned(),
            items: vec![
                LineItem {
                    title: "First item".to_owned(),
                },
                LineItem {
                    title: "Second item".to_owned(),
                },
            ],
        }
    }
}

fn playground_path_schema() -> ExternalPathSchema {
    ExternalPathSchema::derived::<PlaygroundForm>()
        .with_collection("items", ExternalPathSchema::derived::<LineItem>())
}

async fn mock_submit_server_fn(
    snapshot: SubmissionSnapshot<PlaygroundForm, SubmitIntent>,
) -> Result<ServerSubmitOutcome<String, SubmitErrors<String>>, ServerFnError> {
    futures_timer::Delay::new(Duration::from_millis(800)).await;

    if snapshot.values.username == "server_reject" {
        let payload = vld::form::VldServerError {
            message: "Server validation failed".to_owned(),
            fields: vec![vld::form::FieldError {
                field: "username".to_owned(),
                message: "Server rejected username 'server_reject'".to_owned(),
            }],
        };
        return Err(ServerFnError::ServerError {
            code: 422,
            message: "validation failed".to_owned(),
            details: Some(serde_json::to_value(payload).expect("serialize VldServerError")),
        });
    }

    Ok(ServerSubmitOutcome::Accepted(format!(
        "Saved {}",
        snapshot.values.username
    )))
}

#[component]
fn App() -> Element {
    let form = use_form_with(PlaygroundForm::default, |core| {
        let fields = PlaygroundForm::fields();
        let schema = playground_path_schema();

        // 1. Sync linked-field validator for confirm == password
        core.register_sync_field_validator(
            fields.confirm(),
            ValidationTrigger::CHANGE | ValidationTrigger::BLUR | ValidationTrigger::SUBMIT,
            |confirm, model| {
                if confirm != &model.password {
                    vec!["Passwords do not match".to_owned()]
                } else {
                    Vec::new()
                }
            },
        );
        core.on_change_listen_to(
            fields.confirm().identity().clone(),
            fields.password().identity().clone(),
        );

        // 2. Ecosystem adapter 1: formcore-garde
        core.garde_validation()
            .triggers(ValidationTrigger::CHANGE | ValidationTrigger::SUBMIT)
            .schema(schema.clone())
            .register_string_errors();

        // 3. Ecosystem adapter 2: formcore-validator
        core.validator_validation()
            .triggers(ValidationTrigger::CHANGE | ValidationTrigger::SUBMIT)
            .schema(schema.clone())
            .register_string_errors();

        // 4. Ecosystem adapter 3: formcore-vld
        let vld_schema = vld::object()
            .field("username", vld::string().min(3))
            .field("email", vld::string().email())
            .field("age", vld::number().int().min(18).max(120))
            .field("password", vld::string().min(6))
            .field(
                "items",
                vld::array(vld::object().field("title", vld::string().min(2))),
            );
        core.vld_validation()
            .triggers(ValidationTrigger::CHANGE | ValidationTrigger::SUBMIT)
            .schema(schema)
            .register_schema_string_errors(vld_schema);
    });

    // Configure external path schema + debounced async validator once on mount.
    use_hook(move || {
        form.set_external_path_schema(playground_path_schema());
        let username_id = PlaygroundForm::fields().username().identity().clone();
        form.register_async_field_validator(
            username_id,
            ValidationTrigger::CHANGE | ValidationTrigger::SUBMIT,
            300,
            false,
            |model, _start| async move {
                futures_timer::Delay::new(Duration::from_millis(250)).await;
                if model.username == "taken" {
                    vec!["Username 'taken' is already reserved".to_owned()]
                } else {
                    Vec::new()
                }
            },
        );
    });

    let last_result = use_signal(|| "idle".to_owned());
    let blocked_count = use_signal(|| 0u64);

    let fields = PlaygroundForm::fields();
    let username_field = form.field(fields.username());
    let email_field = form.field(fields.email());
    let age_field = form.field(fields.age());
    let password_field = form.field(fields.password());
    let confirm_field = form.field(fields.confirm());
    let items_collection = form.collection(fields.items());

    let trigger_submit = move || {
        let mut last_result = last_result;
        let mut blocked_count = blocked_count;
        spawn(async move {
            let outcome = form
                .submit_server_fn(
                    mock_submit_server_fn,
                    |rejection| rejection,
                    |err| {
                        extract_vld_server_errors(&err)
                            .unwrap_or_else(|| server_fn_error_to_submit_errors(&err))
                    },
                )
                .await;

            match outcome {
                FullstackSubmitResult::Accepted(msg) => {
                    last_result.set(format!("accepted:{msg}"));
                }
                FullstackSubmitResult::Rejected { source, errors } => {
                    let count = errors.form_errors.len()
                        + errors.field_errors.len()
                        + errors.external_path_errors.len();
                    last_result.set(format!("rejected:{source:?}:{count}"));
                }
                FullstackSubmitResult::Blocked(blockers) => {
                    let next = *blocked_count.peek() + 1;
                    blocked_count.set(next);
                    last_result.set(format!("blocked:{blockers:?}"));
                }
                FullstackSubmitResult::Cancelled => {
                    last_result.set("cancelled".to_owned());
                }
            }
        });
    };

    rsx! {
        style { "{PLAYGROUND_STYLE}" }
        div { class: "container",
            h1 { "Formoxus Dual-Host Playground" }
            form {
                id: "playground-form",
                onsubmit: move |evt| {
                    evt.prevent_default();
                    trigger_submit();
                },

                // Scenario 1: Sibling Render-Counter Isolation
                div { id: "section-isolation", class: "section",
                    h2 { "1. Sibling Render-Counter Isolation" }
                    UsernameField { field: username_field }
                    EmailField { field: email_field }
                }

                // Scenario 2: RawDraft Parse Blocker + Blur Normalization
                div { id: "section-draft", class: "section",
                    h2 { "2. RawDraft Parse Blocker & Blur Normalization" }
                    AgeDraftField { field: age_field }
                }

                // Scenario 3: Linked Fields
                div { id: "section-linked", class: "section",
                    h2 { "3. Linked Fields (password -> confirm)" }
                    PasswordField { field: password_field }
                    ConfirmField { field: confirm_field }
                }

                // Scenario 5: Dynamic CollectionHandle
                div { id: "section-collection", class: "section",
                    h2 { "5. Dynamic CollectionHandle" }
                    CollectionSection { collection: items_collection }
                }

                // Scenario 4 & 6: Managed Submit + Fullstack Server Rejection + Imperative Reset
                div { id: "section-submit", class: "section",
                    h2 { "4 & 6. Managed Async Submit, Fullstack Rejection & Reset" }
                    div { class: "actions",
                        button {
                            id: "btn-submit",
                            class: "primary",
                            r#type: "button",
                            onclick: move |_| trigger_submit(),
                            "Submit Form"
                        }
                        button {
                            id: "btn-reset",
                            r#type: "button",
                            onclick: move |_| {
                                form.reset();
                                let mut last_result = last_result;
                                let mut blocked_count = blocked_count;
                                last_result.set("idle".to_owned());
                                blocked_count.set(0);
                            },
                            "Reset Form"
                        }
                        span { id: "adapter-badges", class: "badge", "adapters: garde + validator + vld" }
                    }
                    SubmitStatusPanel {
                        form,
                        last_result,
                        blocked_count,
                    }
                }
            }
        }
    }
}

#[component]
fn UsernameField(field: FieldHandle<PlaygroundForm, String>) -> Element {
    let counter = use_hook(|| Rc::new(Cell::new(0usize)));
    let renders = counter.get() + 1;
    counter.set(renders);

    let value = field.draft_or_display();
    let error = field.first_visible_error().unwrap_or_default();
    let validating = field.is_validating();

    rsx! {
        div { class: "field-row",
            div { class: "field-header",
                label { r#for: "input-username", "Username" }
                span { class: "badge",
                    "renders: "
                    span { id: "render-count-username", "{renders}" }
                }
                span { id: "status-validating-username", class: "badge",
                    if validating { "validating" } else { "idle" }
                }
            }
            input {
                id: "input-username",
                r#type: "text",
                value: "{value}",
                oninput: move |evt| field.set_value(evt.value()),
                onblur: move |_| field.blur(),
            }
            div { id: "error-username", class: "error", "{error}" }
        }
    }
}

#[component]
fn EmailField(field: FieldHandle<PlaygroundForm, String>) -> Element {
    let counter = use_hook(|| Rc::new(Cell::new(0usize)));
    let renders = counter.get() + 1;
    counter.set(renders);

    let value = field.draft_or_display();
    let error = field.first_visible_error().unwrap_or_default();

    rsx! {
        div { class: "field-row",
            div { class: "field-header",
                label { r#for: "input-email", "Email" }
                span { class: "badge",
                    "renders: "
                    span { id: "render-count-email", "{renders}" }
                }
            }
            input {
                id: "input-email",
                r#type: "text",
                value: "{value}",
                oninput: move |evt| field.set_value(evt.value()),
                onblur: move |_| field.blur(),
            }
            div { id: "error-email", class: "error", "{error}" }
        }
    }
}

#[component]
fn AgeDraftField(field: FieldHandle<PlaygroundForm, u32>) -> Element {
    let raw_value = field.draft_or_display();
    let typed_value = field.value();
    let error = field.first_visible_error().unwrap_or_default();
    let is_dirty = field.is_dirty();
    let parse_blocked = field.has_parse_blocker();

    rsx! {
        div { class: "field-row",
            div { class: "field-header",
                label { r#for: "input-age", "Age (u32)" }
                span { class: "badge",
                    "typed: "
                    span { id: "typed-age-value", "{typed_value}" }
                }
                span { class: "badge",
                    "dirty: "
                    span { id: "dirty-age-flag", "{is_dirty}" }
                }
                span { class: "badge",
                    "parse_blocked: "
                    span { id: "parse-blocked-flag", "{parse_blocked}" }
                }
            }
            input {
                id: "input-age",
                r#type: "text",
                value: "{raw_value}",
                oninput: move |evt| {
                    field.set_from_str(evt.value(), |raw| {
                        raw.parse::<u32>()
                            .map_err(|err| format!("Invalid age '{raw}': {err}"))
                    });
                },
                onblur: move |_| {
                    field.clear_clean_raw_draft();
                    field.blur();
                },
            }
            div { id: "error-age", class: "error", "{error}" }
        }
    }
}

#[component]
fn PasswordField(field: FieldHandle<PlaygroundForm, String>) -> Element {
    let value = field.draft_or_display();
    let error = field.first_visible_error().unwrap_or_default();

    rsx! {
        div { class: "field-row",
            label { r#for: "input-password", "Password" }
            input {
                id: "input-password",
                r#type: "text",
                value: "{value}",
                oninput: move |evt| field.set_value(evt.value()),
                onblur: move |_| field.blur(),
            }
            div { id: "error-password", class: "error", "{error}" }
        }
    }
}

#[component]
fn ConfirmField(field: FieldHandle<PlaygroundForm, String>) -> Element {
    let value = field.draft_or_display();
    let error = field.first_visible_error().unwrap_or_default();

    rsx! {
        div { class: "field-row",
            label { r#for: "input-confirm", "Confirm Password" }
            input {
                id: "input-confirm",
                r#type: "text",
                value: "{value}",
                oninput: move |evt| field.set_value(evt.value()),
                onblur: move |_| field.blur(),
            }
            div { id: "error-confirm", class: "error", "{error}" }
        }
    }
}

#[component]
fn CollectionSection(collection: CollectionHandle<PlaygroundForm, LineItem>) -> Element {
    let items = collection.items();
    let len = items.len();
    let order = items
        .iter()
        .map(|item| item.id().as_u64().to_string())
        .collect::<Vec<_>>()
        .join(",");

    let next_label = use_hook(|| Rc::new(Cell::new(3usize)));

    rsx! {
        div { class: "actions",
            button {
                id: "btn-add-row",
                r#type: "button",
                onclick: move |_| {
                    let n = next_label.get();
                    next_label.set(n + 1);
                    let _ = collection.append(LineItem {
                        title: format!("Item {n}"),
                    });
                },
                "Add Row"
            }
            span { class: "badge",
                "len: "
                span { id: "collection-len", "{len}" }
            }
            span { class: "badge",
                "order: "
                span { id: "collection-order", "{order}" }
            }
        }
        ul { class: "item-list",
            for item in items {
                LineItemRow {
                    key: "{item.id().as_u64()}",
                    item,
                }
            }
        }
    }
}

#[component]
fn LineItemRow(item: CollectionItemHandle<PlaygroundForm, LineItem>) -> Element {
    let counter = use_hook(|| Rc::new(Cell::new(0usize)));
    let renders = counter.get() + 1;
    counter.set(renders);

    let id = item.id().as_u64();
    let title_field = item.field(LineItem::fields().title());
    let title = title_field.draft_or_display();
    let error = title_field.first_visible_error().unwrap_or_default();

    rsx! {
        li { id: "row-{id}", class: "item-row",
            div { class: "field-header",
                span { class: "badge", "id: {id}" }
                span { class: "badge",
                    "renders: "
                    span { id: "row-render-count-{id}", "{renders}" }
                }
                LineItemMeta { item }
            }
            input {
                id: "row-input-{id}",
                r#type: "text",
                value: "{title}",
                oninput: move |evt| {
                    title_field.set_value(evt.value());
                },
                onblur: move |_| title_field.blur(),
            }
            div { id: "row-error-{id}", class: "error", "{error}" }
        }
    }
}

#[component]
fn LineItemMeta(item: CollectionItemHandle<PlaygroundForm, LineItem>) -> Element {
    let id = item.id().as_u64();
    let idx = item.index().map(|i| i.to_string()).unwrap_or_else(|| "-".to_owned());
    let is_first = item.is_first();
    let is_last = item.is_last();

    rsx! {
        span { id: "row-meta-{id}", class: "badge", "index={idx},first={is_first},last={is_last}" }
        button {
            id: "row-up-{id}",
            r#type: "button",
            onclick: move |_| {
                item.move_up();
            },
            "Move Up"
        }
        button {
            id: "row-down-{id}",
            r#type: "button",
            onclick: move |_| {
                item.move_down();
            },
            "Move Down"
        }
        button {
            id: "row-remove-{id}",
            r#type: "button",
            onclick: move |_| {
                let _ = item.remove();
            },
            "Remove"
        }
    }
}

#[component]
fn SubmitStatusPanel(
    form: FormHandle<PlaygroundForm>,
    last_result: Signal<String>,
    blocked_count: Signal<u64>,
) -> Element {
    let submitting = form.is_submitting();
    let attempts = form.submission_attempts();
    let successes = form.successful_submissions();
    let dirty = form.is_dirty();
    let form_errors = form.form_errors().join(" | ");
    let last = last_result();
    let blocked = blocked_count();

    rsx! {
        div { class: "meta-grid",
            span { class: "badge",
                "submitting: "
                span { id: "status-submitting", "{submitting}" }
            }
            span { class: "badge",
                "attempts: "
                span { id: "status-attempts", "{attempts}" }
            }
            span { class: "badge",
                "success: "
                span { id: "status-success-count", "{successes}" }
            }
            span { class: "badge",
                "blocked: "
                span { id: "status-blocked-count", "{blocked}" }
            }
            span { class: "badge",
                "dirty: "
                span { id: "status-dirty", "{dirty}" }
            }
            span { class: "badge",
                "last: "
                span { id: "status-last-result", "{last}" }
            }
        }
        div { id: "status-form-errors", class: "error", "{form_errors}" }
    }
}

#[cfg(all(not(target_arch = "wasm32"), feature = "native"))]
#[component]
fn NativeRoot() -> Element {
    rsx! {
        blitz_host::BlitzHost {
            App {}
        }
    }
}

#[cfg(all(not(target_arch = "wasm32"), feature = "native"))]
fn main() {
    let mut window_attributes = dioxus_native::WindowAttributes::default()
        .with_title("Formoxus Dual-Host Playground");
    let hidden = std::env::var("BLITZ_HOST_HIDDEN").as_deref() == Ok("1")
        || std::env::var("BLITZ_HEADLESS").as_deref() == Ok("1");
    if hidden {
        window_attributes = window_attributes.with_visible(false).with_active(false);
    } else if std::env::var("BLITZ_HOST_NO_ACTIVATE").as_deref() == Ok("1") {
        window_attributes = window_attributes.with_active(false);
    }

    let config = dioxus_native::Config::default().with_window_attributes(window_attributes);
    dioxus_native::launch_cfg(NativeRoot, vec![], vec![Box::new(config)]);
}

#[cfg(not(all(not(target_arch = "wasm32"), feature = "native")))]
fn main() {
    dioxus::launch(App);
}
