//! HTTP Cache Lookup Ingress Plugin Module (`http_cache_lookup`).

pub mod plugin;

pub use plugin::{HttpCacheLookupConfig, HttpCacheLookupPlugin};

pub mod validation;
