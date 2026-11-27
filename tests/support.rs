use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Wake, Waker};

use dioxus::core::{NoOpMutations, VirtualDom};
use formoxus::Form;

#[derive(Form, Clone, Debug, Default, PartialEq)]
pub struct TwoFieldModel {
    pub a: String,
    pub b: String,
    pub age: u32,
}

#[derive(Form, Clone, Debug, Default, PartialEq)]
pub struct RowModel {
    pub title: String,
    pub qty: u32,
}

#[derive(Form, Clone, Debug, Default, PartialEq)]
pub struct ListFormModel {
    pub heading: String,
    pub rows: Vec<RowModel>,
}

pub fn render_now(dom: &mut VirtualDom) {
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

/// Minimal single-threaded blocking executor for async `VirtualDom` tests (zero `tokio`).
pub fn block_on<F: Future>(future: F) -> F::Output {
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

/// Polls a future once using a no-op waker.
pub fn poll_once<F: Future + Unpin>(future: &mut F) -> Poll<F::Output> {
    struct Noop;
    impl Wake for Noop {
        fn wake(self: Arc<Self>) {}
    }
    let waker = Waker::from(Arc::new(Noop));
    let mut cx = Context::from_waker(&waker);
    Pin::new(future).poll(&mut cx)
}

/// Manual one-shot gate future for pausing async validators or submit handlers in tests.
#[derive(Clone)]
pub struct ManualGate {
    inner: Rc<RefCell<ManualGateState>>,
}

struct ManualGateState {
    released: bool,
    waker: Option<Waker>,
}

impl ManualGate {
    pub fn new() -> Self {
        Self {
            inner: Rc::new(RefCell::new(ManualGateState {
                released: false,
                waker: None,
            })),
        }
    }

    pub fn release(&self) {
        let waker = {
            let mut st = self.inner.borrow_mut();
            st.released = true;
            st.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    pub fn wait(&self) -> ManualGateFuture {
        ManualGateFuture {
            inner: Rc::clone(&self.inner),
        }
    }
}

pub struct ManualGateFuture {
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
