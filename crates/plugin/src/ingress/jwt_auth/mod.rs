pub mod cache;
pub mod claims;
pub mod crypto;
pub mod plugin;
pub mod store;
pub mod validation;
pub mod wire;

pub use cache::{CacheHitKind, JwtCache, ProjectedClaims, is_plausible_jwt_shape};
pub use claims::{ClaimPath, resolve_claim_path};
pub use crypto::{
    ALG_INVALID, JwtAlgorithm, JwtValidationPolicy, JwtVerifyError, VerifiedToken, VerifierKey,
    verify_jwt,
};
pub use plugin::{JwtAuthPlugin, TokenSource};
pub use store::{
    DIR_FLAG_EXTERNAL_MODE, DIR_FLAG_WILDCARD_SINGLE, DirectoryLine, JwksKeyTable, JwksStore,
    KeyEntrySpec, KeySpan, MAX_JWKS_SLOTS, hash_kid_salted,
};
pub use validation::{
    JwtAuthConfig, JwtTokenSourceConfig, MODE_EXTERNAL, MODE_INTERNAL, validate_jwt_auth_config,
};
