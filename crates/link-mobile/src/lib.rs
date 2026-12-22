//! sai link's device side for the phone app: pairing, connect, requests and
//! subscriptions, exposed to Dart through flutter_rust_bridge 2 (`api`).

pub mod api;
mod frb_generated;

#[cfg(test)]
mod tests;
