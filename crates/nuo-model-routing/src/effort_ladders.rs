//! Effort ladders that **code** names.
//!
//! A surface's ladder is its own declaration: `provider.toml` lists
//! `effort_levels` per baseline, and that is where a vendor's ladder lives
//! (ADR-0001). What remains here are the ladders referenced by a compiled
//! baseline — the cased custom-route rows — named for their **shape**, because
//! a vendor name in this file would be a vocabulary the core is not allowed to
//! have.

use nuo_protocol::Effort;

/// `low`/`high`/`max`: the conservative three-rung ladder for surfaces whose
/// accepted **strings** are unverified beyond those presets.
///
/// For a surface whose accepted strings are unverified beyond these presets:
/// offering a rung the server would reject is the failure mode to avoid, and a
/// gapped ladder snaps between the rungs it has. A surface that accepts the whole
/// closed vocabulary declares it in its own `effort_levels` instead.
pub const LOW_HIGH_MAX: &[Effort] = &[Effort::Low, Effort::High, Effort::Max];

/// `low`/`high`/`xhigh`/`max`: a four-rung ladder for a surface that has no
/// `medium`.
pub const LOW_HIGH_XHIGH_MAX: &[Effort] = &[Effort::Low, Effort::High, Effort::Xhigh, Effort::Max];
