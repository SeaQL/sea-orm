//! Entity-first migrations: snapshot both schemas, diff, plan, render.

mod normalize;
mod scan;
mod snapshot;

pub use scan::{ScanOptions, current_namespace, scan_database, scan_entities};
pub use snapshot::*;
