//! Schema catalog for the role dialogue memory database.
//!
//! `role_memory.db` is a second durable SQLite file. It gets the same
//! baseline/ledger/verification contract as `nuo.db`, with its own catalog.

use super::catalog::{Body, Migration};
use super::schema::Schema;

pub const CURRENT_DB_VERSION: u32 = 3;

pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "baseline",
        code_revision: 1,
        body: Body::Sql(include_str!(
            "../../../migrations/role_memory/0001_baseline.sql"
        )),
    },
    Migration {
        version: 2,
        name: "profile",
        code_revision: 1,
        body: Body::Sql(include_str!(
            "../../../migrations/role_memory/0002_profile.sql"
        )),
    },
    Migration {
        version: 3,
        name: "retention",
        code_revision: 1,
        body: Body::Sql(include_str!(
            "../../../migrations/role_memory/0003_retention.sql"
        )),
    },
];

pub static ROLE_MEMORY_SCHEMA: Schema =
    Schema::new("role_memory.db", MIGRATIONS, CURRENT_DB_VERSION);

#[cfg(test)]
pub const BASELINE_CHECKSUM: &str =
    "4aaca9275e6b426d38bf802edc7fd4128c65e791a5c772912569ab99d6c67e2c";
