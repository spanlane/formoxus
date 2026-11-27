//! Managed async submit, concurrent submit guard, raw drafts, and `formcore-garde` integration tests.

use std::cell::RefCell;
use std::rc::Rc;
use std::task::Poll;

use dioxus::core::VirtualDom;
use dioxus::prelude::*;
use formcore_garde::GardeValidationExt;
use formoxus::{
    ErrorSource, Form, FormHandle, FormModel, InlineTestSpawner, ManagedSubmitResult,
    SubmissionOutcome, SubmitBlocker, SubmitErrors, ValidationTrigger, use_form_with,
    use_form_with_spawner,
};

use crate::support::{ManualGate, TwoFieldModel, block_on, poll_once};

#[test]
fn managed_submit_flushes_debounce_awaits_async_and_guards_concurrent_submit() {
    let spawner = InlineTestSpawner::new();
    let captured_form: Rc<RefCell<Option<FormHandle<TwoFieldModel>>>> = Rc::new(RefCell::new(None));
    let async_gate = ManualGate::new();

    #[derive(Props, Clone)]
    struct AppProps {
        spawner: InlineTestSpawner,
        captured_form: Rc<RefCell<Option<FormHandle<TwoFieldModel>>>>,
        async_gate: ManualGate,
    }
    impl PartialEq for AppProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    fn app(props: AppProps) -> Element {
        let sp = props.spawner.clone();
        let form = use_form_with_spawner(
            || TwoFieldModel {
                a: "alice".to_owned(),
                b: "ok".to_owned(),
                age: 25,
            },
            |_| {},
            move || sp,
        );
        let gate = props.async_gate.clone();
        use_hook(move || {
            form.register_async_field_validator(
                TwoFieldModel::fields().a().identity().clone(),
                ValidationTrigger::DYNAMIC,
                500, // Long debounce: submit must flush immediately (`debounce_ms = 0`)!
                false,
                move |_model, _start| {
                    let gate = gate.clone();
                    async move {
                        gate.wait().await;
                        Vec::new()
                    }
                },
            );
        });
        *props.captured_form.borrow_mut() = Some(form);
        rsx! { div {} }
    }

    let mut dom = VirtualDom::new_with_props(
        app,
        AppProps {
            spawner: spawner.clone(),
            captured_form: Rc::clone(&captured_form),
            async_gate: async_gate.clone(),
        },
    );
    dom.rebuild_in_place();

    let form = captured_form.borrow().expect("form mounted");
    let field_a = form.field(TwoFieldModel::fields().a());

    // Trigger a 500ms debounced async validation.
    field_a.set_value("alice_2".to_owned());
    assert_eq!(spawner.pending_task_count(), 1);
    assert_eq!(spawner.now_ms(), 0);

    // Start managed async submit at t=0ms (without advancing virtual clock!).
    let submit_gate = ManualGate::new();
    let submit_gate_for_handler = submit_gate.clone();
    let seen_snapshot_a = Rc::new(RefCell::new(String::new()));
    let seen_snapshot_a_clone = Rc::clone(&seen_snapshot_a);

    let mut submit_fut = Box::pin(form.submit(move |snapshot| {
        let gate = submit_gate_for_handler.clone();
        let seen = Rc::clone(&seen_snapshot_a_clone);
        async move {
            *seen.borrow_mut() = snapshot.values.a.clone();
            gate.wait().await;
            SubmissionOutcome::Accepted
        }
    }));

    // First poll flushes debounce (0ms) and awaits the pending async validator.
    assert!(matches!(poll_once(&mut submit_fut), Poll::Pending));
    assert_eq!(form.submission_attempts(), 1);
    // Polling spawner at t=0ms starts the flushed validator immediately (proving debounce_ms=0)!
    spawner.poll_ready();
    assert!(field_a.is_validating());
    assert!(!form.is_submitting());

    // Release the async validator -> `SubmitReady` fires -> submit handler starts!
    async_gate.release();
    spawner.poll_ready();
    assert!(matches!(poll_once(&mut submit_fut), Poll::Pending));
    assert!(form.is_submitting());
    assert_eq!(*seen_snapshot_a.borrow(), "alice_2");

    // Concurrent second submit while first is in flight MUST be rejected with AlreadySubmitting
    // and MUST NOT increment `submission_attempts`!
    let concurrent_result = block_on(form.submit(|_| async { SubmissionOutcome::Accepted }));
    assert_eq!(
        concurrent_result,
        ManagedSubmitResult::Blocked(vec![SubmitBlocker::AlreadySubmitting])
    );
    assert_eq!(form.submission_attempts(), 1);

    // Finish first submit handler -> Accepted!
    submit_gate.release();
    assert_eq!(
        poll_once(&mut submit_fut),
        Poll::Ready(ManagedSubmitResult::Accepted)
    );
    assert!(!form.is_submitting());
    assert_eq!(form.successful_submissions(), 1);
}

