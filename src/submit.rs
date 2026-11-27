//! Managed asynchronous submission orchestration.
//!
//! Flushes debounced async validators (`debounce_ms = 0`), awaits pending async validations,
//! rejects concurrent double-submits via `SubmitBlocker::AlreadySubmitting` without incrementing
//! `submission_attempts`, passes an immutable [`SubmissionSnapshot`] to the submit handler, and
//! applies the resulting [`SubmissionOutcome`] safely with drop-cancellation cleanup.

use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;

use dioxus::signals::ReadableExt;
use formcore::{
    ErrorSource, FormEffects, SubmissionId, SubmissionOutcome, SubmissionSnapshot, SubmitBlocker,
    SubmitDecision, SubmitErrors, SubmitIntent,
};

use crate::handles::FormHandle;
use crate::runtime::{SubmitWaitFuture, SubmitWaitOutcome, SubmitWaiterEntry, SubmitWaiterState};

/// High-level result returned by [`FormHandle::submit`] and [`FormHandle::submit_with_intent`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ManagedSubmitResult<E = String> {
    /// Submit handler executed and returned [`SubmissionOutcome::Accepted`].
    Accepted,
    /// Submit handler executed and returned [`SubmissionOutcome::Rejected`].
    Rejected {
        /// Whether the rejection came from client submit logic or a server response.
        source: ErrorSource,
        /// Structured errors applied to the form.
        errors: SubmitErrors<E>,
    },
    /// Submission was blocked before invoking the handler (e.g., `AlreadySubmitting`,
    /// `ParseErrors`, `ValidationErrors`, `PendingAsyncValidation`).
    Blocked(Vec<SubmitBlocker>),
    /// Submission was cancelled (handler returned `Cancelled`, a draft mutation invalidated
    /// pending async validation, or the owning form reset/unmounted mid-flight).
    Cancelled,
}

struct ActiveSubmissionDropGuard<M: Clone + 'static, E: 'static> {
    form: FormHandle<M, E>,
    submission_id: Option<SubmissionId>,
}

impl<M: Clone + 'static, E: 'static> ActiveSubmissionDropGuard<M, E> {
    fn new(form: FormHandle<M, E>, submission_id: SubmissionId) -> Self {
        Self {
            form,
            submission_id: Some(submission_id),
        }
    }

    fn disarm(&mut self) {
        self.submission_id = None;
    }
}

impl<M: Clone + 'static, E: 'static> Drop for ActiveSubmissionDropGuard<M, E> {
    fn drop(&mut self) {
        if let Some(id) = self.submission_id.take() {
            self.form.finish_submission(id, SubmissionOutcome::Cancelled);
        }
    }
}

impl<M: Clone + 'static, E: Clone + 'static> FormHandle<M, E> {
    /// Runs managed async form submission with [`SubmitIntent::Default`].
    ///
    /// 1. Guards concurrent submits (`Err(SubmitBlocker::AlreadySubmitting)` -> `Blocked` with
    ///    zero increment of `submission_attempts`).
    /// 2. Runs synchronous validators and flushes debounced async validators (`debounce_ms = 0`).
    /// 3. Awaits any pending async validators; cancels cleanly if a draft mutation, `reset()`, or
    ///    owner unmount occurs while awaiting.
    /// 4. Passes [`SubmissionSnapshot<M, SubmitIntent>`] to `handler` and applies its
    ///    [`SubmissionOutcome<E>`].
    pub async fn submit<F, Fut>(&self, handler: F) -> ManagedSubmitResult<E>
    where
        F: FnOnce(SubmissionSnapshot<M, SubmitIntent>) -> Fut,
        Fut: Future<Output = SubmissionOutcome<E>>,
    {
        self.submit_with_intent(SubmitIntent::Default, handler)
            .await
    }

