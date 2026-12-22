//! Placeholder for flutter_rust_bridge's generated glue, so the crate builds
//! and tests on its own. `flutter_rust_bridge_codegen generate` (run from
//! `mobile/`) overwrites this file with the real one.

use std::marker::PhantomData;

/// Stand-in for the generated `StreamSink`: same `add` shape, delivers
/// nothing.
pub struct StreamSink<T> {
    _t: PhantomData<fn(T)>,
}

impl<T> StreamSink<T> {
    pub fn add(&self, _value: T) -> Result<(), String> {
        Err("flutter_rust_bridge glue not generated".into())
    }
}
