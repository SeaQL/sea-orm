//! Suggested fixes emitted during schema discovery.
//!
//! Suggestions are heuristic-powered proposals for renames and other changes
//! that the system can reasonably detect. Suggestions reference the changes
//! they act upon via [`ChangeId`].
//!
//! The `assumptions` flag decides whether a suggestion is *acted on*, not
//! whether it is reported:
//!
//! - With assumptions on, a detected rename is auto-applied and the suggestion
//!   records what was done (and how to override it).
//! - With assumptions off, the same rename falls back to DROP + ADD and the
//!   suggestion says so.
//! - Enum variant changes and enum renames can never be auto-applied, so their
//!   suggestions are reported the same way either way.

use super::changes::ChangeId;

/// A suggested fix detected by heuristic analysis during schema discovery.
#[cfg_attr(docsrs, doc(cfg(feature = "schema-sync")))]
#[derive(Debug, Clone)]
pub struct DiscoverSuggestion {
    /// The category of suggestion.
    pub kind: SuggestionKind,
    /// Human-readable description of the suggested change.
    pub message: String,
    /// IDs of the changes this suggestion relates to (e.g. the ADD + DROP that form a rename).
    pub related_changes: Vec<ChangeId>,
}

/// Categories of schema discovery suggestions.
///
/// These are changes the system detects heuristically. Whether one is
/// auto-applied depends on the `assumptions` flag; whether it is reported
/// does not.
#[cfg_attr(docsrs, doc(cfg(feature = "schema-sync")))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SuggestionKind {
    /// A column or table was removed and a matching one added — an obvious
    /// rename. Auto-applied when `assumptions` is on, reported as a proposal
    /// when it is off.
    PossibleRename,
    /// An enum type exists in both DB and entities but with different variants.
    /// Never auto-applied: adding variants needs `ALTER TYPE ... ADD VALUE` and
    /// removing them needs the type recreated, so this always has to be
    /// migrated by hand.
    EnumVariantChange,
    /// An enum type appears to have been renamed (same variants, different
    /// name). Never auto-applied — needs `ALTER TYPE ... RENAME TO`.
    EnumRename,
}
