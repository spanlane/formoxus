//! `FM-FX-05`: `formoxus-fullstack` lifecycle, `ServerFnError` extraction, and purity tests.
//!
//! All tests are deterministic using `VirtualDom` + `InlineTestSpawner` + `ManualGate` with zero
//! live TCP sockets.

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Wake, Waker};

use dioxus::core::{NoOpMutations, VirtualDom};
use dioxus::prelude::*;
use formcore::{ErrorSource, ExternalPathSchema, SubmitBlocker, SubmitErrors};
#[cfg(feature = "dioxus-fullstack")]
use formcore::ValidationTarget;
use formcore_derive::Form;
use formoxus::{
    FormHandle, FormModel, InlineTestSpawner, ValidationTrigger, use_form_with,
    use_form_with_spawner,
};
use formoxus_fullstack::{
    FormHandleFullstackExt, FullstackSubmitResult, ServerSubmitOutcome, VldFieldErrorPayload,
    VldServerErrorPayload, parse_vld_server_error_str,
};
use serde::{Deserialize, Serialize};

#[cfg(feature = "dioxus-fullstack")]
use formoxus_fullstack::{
    RequestError, ServerFnError, extract_captured_server_error_details,
    extract_captured_server_fn_error, extract_captured_vld_server_errors,
    extract_server_error_details, extract_vld_server_errors, server_fn_error_to_submit_errors,
};

#[derive(Form, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct OrderItem {
    title: String,
    qty: u32,
}

#[derive(Form, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct OrderForm {
    email: String,
    items: Vec<OrderItem>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct CreatedOrder {
    order_id: u64,
    receipt: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OrderIntent {
    #[allow(dead_code)]
    SaveDraft,
    PlaceOrder,
}

fn render_now(dom: &mut VirtualDom) {
    dom.render_immediate(&mut NoOpMutations);
}

struct ParkWake {
    ready: Mutex<bool>,
    cv: Condvar,
}

impl Wake for ParkWake {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        let mut ready = self.ready.lock().expect("lock wake");
        *ready = true;
        self.cv.notify_one();
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    let wake = Arc::new(ParkWake {
        ready: Mutex::new(false),
        cv: Condvar::new(),
    });
    let waker = Waker::from(Arc::clone(&wake));
    let mut cx = Context::from_waker(&waker);
    let mut future = Box::pin(future);

    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(out) => return out,
            Poll::Pending => {
                let mut ready = wake.ready.lock().expect("lock wake");
                while !*ready {
                    ready = wake.cv.wait(ready).expect("condvar wait");
                }
                *ready = false;
            }
        }
    }
}

fn poll_once<F: Future + Unpin>(future: &mut F) -> Poll<F::Output> {
    struct Noop;
    impl Wake for Noop {
        fn wake(self: Arc<Self>) {}
    }
    let waker = Waker::from(Arc::new(Noop));
    let mut cx = Context::from_waker(&waker);
    Pin::new(future).poll(&mut cx)
}

#[derive(Clone)]
struct ManualGate {
    inner: Rc<RefCell<ManualGateState>>,
}

struct ManualGateState {
    released: bool,
    waker: Option<Waker>,
}

impl ManualGate {
    fn new() -> Self {
        Self {
            inner: Rc::new(RefCell::new(ManualGateState {
                released: false,
                waker: None,
            })),
        }
    }

