//! Async task spawning, debounce timers, cancellation, and deterministic test scheduling.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use dioxus::core::{Runtime, RuntimeGuard, ScopeId, Task};

/// Opaque identifier for a task spawned through [`TaskSpawner`].
pub type TaskHandleId = u64;

/// Boxed local future executed by a [`TaskSpawner`].
pub type BoxFuture = Pin<Box<dyn Future<Output = ()> + 'static>>;

/// Host seam for spawning, debouncing, and cancelling async form tasks.
pub trait TaskSpawner: 'static {
    /// Spawns `future` and returns a handle usable with [`Self::cancel`], or `None` if inactive.
    fn spawn(&mut self, future: BoxFuture) -> Option<TaskHandleId>;

    /// Cancels a previously spawned task handle if still active.
    fn cancel(&mut self, handle: TaskHandleId);

    /// Removes a completed task handle from internal tracking without cancelling it.
    fn forget(&mut self, handle: TaskHandleId);

    /// Cancels all currently tracked tasks (invoked when the owning component unmounts).
    fn cancel_all(&mut self);

    /// Returns the number of currently tracked (unforgotten, uncancelled) tasks.
    fn tracked_task_count(&self) -> usize;

    /// Creates a debounce delay future completing after `debounce_ms` milliseconds.
    fn sleep_ms(&self, debounce_ms: u32) -> BoxFuture;
}

/// Production Dioxus `0.8` task runner backed by `(Option<Weak<Runtime>>, ScopeId)` and
/// `futures-timer` (Web WASM via `wasm-bindgen` + Blitz Native with zero `web-sys` / `tokio`).
///
/// Captures only a `Weak<Runtime>` to prevent reference cycles, guards every spawn with the
/// owner's `active` flag so unmounted scopes never panic on `get_state(scope)`, and enters
/// `Runtime::in_scope(owner_scope, ...)` when triggered outside an active VDOM scope.
pub struct DioxusTaskRunner {
    runtime: Option<Weak<Runtime>>,
    owner_scope: ScopeId,
    active: Rc<Cell<bool>>,
    next_id: TaskHandleId,
    tasks: HashMap<TaskHandleId, Task>,
}

impl DioxusTaskRunner {
    /// Captures the active Dioxus [`Runtime`] (as `Weak`) and current [`ScopeId`].
    pub fn for_current_scope(active: Rc<Cell<bool>>) -> Self {
        let (runtime, owner_scope) = match Runtime::try_current() {
            Some(rt) => {
                let scope = rt.try_current_scope_id().unwrap_or(ScopeId::ROOT);
                (Some(Rc::downgrade(&rt)), scope)
            }
            None => (None, ScopeId::ROOT),
        };
        Self {
            runtime,
            owner_scope,
            active,
            next_id: 1,
            tasks: HashMap::new(),
        }
    }

    /// Creates a [`DioxusTaskRunner`] targeting an explicit `(Option<Weak<Runtime>>, ScopeId)`.
    pub fn with_runtime(
        runtime: Option<Weak<Runtime>>,
        owner_scope: ScopeId,
        active: Rc<Cell<bool>>,
    ) -> Self {
        Self {
            runtime,
            owner_scope,
            active,
            next_id: 1,
            tasks: HashMap::new(),
        }
    }

    /// Returns the captured owning [`ScopeId`].
    pub fn owner_scope(&self) -> ScopeId {
        self.owner_scope
    }

    /// Returns the number of currently tracked tasks.
    pub fn tracked_task_count(&self) -> usize {
        self.tasks.len()
    }

    /// Removes a completed task handle from the internal map without cancelling it.
    pub fn forget(&mut self, handle: TaskHandleId) {
        self.tasks.remove(&handle);
    }
}

impl TaskSpawner for DioxusTaskRunner {
    fn spawn(&mut self, future: BoxFuture) -> Option<TaskHandleId> {
        if !self.active.get() {
            return None;
        }
        let rt = self.runtime.as_ref()?.upgrade()?;
        if !self.active.get() {
            return None;
        }

        let owner_scope = self.owner_scope;
        let task = rt.in_scope(owner_scope, || dioxus::core::spawn(future));
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.tasks.insert(id, task);
        Some(id)
    }

    fn cancel(&mut self, handle: TaskHandleId) {
        let Some(task) = self.tasks.remove(&handle) else {
            return;
        };
        if let Some(rt) = self.runtime.as_ref().and_then(Weak::upgrade) {
            let _guard = RuntimeGuard::new(rt);
            dioxus::core::remove_future(task);
        }
    }

    fn forget(&mut self, handle: TaskHandleId) {
        self.tasks.remove(&handle);
    }

    fn cancel_all(&mut self) {
        let drained: Vec<Task> = self.tasks.drain().map(|(_, task)| task).collect();
        if drained.is_empty() {
            return;
        }
        if let Some(rt) = self.runtime.as_ref().and_then(Weak::upgrade) {
            let _guard = RuntimeGuard::new(rt);
            for task in drained {
                dioxus::core::remove_future(task);
            }
        }
    }

    fn tracked_task_count(&self) -> usize {
        self.tasks.len()
    }

    fn sleep_ms(&self, debounce_ms: u32) -> BoxFuture {
        if debounce_ms == 0 {
            Box::pin(core::future::ready(()))
        } else {
            let duration = Duration::from_millis(u64::from(debounce_ms));
            Box::pin(futures_timer::Delay::new(duration))
        }
    }
}

