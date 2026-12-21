//! `agent.yaml`: the single source of truth for a sandboxed agent session.
//!
//! This crate is shared by the daemon, the CLI and the desktop backend. It owns:
//! - parsing and JSON Schema validation ([`load`]),
//! - the built-in presets ([`presets`]),
//! - the layered merge (preset → file → profile → user sign-in) with per-field
//!   provenance ([`merge`]),
//! - each agent's credential (from the agent catalog) and the per-user choice
//!   of it ([`auth`]),
//! - the typed, fully-resolved model ([`model`]),
//! - repo inspection and the starter file written by `fortling init` ([`init`]),
//! - comment-preserving edits such as "allow this host" ([`edit`]).
//!
//! It has no I/O beyond reading the repo for `init`, and no runtime dependencies.

pub mod auth;
pub use fortling_catalog as catalog;
pub mod edit;
pub mod error;
pub use fortling_hostmatch as host;
pub mod init;
pub mod load;
pub mod merge;
pub mod model;
pub mod presets;
pub mod settings;

pub use error::{Error, SchemaViolation};
pub use host::matches_any as host_matches_any;
pub use load::{SpecFile, parse_and_validate};
pub use merge::{FieldOrigin, Layer, ListOp, Resolved};
pub use model::ResolvedSpec;

/// The published JSON Schema for `agent.yaml`.
pub const SCHEMA_JSON: &str = include_str!("../../../schema/agent.schema.json");

/// Conventional file name.
pub const SPEC_FILE_NAME: &str = "agent.yaml";

/// Resolve a spec file end to end: parse, validate, merge preset + file + profile,
/// and build the typed model. Returns the resolved view (with provenance), the typed
/// model and any non-fatal warnings.
pub fn resolve(
    text: &str,
    profile: Option<&str>,
) -> Result<(Resolved, ResolvedSpec, Vec<String>), Error> {
    resolve_for(text, profile, None)
}

/// As [`resolve`], with the user's agent sign-in layered on top (M5.5). Pass
/// `None` for what the repo alone grants (approval compares that).
pub fn resolve_for(
    text: &str,
    profile: Option<&str>,
    user: Option<auth::User<'_>>,
) -> Result<(Resolved, ResolvedSpec, Vec<String>), Error> {
    let file = parse_and_validate(text)?;
    let resolved = merge::resolve_for(&file, profile, user)?;
    let (spec, warnings) = ResolvedSpec::from_resolved(&resolved)?;
    Ok((resolved, spec, warnings))
}