    fn release(&self) {
        let waker = {
            let mut st = self.inner.borrow_mut();
            st.released = true;
            st.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    fn wait(&self) -> ManualGateFuture {
        ManualGateFuture {
            inner: Rc::clone(&self.inner),
        }
    }
}

struct ManualGateFuture {
    inner: Rc<RefCell<ManualGateState>>,
}

impl Future for ManualGateFuture {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut st = self.inner.borrow_mut();
        if st.released {
            Poll::Ready(())
        } else {
            st.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

fn order_path_schema() -> ExternalPathSchema {
    ExternalPathSchema::derived::<OrderForm>()
        .with_collection("items", ExternalPathSchema::derived::<OrderItem>())
}

fn mount_order_form(initial: OrderForm) -> (VirtualDom, FormHandle<OrderForm>) {
    let captured: Rc<RefCell<Option<FormHandle<OrderForm>>>> = Rc::new(RefCell::new(None));

    #[derive(Props, Clone)]
    struct AppProps {
        initial: OrderForm,
        captured: Rc<RefCell<Option<FormHandle<OrderForm>>>>,
    }
    impl PartialEq for AppProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    fn app(props: AppProps) -> Element {
        let initial = props.initial.clone();
        let form = use_form_with(move || initial.clone(), |_| {});
        use_hook(move || {
            form.set_external_path_schema(order_path_schema());
        });
        *props.captured.borrow_mut() = Some(form);
        rsx! { div { "order-form" } }
    }

    let mut dom = VirtualDom::new_with_props(
        app,
        AppProps {
            initial,
            captured: Rc::clone(&captured),
        },
    );
    dom.rebuild_in_place();
    let form = captured.borrow().expect("form mounted");
    (dom, form)
}

#[test]
fn fm_fx_05_accepted_preserves_payload_and_updates_submission_counters() {
    let (_dom, form) = mount_order_form(OrderForm {
        email: "ada@example.com".to_owned(),
        items: vec![OrderItem {
            title: "Book".to_owned(),
            qty: 1,
        }],
    });

    let seen_intent = Rc::new(RefCell::new(None));
    let seen_intent_clone = Rc::clone(&seen_intent);

    let result = block_on(form.submit_server_fn_with_intent(
        OrderIntent::PlaceOrder,
        move |snapshot| {
            *seen_intent_clone.borrow_mut() = Some(snapshot.intent);
            async move {
                Ok::<_, &'static str>(ServerSubmitOutcome::<CreatedOrder, String>::accepted(
                    CreatedOrder {
                        order_id: 42,
                        receipt: format!("rcpt-{}", snapshot.values.email),
                    },
                ))
            }
        },
        |rej| SubmitErrors::new().with_form_error(rej),
        |err| SubmitErrors::new().with_form_error(err.to_owned()),
    ));

    assert_eq!(
        result,
        FullstackSubmitResult::Accepted(CreatedOrder {
            order_id: 42,
            receipt: "rcpt-ada@example.com".to_owned(),
        })
    );
    assert_eq!(*seen_intent.borrow(), Some(OrderIntent::PlaceOrder));
    assert!(!form.is_submitting());
    assert_eq!(form.submission_attempts(), 1);
    assert_eq!(form.successful_submissions(), 1);
}

#[test]
fn fm_fx_05_rejected_attaches_error_source_server_for_field_external_and_form() {
    let (_dom, form) = mount_order_form(OrderForm {
        email: "taken@example.com".to_owned(),
        items: vec![OrderItem {
            title: "Out of stock".to_owned(),
            qty: 10,
        }],
    });

    let rows = form.collection(OrderForm::fields().items());
    let row0 = rows.items()[0];
    let row0_title = row0.field(OrderItem::fields().title());
    let email_id = OrderForm::fields().email().identity().clone();

    let result = block_on(form.submit_server_fn_errors(
        move |_snapshot| {
            let email_id = email_id.clone();
            async move {
                let errors = SubmitErrors::new()
                    .with_form_error("order rejected by billing".to_owned())
                    .with_field_error(email_id, "email already registered".to_owned())
                    .with_external_path_error("items[0].title", "item discontinued".to_owned());
                Ok::<_, &'static str>(ServerSubmitOutcome::<(), SubmitErrors<String>>::rejected(
                    errors,
                ))
            }
        },
        |err| SubmitErrors::new().with_form_error(err.to_owned()),
    ));

    assert!(matches!(
        result,
        FullstackSubmitResult::Rejected {
            source: ErrorSource::Server,
            ..
        }
    ));
    assert!(!form.is_submitting());
    assert_eq!(form.successful_submissions(), 0);
    assert_eq!(
        form.form_errors(),
        vec!["order rejected by billing".to_owned()]
    );
    assert_eq!(
        form.field(OrderForm::fields().email()).visible_errors(),
        vec!["email already registered".to_owned()]
    );
    assert_eq!(
        row0_title.visible_errors(),
        vec!["item discontinued".to_owned()]
    );

    // Every applied error MUST carry `ErrorSource::Server`, distinct from `ErrorSource::Submit`.
    let visible = form.visible_errors();
    assert_eq!(visible.len(), 3);
    assert!(visible.iter().all(|e| e.source == ErrorSource::Server));
    assert!(visible.iter().all(|e| e.source != ErrorSource::Submit));
}