#[test]
fn draft_mutation_while_awaiting_async_validation_cancels_managed_submit() {
    let spawner = InlineTestSpawner::new();
    let captured_form: Rc<RefCell<Option<FormHandle<TwoFieldModel>>>> = Rc::new(RefCell::new(None));
    let async_gate = ManualGate::new();

    #[derive(Props, Clone)]
    struct AppProps {
        spawner: InlineTestSpawner,
        captured_form: Rc<RefCell<Option<FormHandle<TwoFieldModel>>>>,
        async_gate: ManualGate,
    }
    impl PartialEq for AppProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    fn app(props: AppProps) -> Element {
        let sp = props.spawner.clone();
        let form = use_form_with_spawner(TwoFieldModel::default, |_| {}, move || sp);
        let gate = props.async_gate.clone();
        use_hook(move || {
            form.register_async_field_validator(
                TwoFieldModel::fields().a().identity().clone(),
                ValidationTrigger::DYNAMIC,
                0,
                false,
                move |_model, _start| {
                    let gate = gate.clone();
                    async move {
                        gate.wait().await;
                        Vec::new()
                    }
                },
            );
        });
        *props.captured_form.borrow_mut() = Some(form);
        rsx! { div {} }
    }

    let mut dom = VirtualDom::new_with_props(
        app,
        AppProps {
            spawner: spawner.clone(),
            captured_form: Rc::clone(&captured_form),
            async_gate: async_gate.clone(),
        },
    );
    dom.rebuild_in_place();

    let form = captured_form.borrow().expect("form mounted");
    let mut submit_fut = Box::pin(form.submit(|_| async { SubmissionOutcome::Accepted }));
    assert!(matches!(poll_once(&mut submit_fut), Poll::Pending));
    spawner.poll_ready();

    // Mutate field while awaiting async validation -> pending managed submit cancels cleanly!
    form.field(TwoFieldModel::fields().a())
        .set_value("edited_mid_flight".to_owned());

    assert_eq!(
        poll_once(&mut submit_fut),
        Poll::Ready(ManagedSubmitResult::Cancelled)
    );
    assert_eq!(form.successful_submissions(), 0);
}

#[test]
fn raw_draft_parse_blocker_and_server_rejection_flow() {
    let captured_form: Rc<RefCell<Option<FormHandle<TwoFieldModel>>>> = Rc::new(RefCell::new(None));

    #[derive(Props, Clone)]
    struct AppProps {
        captured_form: Rc<RefCell<Option<FormHandle<TwoFieldModel>>>>,
    }
    impl PartialEq for AppProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    fn app(props: AppProps) -> Element {
        let form = use_form_with(
            || TwoFieldModel {
                a: "alice".to_owned(),
                b: "ok".to_owned(),
                age: 20,
            },
            |_| {},
        );
        *props.captured_form.borrow_mut() = Some(form);
        rsx! { div {} }
    }

    let mut dom = VirtualDom::new_with_props(
        app,
        AppProps {
            captured_form: Rc::clone(&captured_form),
        },
    );
    dom.rebuild_in_place();

    let form = captured_form.borrow().expect("form mounted");
    let age = form.field(TwoFieldModel::fields().age());

    assert_eq!(age.draft_or_display(), "20");
    age.set_from_str("not_a_number", |raw| {
        raw.parse::<u32>().map_err(|_| "must be integer".to_owned())
    });

    assert_eq!(age.value(), 20);
    assert_eq!(age.draft_or_display(), "not_a_number");
    assert!(age.is_dirty());
    assert!(age.is_touched());
    assert!(age.is_invalid_visible());
    assert_eq!(age.first_visible_error().as_deref(), Some("must be integer"));

    // Parse blocker blocks submit.
    let blocked = block_on(form.submit(|_| async { SubmissionOutcome::Accepted }));
    assert!(matches!(blocked, ManagedSubmitResult::Blocked(_)));

    // Fix parse input -> clean & reverts to non-dirty baseline!
    age.set_from_str("20", |raw| {
        raw.parse::<u32>().map_err(|_| "must be integer".to_owned())
    });
    assert!(!age.is_dirty());
    assert!(!age.is_invalid_visible());

    // Server rejection attaches field error cleanly.
    let target_a = TwoFieldModel::fields().a().identity().clone();
    let rejected = block_on(form.submit(move |_| {
        let target_a = target_a.clone();
        async move {
            SubmissionOutcome::rejected_server(
                SubmitErrors::new().with_field_error(target_a, "server says no".to_owned()),
            )
        }
    }));
    assert!(matches!(
        rejected,
        ManagedSubmitResult::Rejected {
            source: ErrorSource::Server,
            ..
        }
    ));
    assert_eq!(
        form.field(TwoFieldModel::fields().a()).visible_errors(),
        vec!["server says no".to_owned()]
    );
}

#[derive(Form, garde::Validate, Clone, Debug, Default, PartialEq)]
struct GardeProfile {
    #[garde(length(min = 3))]
    username: String,
}

#[test]
fn formcore_garde_integrates_cleanly_with_formoxus() {
    let captured_form: Rc<RefCell<Option<FormHandle<GardeProfile>>>> = Rc::new(RefCell::new(None));

    #[derive(Props, Clone)]
    struct AppProps {
        captured_form: Rc<RefCell<Option<FormHandle<GardeProfile>>>>,
    }
    impl PartialEq for AppProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    fn app(props: AppProps) -> Element {
        let form = use_form_with(GardeProfile::default, |core| {
            core.garde_validation()
                .triggers(ValidationTrigger::DYNAMIC)
                .derived_schema()
                .register_string_errors();
        });
        *props.captured_form.borrow_mut() = Some(form);
        rsx! { div {} }
    }

    let mut dom = VirtualDom::new_with_props(
        app,
        AppProps {
            captured_form: Rc::clone(&captured_form),
        },
    );
    dom.rebuild_in_place();

    let form = captured_form.borrow().expect("form mounted");
    let username = form.field(GardeProfile::fields().username());
    username.set_value("ab".to_owned());
    assert!(username.is_invalid_visible());

    username.set_value("alice".to_owned());
    assert!(!username.is_invalid_visible());
}