struct InlineSpawnerState {
    now_ms: u64,
    next_id: TaskHandleId,
    tasks: BTreeMap<TaskHandleId, BoxFuture>,
    total_spawned: usize,
    total_cancelled: usize,
}

/// Deterministic, virtual-clock [`TaskSpawner`] for headless and `VirtualDom` integration tests.
///
/// Clone the spawner handle before passing one clone into [`crate::use_form_with_spawner`] so
/// tests can advance the virtual clock, poll ready tasks, and assert cancellation counts without
/// real wall-clock sleeps.
#[derive(Clone)]
pub struct InlineTestSpawner {
    state: Rc<RefCell<InlineSpawnerState>>,
}

impl Default for InlineTestSpawner {
    fn default() -> Self {
        Self::new()
    }
}

impl InlineTestSpawner {
    /// Creates a new [`InlineTestSpawner`] starting at virtual time `0ms`.
    pub fn new() -> Self {
        Self {
            state: Rc::new(RefCell::new(InlineSpawnerState {
                now_ms: 0,
                next_id: 1,
                tasks: BTreeMap::new(),
                total_spawned: 0,
                total_cancelled: 0,
            })),
        }
    }

    /// Returns the current virtual clock in milliseconds.
    pub fn now_ms(&self) -> u64 {
        self.state.borrow().now_ms
    }

    /// Returns the number of currently pending (uncompleted, uncancelled) tasks.
    pub fn pending_task_count(&self) -> usize {
        self.state.borrow().tasks.len()
    }

    /// Returns the cumulative number of tasks spawned.
    pub fn total_spawned(&self) -> usize {
        self.state.borrow().total_spawned
    }

    /// Returns the cumulative number of tasks cancelled via `cancel` or `cancel_all`.
    pub fn total_cancelled(&self) -> usize {
        self.state.borrow().total_cancelled
    }

    /// Polls all currently pending tasks repeatedly until no more tasks complete.
    ///
    /// Drops all internal borrows while polling each future so tasks may freely spawn or cancel
    /// sibling tasks re-entrantly. Returns the number of tasks that completed during this call.
    pub fn poll_ready(&self) -> usize {
        let waker = noop_waker();
        let mut completed_total = 0usize;

        loop {
            let ids: Vec<TaskHandleId> = self.state.borrow().tasks.keys().copied().collect();
            if ids.is_empty() {
                break;
            }
            let mut progressed = false;

            for id in ids {
                let maybe_fut = self.state.borrow_mut().tasks.remove(&id);
                let Some(mut fut) = maybe_fut else {
                    continue;
                };
                let mut cx = Context::from_waker(&waker);
                match fut.as_mut().poll(&mut cx) {
                    Poll::Ready(()) => {
                        completed_total += 1;
                        progressed = true;
                    }
                    Poll::Pending => {
                        self.state.borrow_mut().tasks.insert(id, fut);
                    }
                }
            }

            if !progressed {
                break;
            }
        }

        completed_total
    }

    /// Advances the virtual clock by `delta_ms` milliseconds and polls all ready tasks.
    pub fn advance_ms(&self, delta_ms: u64) -> usize {
        {
            let mut st = self.state.borrow_mut();
            st.now_ms = st.now_ms.saturating_add(delta_ms);
        }
        self.poll_ready()
    }
}

struct VirtualDelay {
    state: Rc<RefCell<InlineSpawnerState>>,
    target_ms: u64,
}

impl Future for VirtualDelay {
    type Output = ();

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.state.borrow().now_ms >= self.target_ms {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}

impl TaskSpawner for InlineTestSpawner {
    fn spawn(&mut self, future: BoxFuture) -> Option<TaskHandleId> {
        let mut st = self.state.borrow_mut();
        let id = st.next_id;
        st.next_id = st.next_id.saturating_add(1);
        st.total_spawned += 1;
        st.tasks.insert(id, future);
        Some(id)
    }

    fn cancel(&mut self, handle: TaskHandleId) {
        let mut st = self.state.borrow_mut();
        if st.tasks.remove(&handle).is_some() {
            st.total_cancelled += 1;
        }
    }

    fn forget(&mut self, handle: TaskHandleId) {
        self.state.borrow_mut().tasks.remove(&handle);
    }

    fn cancel_all(&mut self) {
        let mut st = self.state.borrow_mut();
        let count = st.tasks.len();
        st.tasks.clear();
        st.total_cancelled += count;
    }

    fn tracked_task_count(&self) -> usize {
        self.state.borrow().tasks.len()
    }

    fn sleep_ms(&self, debounce_ms: u32) -> BoxFuture {
        if debounce_ms == 0 {
            Box::pin(core::future::ready(()))
        } else {
            let target_ms = self
                .state
                .borrow()
                .now_ms
                .saturating_add(u64::from(debounce_ms));
            Box::pin(VirtualDelay {
                state: Rc::clone(&self.state),
                target_ms,
            })
        }
    }
}

struct NoopWake;

impl Wake for NoopWake {
    fn wake(self: Arc<Self>) {}
    fn wake_by_ref(self: &Arc<Self>) {}
}

fn noop_waker() -> Waker {
    Waker::from(Arc::new(NoopWake))
}