#[test]
fn fm_fx_05_transport_and_server_fn_errors_route_through_map_failure() {
    let (_dom, form) = mount_order_form(OrderForm {
        email: "ada@example.com".to_owned(),
        items: vec![],
    });

    // 1. Plain `&str` failure
    let str_res = block_on(form.submit_server_fn(
        |_snapshot| async move {
            Err::<ServerSubmitOutcome<(), ()>, _>("network offline")
        },
        |()| SubmitErrors::new(),
        |msg| SubmitErrors::new().with_form_error(format!("transport: {msg}")),
    ));
    assert_eq!(
        str_res,
        FullstackSubmitResult::Rejected {
            source: ErrorSource::Server,
            errors: SubmitErrors::new().with_form_error("transport: network offline".to_owned()),
        }
    );
    assert_eq!(
        form.form_errors(),
        vec!["transport: network offline".to_owned()]
    );

    // 2. Dioxus `ServerFnError::Request(RequestError::Timeout(...))`
    #[cfg(feature = "dioxus-fullstack")]
    {
        let timeout_res = block_on(form.submit_server_fn(
            |_snapshot| async move {
                Err::<ServerSubmitOutcome<(), ()>, _>(ServerFnError::Request(
                    RequestError::Timeout("upstream timed out".to_owned()),
                ))
            },
            |()| SubmitErrors::new(),
            |err| server_fn_error_to_submit_errors(&err),
        ));
        assert!(matches!(
            timeout_res,
            FullstackSubmitResult::Rejected {
                source: ErrorSource::Server,
                ..
            }
        ));
        assert_eq!(form.form_errors().len(), 1);
        assert!(form.form_errors()[0].contains("upstream timed out"));
    }
}

#[test]
fn fm_fx_05_mid_flight_draft_edit_discards_stale_field_rejection() {
    let (_dom, form) = mount_order_form(OrderForm {
        email: "taken@example.com".to_owned(),
        items: vec![],
    });
    let email = form.field(OrderForm::fields().email());
    let email_id = email.identity();
    let gate = ManualGate::new();
    let gate_for_call = gate.clone();

    let mut submit_fut = Box::pin(form.submit_server_fn_errors(
        move |_snapshot| {
            let gate = gate_for_call.clone();
            let email_id = email_id.clone();
            async move {
                gate.wait().await;
                Ok::<_, &'static str>(ServerSubmitOutcome::<(), SubmitErrors<String>>::rejected(
                    SubmitErrors::new()
                        .with_field_error(email_id, "email already taken".to_owned()),
                ))
            }
        },
        |err| SubmitErrors::new().with_form_error(err.to_owned()),
    ));

    assert!(matches!(poll_once(&mut submit_fut), Poll::Pending));
    assert!(form.is_submitting());

    // Edit the draft while the server call is in flight.
    email.set_value("fresh@example.com".to_owned());
    assert_eq!(email.value(), "fresh@example.com");

    // Server returns stale rejection for `"taken@example.com"` -> must be discarded!
    gate.release();
    let res = poll_once(&mut submit_fut);
    assert!(matches!(
        res,
        Poll::Ready(FullstackSubmitResult::Rejected {
            source: ErrorSource::Server,
            ..
        })
    ));
    assert!(!form.is_submitting());
    assert_eq!(email.value(), "fresh@example.com");
    assert!(email.visible_errors().is_empty());
}

#[test]
fn fm_fx_05_mid_flight_collection_reorder_resolves_against_run_start_addressing() {
    let (_dom, form) = mount_order_form(OrderForm {
        email: "ada@example.com".to_owned(),
        items: vec![
            OrderItem {
                title: "First".to_owned(),
                qty: 1,
            },
            OrderItem {
                title: "Second".to_owned(),
                qty: 2,
            },
        ],
    });

    let rows = form.collection(OrderForm::fields().items());
    let initial_items = rows.items();
    let first_item = initial_items[0];
    let second_item = initial_items[1];
    let first_title = first_item.field(OrderItem::fields().title());
    let second_title = second_item.field(OrderItem::fields().title());

    let gate = ManualGate::new();
    let gate_for_call = gate.clone();

    let mut submit_fut = Box::pin(form.submit_server_fn_errors(
        move |_snapshot| {
            let gate = gate_for_call.clone();
            async move {
                gate.wait().await;
                Ok::<_, &'static str>(ServerSubmitOutcome::<(), SubmitErrors<String>>::rejected(
                    SubmitErrors::new().with_external_path_error(
                        "items[0].title",
                        "server rejected original row 0".to_owned(),
                    ),
                ))
            }
        },
        |err| SubmitErrors::new().with_form_error(err.to_owned()),
    ));

    assert!(matches!(poll_once(&mut submit_fut), Poll::Pending));
    assert!(form.is_submitting());

    // Reorder the collection while the server request is in flight:
    // `first_item` moves to index 1, `second_item` moves to index 0!
    assert!(rows.swap(first_item.id(), second_item.id()));
    assert_eq!(first_item.index(), Some(1));
    assert_eq!(second_item.index(), Some(0));

    // Server returns error for `"items[0].title"` (which was `first_item` at submit start).
    gate.release();
    assert!(matches!(
        poll_once(&mut submit_fut),
        Poll::Ready(FullstackSubmitResult::Rejected { .. })
    ));

    // Error MUST attach to `first_item`'s stable `CollectionItemId`, NOT `second_item`!
    assert_eq!(
        first_title.visible_errors(),
        vec!["server rejected original row 0".to_owned()]
    );
    assert!(second_title.visible_errors().is_empty());
}