    /// Runs managed async form submission with a caller-supplied `intent`.
    pub async fn submit_with_intent<Intent, F, Fut>(
        &self,
        intent: Intent,
        handler: F,
    ) -> ManagedSubmitResult<E>
    where
        Intent: Clone + 'static,
        F: FnOnce(SubmissionSnapshot<M, Intent>) -> Fut,
        Fut: Future<Output = SubmissionOutcome<E>>,
    {
        let start_generation = {
            let Ok(rt) = self.runtime.try_read() else {
                return ManagedSubmitResult::Cancelled;
            };
            if !rt.is_active() {
                return ManagedSubmitResult::Cancelled;
            }
            rt.submit_generation.get()
        };

        let Some(request_result) = self.request_submit_with_intent(intent.clone()) else {
            return ManagedSubmitResult::Cancelled;
        };

        let snapshot = match request_result {
            Err(blocker) => return ManagedSubmitResult::Blocked(vec![blocker]),
            Ok(transition) => match transition.decision {
                SubmitDecision::Ready(snapshot) => snapshot,
                SubmitDecision::Blocked(blockers) => {
                    return ManagedSubmitResult::Blocked(blockers);
                }
                SubmitDecision::AwaitingAsyncValidation { form_version, .. } => {
                    let wait_fut = {
                        let Ok(rt) = self.runtime.try_read() else {
                            return ManagedSubmitResult::Cancelled;
                        };
                        if !rt.is_active() || rt.submit_generation.get() != start_generation {
                            return ManagedSubmitResult::Cancelled;
                        }
                        let state = Rc::new(RefCell::new(SubmitWaiterState {
                            outcome: None,
                            waker: None,
                        }));
                        rt.submit_waiters.borrow_mut().push(SubmitWaiterEntry {
                            expected_version: form_version,
                            generation: start_generation,
                            state: Rc::clone(&state),
                        });
                        SubmitWaitFuture { state }
                    };

                    match wait_fut.await {
                        SubmitWaitOutcome::Cancelled => return ManagedSubmitResult::Cancelled,
                        SubmitWaitOutcome::Ready | SubmitWaitOutcome::Blocked => {
                            let still_valid = self.runtime.try_read().is_ok_and(|rt| {
                                rt.is_active() && rt.submit_generation.get() == start_generation
                            });
                            if !still_valid {
                                return ManagedSubmitResult::Cancelled;
                            }

                            let Some(begin_result) = self.commit(|core| {
                                match core.begin_submission_with_intent(intent) {
                                    Ok(transition) => {
                                        let effects = transition.effects.clone();
                                        (Ok(transition), effects)
                                    }
                                    Err(blocker) => (Err(blocker), FormEffects::new()),
                                }
                            }) else {
                                return ManagedSubmitResult::Cancelled;
                            };

                            match begin_result {
                                Err(blocker) => {
                                    return ManagedSubmitResult::Blocked(vec![blocker]);
                                }
                                Ok(transition) => match transition.decision {
                                    SubmitDecision::Ready(snapshot) => snapshot,
                                    SubmitDecision::Blocked(blockers) => {
                                        return ManagedSubmitResult::Blocked(blockers);
                                    }
                                    SubmitDecision::AwaitingAsyncValidation { .. } => {
                                        return ManagedSubmitResult::Cancelled;
                                    }
                                },
                            }
                        }
                    }
                }
            },
        };

        let submission_id = snapshot.submission_id;
        let mut cancel_guard = ActiveSubmissionDropGuard::new(*self, submission_id);

        let outcome = handler(snapshot).await;

        cancel_guard.disarm();

        let still_valid = self
            .runtime
            .try_read()
            .is_ok_and(|rt| rt.is_active() && rt.submit_generation.get() == start_generation);
        if !still_valid {
            return ManagedSubmitResult::Cancelled;
        }

        self.finish_submission(submission_id, outcome.clone());

        match outcome {
            SubmissionOutcome::Accepted => ManagedSubmitResult::Accepted,
            SubmissionOutcome::Cancelled => ManagedSubmitResult::Cancelled,
            SubmissionOutcome::Rejected { source, errors } => {
                ManagedSubmitResult::Rejected { source, errors }
            }
        }
    }
}
