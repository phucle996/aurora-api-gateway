//! HTTP Cache Store Egress Plugin Module (`http_cache_store`).

pub mod plugin;

pub use plugin::{HttpCacheStoreConfig, HttpCacheStorePlugin};

pub mod validation;