#[test]
fn fm_fx_05_concurrent_submit_blocked_and_async_validation_awaited() {
    let spawner = InlineTestSpawner::new();
    let captured_form: Rc<RefCell<Option<FormHandle<OrderForm>>>> = Rc::new(RefCell::new(None));
    let async_gate = ManualGate::new();

    #[derive(Props, Clone)]
    struct AppProps {
        spawner: InlineTestSpawner,
        captured_form: Rc<RefCell<Option<FormHandle<OrderForm>>>>,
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
            || OrderForm {
                email: "ada@example.com".to_owned(),
                items: vec![],
            },
            |_| {},
            move || sp,
        );
        let gate = props.async_gate.clone();
        use_hook(move || {
            form.register_async_field_validator(
                OrderForm::fields().email().identity().clone(),
                ValidationTrigger::DYNAMIC,
                500,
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
    let server_calls = Rc::new(RefCell::new(0usize));
    let server_calls_clone = Rc::clone(&server_calls);
    let submit_gate = ManualGate::new();
    let submit_gate_clone = submit_gate.clone();

    let mut submit_fut = Box::pin(form.submit_server_fn(
        move |_snapshot| {
            *server_calls_clone.borrow_mut() += 1;
            let gate = submit_gate_clone.clone();
            async move {
                gate.wait().await;
                Ok::<_, &'static str>(ServerSubmitOutcome::<u64, ()>::accepted(99))
            }
        },
        |()| SubmitErrors::new(),
        |err| SubmitErrors::new().with_form_error(err.to_owned()),
    ));

    // First poll flushes submit-triggered async validation and waits before invoking server fn.
    assert!(matches!(poll_once(&mut submit_fut), Poll::Pending));
    assert_eq!(form.submission_attempts(), 1);
    assert_eq!(*server_calls.borrow(), 0);
    spawner.poll_ready();
    assert!(!form.is_submitting());

    // Complete async validation -> server fn starts!
    async_gate.release();
    spawner.poll_ready();
    assert!(matches!(poll_once(&mut submit_fut), Poll::Pending));
    assert_eq!(*server_calls.borrow(), 1);
    assert!(form.is_submitting());

    // Concurrent second submit while in-flight -> Blocked(AlreadySubmitting), attempts still 1!
    let concurrent = block_on(form.submit_server_fn(
        |_snapshot| async move {
            Ok::<_, &'static str>(ServerSubmitOutcome::<u64, ()>::accepted(100))
        },
        |()| SubmitErrors::new(),
        |err| SubmitErrors::new().with_form_error(err.to_owned()),
    ));
    assert_eq!(
        concurrent,
        FullstackSubmitResult::Blocked(vec![SubmitBlocker::AlreadySubmitting])
    );
    assert_eq!(form.submission_attempts(), 1);

    // Finish first submit -> Accepted(99).
    submit_gate.release();
    assert_eq!(
        poll_once(&mut submit_fut),
        Poll::Ready(FullstackSubmitResult::Accepted(99))
    );
    assert!(!form.is_submitting());
    assert_eq!(form.successful_submissions(), 1);
}

#[test]
fn fm_fx_05_mid_flight_reset_drop_and_unmount_cancel_and_discard_payload() {
    // 1. Mid-flight reset() discards success payload S and returns Cancelled.
    {
        let (_dom, form) = mount_order_form(OrderForm {
            email: "ada@example.com".to_owned(),
            items: vec![],
        });
        let gate = ManualGate::new();
        let gate_for_call = gate.clone();

        let mut submit_fut = Box::pin(form.submit_server_fn(
            move |_snapshot| {
                let gate = gate_for_call.clone();
                async move {
                    gate.wait().await;
                    Ok::<_, &'static str>(ServerSubmitOutcome::<u64, ()>::accepted(777))
                }
            },
            |()| SubmitErrors::new(),
            |err| SubmitErrors::new().with_form_error(err.to_owned()),
        ));

        assert!(matches!(poll_once(&mut submit_fut), Poll::Pending));
        assert!(form.is_submitting());

        form.reset();
        assert!(!form.is_submitting());

        gate.release();
        assert_eq!(
            poll_once(&mut submit_fut),
            Poll::Ready(FullstackSubmitResult::Cancelled)
        );
        assert!(!form.is_submitting());
        assert_eq!(form.successful_submissions(), 0);
    }

    // 2. Dropping the in-flight future cancels cleanly and clears `is_submitting`.
    {
        let (_dom, form) = mount_order_form(OrderForm {
            email: "ada@example.com".to_owned(),
            items: vec![],
        });
        let gate = ManualGate::new();
        let gate_for_call = gate.clone();

        let mut submit_fut = Box::pin(form.submit_server_fn(
            move |_snapshot| {
                let gate = gate_for_call.clone();
                async move {
                    gate.wait().await;
                    Ok::<_, &'static str>(ServerSubmitOutcome::<u64, ()>::accepted(888))
                }
            },
            |()| SubmitErrors::new(),
            |err| SubmitErrors::new().with_form_error(err.to_owned()),
        ));

        assert!(matches!(poll_once(&mut submit_fut), Poll::Pending));
        assert!(form.is_submitting());

        drop(submit_fut);
        assert!(!form.is_submitting());
        assert_eq!(form.successful_submissions(), 0);
    }

    // 3. Unmounting the owning component mid-flight cancels cleanly and discards payload S.
    {
        let captured_form: Rc<RefCell<Option<FormHandle<OrderForm>>>> = Rc::new(RefCell::new(None));
        let show_sig: Rc<RefCell<Option<Signal<bool>>>> = Rc::new(RefCell::new(None));

        #[derive(Props, Clone)]
        struct OwnerProps {
            captured_form: Rc<RefCell<Option<FormHandle<OrderForm>>>>,
        }
        impl PartialEq for OwnerProps {
            fn eq(&self, _: &Self) -> bool {
                true
            }
        }

        fn form_owner(props: OwnerProps) -> Element {
            let form = formoxus::use_form(OrderForm::default);
            *props.captured_form.borrow_mut() = Some(form);
            rsx! { div { "owner" } }
        }

        #[derive(Props, Clone)]
        struct HostProps {
            captured_form: Rc<RefCell<Option<FormHandle<OrderForm>>>>,
            show_sig: Rc<RefCell<Option<Signal<bool>>>>,
        }
        impl PartialEq for HostProps {
            fn eq(&self, _: &Self) -> bool {
                true
            }
        }

        fn host(props: HostProps) -> Element {
            let show = use_signal(|| true);
            *props.show_sig.borrow_mut() = Some(show);
            rsx! {
                if show() {
                    form_owner { captured_form: Rc::clone(&props.captured_form) }
                }
            }
        }

        let mut dom = VirtualDom::new_with_props(
            host,
            HostProps {
                captured_form: Rc::clone(&captured_form),
                show_sig: Rc::clone(&show_sig),
            },
        );
        dom.rebuild_in_place();

        let form = captured_form.borrow().expect("form mounted");
        let gate = ManualGate::new();
        let gate_for_call = gate.clone();

        let mut submit_fut = Box::pin(form.submit_server_fn(
            move |_snapshot| {
                let gate = gate_for_call.clone();
                async move {
                    gate.wait().await;
                    Ok::<_, &'static str>(ServerSubmitOutcome::<u64, ()>::accepted(999))
                }
            },
            |()| SubmitErrors::new(),
            |err| SubmitErrors::new().with_form_error(err.to_owned()),
        ));

        assert!(matches!(poll_once(&mut submit_fut), Poll::Pending));
        assert!(form.is_submitting());

        let mut show = show_sig.borrow().expect("signal");
        show.set(false);
        render_now(&mut dom);
        assert!(!form.is_active());

        gate.release();
        assert_eq!(
            poll_once(&mut submit_fut),
            Poll::Ready(FullstackSubmitResult::Cancelled)
        );
        assert!(!form.is_submitting());
    }
}

#[test]
fn fm_fx_05_vld_server_error_payload_and_serde_roundtrip() {
    // 1. VldServerErrorPayload with fields + root empty field
    let payload = VldServerErrorPayload {
        message: "validation failed".to_owned(),
        fields: vec![
            VldFieldErrorPayload {
                field: "email".to_owned(),
                message: "invalid email".to_owned(),
            },
            VldFieldErrorPayload {
                field: String::new(),
                message: "root invariant failed".to_owned(),
            },
        ],
    };
    let errs = payload.to_submit_errors();
    assert_eq!(errs.form_errors, vec!["root invariant failed".to_owned()]);
    assert_eq!(
        errs.external_path_errors,
        vec![("email".to_owned(), "invalid email".to_owned())]
    );

    // 2. VldServerErrorPayload with empty fields (`VldServerError::internal(msg)`) -> form_errors
    let internal = VldServerErrorPayload {
        message: "database unavailable".to_owned(),
        fields: vec![],
    };
    let internal_errs = internal.to_submit_errors();
    assert_eq!(
        internal_errs.form_errors,
        vec!["database unavailable".to_owned()]
    );
    assert!(internal_errs.external_path_errors.is_empty());

    // 3. Pure string parsing with and without prefix
    let json_str = serde_json::to_string(&payload).expect("serialize payload");
    assert_eq!(parse_vld_server_error_str(&json_str), Some(payload.clone()));
    let prefixed = format!("HTTP 422: {json_str}");
    assert_eq!(parse_vld_server_error_str(&prefixed), Some(payload));

    // 4. ServerSubmitOutcome<CreatedOrder, SubmitErrors<String>> serde round-trip
    let accepted = ServerSubmitOutcome::<CreatedOrder, SubmitErrors<String>>::accepted(
        CreatedOrder {
            order_id: 7,
            receipt: "ok".to_owned(),
        },
    );
    let accepted_json = serde_json::to_string(&accepted).expect("serialize accepted");
    let accepted_back: ServerSubmitOutcome<CreatedOrder, SubmitErrors<String>> =
        serde_json::from_str(&accepted_json).expect("deserialize accepted");
    assert_eq!(accepted_back, accepted);

    let rejected = ServerSubmitOutcome::<CreatedOrder, SubmitErrors<String>>::rejected(
        SubmitErrors::new()
            .with_form_error("bad request".to_owned())
            .with_external_path_error("items[0].qty", "must be > 0".to_owned()),
    );
    let rejected_json = serde_json::to_string(&rejected).expect("serialize rejected");
    let rejected_back: ServerSubmitOutcome<CreatedOrder, SubmitErrors<String>> =
        serde_json::from_str(&rejected_json).expect("deserialize rejected");
    assert_eq!(rejected_back, rejected);
}

#[cfg(feature = "dioxus-fullstack")]
#[test]
fn fm_fx_05_server_fn_error_and_captured_error_structured_extraction() {
    // 1. ServerFnError::ServerError with structured `details: Some(Object { ... })`
    //    Confirm `Display` appends `(details: Object { ... })`, and our extractor still decodes cleanly!
    let vld_details = serde_json::json!({
        "message": "Validation failed",
        "fields": [
            { "field": "email", "message": "must be valid email" },
            { "field": "", "message": "form-level rule failed" }
        ]
    });
    let err = ServerFnError::ServerError {
        code: 422,
        message: "validation failed".to_owned(),
        details: Some(vld_details),
    };
    assert!(
        err.to_string().contains("(details:"),
        "Dioxus 0.8 Display appends (details: ...)"
    );

    let raw_payload: VldServerErrorPayload =
        extract_server_error_details(&err).expect("extract typed details");
    assert_eq!(raw_payload.message, "Validation failed");
    assert_eq!(raw_payload.fields.len(), 2);

    let extracted = extract_vld_server_errors(&err).expect("extract vld from details");
    assert_eq!(
        extracted.form_errors,
        vec!["form-level rule failed".to_owned()]
    );
    assert_eq!(
        extracted.external_path_errors,
        vec![("email".to_owned(), "must be valid email".to_owned())]
    );

    // `server_fn_error_to_submit_errors` must NOT confuse VldServerErrorPayload with an empty
    // `SubmitErrors` (despite SubmitErrors having #[serde(default)] on all fields)!
    let converted = server_fn_error_to_submit_errors(&err);
    assert_eq!(converted, extracted);

    // 2. `VldServerError::internal` shape (`fields: []`) inside `details`
    let internal_err = ServerFnError::ServerError {
        code: 500,
        message: "internal".to_owned(),
        details: Some(serde_json::json!({
            "message": "internal db failure",
            "fields": []
        })),
    };
    let internal_converted = server_fn_error_to_submit_errors(&internal_err);
    assert_eq!(
        internal_converted.form_errors,
        vec!["internal db failure".to_owned()]
    );

    // 3. `SubmitErrors<String>` directly inside `details`
    let direct_submit_err = ServerFnError::ServerError {
        code: 422,
        message: "invalid".to_owned(),
        details: Some(
            serde_json::to_value(
                SubmitErrors::new()
                    .with_form_error("direct form err".to_owned())
                    .with_external_path_error("email", "direct email err".to_owned()),
            )
            .expect("to_value"),
        ),
    };
    let direct_converted = server_fn_error_to_submit_errors(&direct_submit_err);
    assert_eq!(
        direct_converted.form_errors,
        vec!["direct form err".to_owned()]
    );
    assert_eq!(
        direct_converted.external_path_errors,
        vec![("email".to_owned(), "direct email err".to_owned())]
    );

    // 4. JSON embedded in `message` with `details: None`
    let msg_json_err = ServerFnError::ServerError {
        code: 422,
        message: r#"{"message":"bad","fields":[{"field":"items[0].title","message":"required"}]}"#
            .to_owned(),
        details: None,
    };
    let msg_extracted = extract_vld_server_errors(&msg_json_err).expect("extract from message");
    assert_eq!(
        msg_extracted.external_path_errors,
        vec![("items[0].title".to_owned(), "required".to_owned())]
    );

    // 5. Plain unstructured `ServerError` falls back cleanly to `message` (NOT `Display` with `(details: None)`!)
    let plain_err = ServerFnError::ServerError {
        code: 503,
        message: "maintenance window".to_owned(),
        details: None,
    };
    let plain_converted = server_fn_error_to_submit_errors(&plain_err);
    assert_eq!(
        plain_converted.form_errors,
        vec!["maintenance window".to_owned()]
    );

    // 6. `ServerFnError` serde round-trip preserves `details`
    let serialized = serde_json::to_string(&err).expect("serialize ServerFnError");
    let roundtripped: ServerFnError =
        serde_json::from_str(&serialized).expect("deserialize ServerFnError");
    assert_eq!(roundtripped, err);
    assert_eq!(extract_vld_server_errors(&roundtripped), Some(extracted.clone()));

    // 7. `dioxus::CapturedError` downcast extraction
    let captured = dioxus::CapturedError::from(err.clone());
    assert_eq!(extract_captured_server_fn_error(&captured), Some(&err));
    let captured_payload =
        extract_captured_server_error_details::<VldServerErrorPayload>(&captured)
            .expect("captured details");
    assert_eq!(captured_payload.message, "Validation failed");
    assert_eq!(
        extract_captured_vld_server_errors(&captured),
        Some(extracted)
    );

    // 8. End-to-end integration: ServerFnError::ServerError { details } applied to form
    let (_dom, form) = mount_order_form(OrderForm {
        email: "bad".to_owned(),
        items: vec![OrderItem {
            title: String::new(),
            qty: 1,
        }],
    });
    let res = block_on(form.submit_server_fn(
        |_snapshot| {
            let err = err.clone();
            async move { Err::<ServerSubmitOutcome<(), ()>, _>(err) }
        },
        |()| SubmitErrors::new(),
        |e| server_fn_error_to_submit_errors(&e),
    ));
    assert!(matches!(
        res,
        FullstackSubmitResult::Rejected {
            source: ErrorSource::Server,
            ..
        }
    ));
    assert_eq!(
        form.form_errors(),
        vec!["form-level rule failed".to_owned()]
    );
    assert_eq!(
        form.field(OrderForm::fields().email()).visible_errors(),
        vec!["must be valid email".to_owned()]
    );
    let visible = form.visible_errors();
    assert!(visible.iter().any(|e| {
        e.target == ValidationTarget::Field(OrderForm::fields().email().identity().clone())
            && e.source == ErrorSource::Server
    }));
}

#[cfg(all(feature = "dioxus-fullstack", feature = "vld"))]
#[test]
fn fm_fx_05_vld_server_error_roundtrips_identically_through_builtin_and_vld_extractors() {
    use formoxus_fullstack::{extract_vld_server_error, vld_server_error_to_submit_errors};
    use vld::prelude::*;

    let schema = vld::object()
        .field("email", vld::string().email())
        .field(
            "items",
            vld::array(
                vld::object()
                    .field("title", vld::string().min(3))
                    .field("qty", vld::number().int().min(1)),
            ),
        );

    let invalid_input = serde_json::json!({
        "email": "not-an-email",
        "items": [
            { "title": "no", "qty": 0 }
        ]
    });
    let vld_err = schema
        .parse_value(&invalid_input)
        .expect_err("schema should reject invalid order");

    // 1. Real `vld::form::VldServerError` from `VldError` inside `ServerFnError::ServerError { details }`
    let vld_server_err = vld::form::VldServerError::from(vld_err);
    let server_fn_err = ServerFnError::ServerError {
        code: 422,
        message: "invalid".to_owned(),
        details: Some(serde_json::to_value(&vld_server_err).expect("serialize VldServerError")),
    };

    let extracted_vld =
        extract_vld_server_error(&server_fn_err).expect("extract real VldServerError");
    assert_eq!(extracted_vld, vld_server_err);

    let from_vld = vld_server_error_to_submit_errors(&extracted_vld);
    let from_builtin =
        extract_vld_server_errors(&server_fn_err).expect("extract via built-in payload");
    assert_eq!(from_vld, from_builtin);
    assert_eq!(from_vld.external_path_errors.len(), 3);
    assert!(
        from_vld
            .external_path_errors
            .iter()
            .any(|(path, _)| path == "email")
    );
    assert!(
        from_vld
            .external_path_errors
            .iter()
            .any(|(path, _)| path == "items[0].title")
    );
    assert!(
        from_vld
            .external_path_errors
            .iter()
            .any(|(path, _)| path == "items[0].qty")
    );

    // 2. Real `vld::form::VldServerError::internal("db down")` inside `ServerFnError::ServerError { details }`
    let internal_vld = vld::form::VldServerError::internal("db down");
    let internal_server_fn_err = ServerFnError::ServerError {
        code: 422,
        message: "invalid".to_owned(),
        details: Some(serde_json::to_value(&internal_vld).expect("serialize internal error")),
    };

    let extracted_internal =
        extract_vld_server_error(&internal_server_fn_err).expect("extract internal VldServerError");
    assert_eq!(extracted_internal, internal_vld);

    let internal_from_vld = vld_server_error_to_submit_errors(&extracted_internal);
    let internal_from_builtin =
        extract_vld_server_errors(&internal_server_fn_err).expect("extract internal via built-in");
    assert_eq!(internal_from_vld, internal_from_builtin);
    assert_eq!(internal_from_vld.form_errors, vec!["db down".to_owned()]);
    assert!(internal_from_vld.external_path_errors.is_empty());
}

#[cfg(all(feature = "dioxus-fullstack", feature = "vld"))]
#[test]
fn fm_fx_05_lossless_vld_error_routes_across_mid_flight_collection_reorder() {
    use formoxus_fullstack::{extract_vld_error, extract_vld_error_submit_errors};
    use vld::prelude::*;

    let (_dom, form) = mount_order_form(OrderForm {
        email: "ada@example.com".to_owned(),
        items: vec![
            OrderItem {
                title: "no".to_owned(),
                qty: 1,
            },
            OrderItem {
                title: "Valid Item".to_owned(),
                qty: 2,
            },
        ],
    });

    let rows = form.collection(OrderForm::fields().items());
    let initial_items = rows.items();
    let first_item = initial_items[0];
    let second_item = initial_items[1];
    let first_title = first_item.field(OrderItem::fields().title());
    let second_title = second_item.field(OrderItem::fields().title());

    let vld_schema = vld::object()
        .field("email", vld::string().email())
        .field(
            "items",
            vld::array(
                vld::object()
                    .field(
                        "title",
                        vld::string().min_msg(3, "title must be at least 3 chars"),
                    )
                    .field("qty", vld::number().int().min(1)),
            ),
        );

    let gate = ManualGate::new();
    let gate_for_call = gate.clone();
    let path_schema = order_path_schema();

    let mut submit_fut = Box::pin(form.submit_server_fn(
        move |snapshot| {
            let gate = gate_for_call.clone();
            let vld_err = vld_schema
                .parse_value(&serde_json::to_value(&snapshot.values).expect("serialize order"))
                .expect_err("items[0].title should fail vld validation");
            let server_fn_err = ServerFnError::ServerError {
                code: 422,
                message: "validation failed".to_owned(),
                details: Some(serde_json::to_value(&vld_err).expect("serialize lossless VldError")),
            };
            let addressing = snapshot.addressing;
            async move {
                gate.wait().await;
                Err::<ServerSubmitOutcome<(), ()>, _>((server_fn_err, addressing))
            }
        },
        |()| SubmitErrors::new(),
        move |(err, addressing)| {
            let raw_vld = extract_vld_error(&err).expect("extract lossless VldError");
            assert_eq!(raw_vld.issues.len(), 1);
            assert_eq!(
                raw_vld.issues[0].path,
                vec![
                    vld::error::PathSegment::Field("items".to_owned()),
                    vld::error::PathSegment::Index(0),
                    vld::error::PathSegment::Field("title".to_owned()),
                ]
            );
            extract_vld_error_submit_errors(&err, &path_schema, &addressing)
                .expect("map lossless VldError to SubmitErrors")
        },
    ));

    assert!(matches!(poll_once(&mut submit_fut), Poll::Pending));
    assert!(form.is_submitting());

    // Reorder the collection while the server request is in flight:
    // `first_item` moves to index 1, `second_item` moves to index 0.
    assert!(rows.swap(first_item.id(), second_item.id()));
    assert_eq!(first_item.index(), Some(1));
    assert_eq!(second_item.index(), Some(0));

    // Release server response: lossless `VldError` for `items[0].title` must resolve via
    // `snapshot.addressing` to `first_item`'s stable `CollectionItemId` with `ErrorSource::Server`.
    gate.release();
    assert!(matches!(
        poll_once(&mut submit_fut),
        Poll::Ready(FullstackSubmitResult::Rejected {
            source: ErrorSource::Server,
            ..
        })
    ));
    assert!(!form.is_submitting());
    assert_eq!(
        first_title.visible_errors(),
        vec!["title must be at least 3 chars".to_owned()]
    );
    assert!(second_title.visible_errors().is_empty());

    let visible = form.visible_errors();
    assert_eq!(visible.len(), 1);
    assert_eq!(
        visible[0].target,
        ValidationTarget::Field(first_title.identity())
    );
    assert_eq!(visible[0].source, ErrorSource::Server);
}
