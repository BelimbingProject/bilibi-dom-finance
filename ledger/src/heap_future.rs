//! Keep a large step of an async chain off the worker's stack.
use std::{future::Future, pin::Pin};

/// Builds a future in this function's own short-lived frame and hands back
/// only the pointer: `on_heap(|| self.save(tx, input)).await`.
///
/// `Box::pin(self.save(tx, input)).await` is not the same. There the caller
/// builds the future in its own frame before moving it to the heap, and an
/// unoptimized build keeps that room for as long as the call runs. A handler
/// with many arms then holds room for every arm while it runs one. Use this
/// where a page event or an operation handler starts a reviewed write.
#[inline(never)]
pub fn on_heap<F: Future>(make: impl FnOnce() -> F) -> Pin<Box<F>> {
    Box::pin(make())
}
