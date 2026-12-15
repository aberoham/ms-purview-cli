//! Validated inputs: what a command needs from an argument or a wire
//! record, with a targeted error when something is missing
//! (`docs/SPEC.md` sections 3.4 and 7.1).

use crate::error::{PurviewError, Result};
use crate::model::wire::{CaseRecord, OperationRecord, OperationStatus, SearchRecord};
use crate::routes::{CaseId, HoldId, OperationId, ReviewSetId, SearchId};

/// A `<case>` argument: a case id, or else an exact display name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaseKey {
    Id(CaseId),
    Name(String),
}

impl CaseKey {
    /// A GUID is an id; anything else is a display name, matched exactly.
    /// A blank argument is refused.
    pub fn parse(text: &str) -> Result<Self> {
        if text.trim().is_empty() {
            return Err(PurviewError::message(
                "<case> was given an empty value; pass a case id or its exact display name",
            ));
        }
        Ok(match CaseId::parse(text) {
            Some(id) => Self::Id(id),
            None => Self::Name(text.to_owned()),
        })
    }
}

/// A `<search>` argument: a search id, or else an exact display name
/// within the case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchKey {
    Id(SearchId),
    Name(String),
}

impl SearchKey {
    pub fn parse(text: &str) -> Result<Self> {
        if text.trim().is_empty() {
            return Err(PurviewError::message(
                "<search> was given an empty value; pass a search id or its exact display name",
            ));
        }
        Ok(match SearchId::parse(text) {
            Some(id) => Self::Id(id),
            None => Self::Name(text.to_owned()),
        })
    }
}

/// How `hold get` names a hold (`docs/SPEC.md` section 3.5). Either way
/// it is found in the case's hold list before any read of the hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoldKey {
    /// `--hold-id`: matches a policy's `id` only, never a name.
    Id(HoldId),
    /// `<hold>`: one policy's `id` or one policy's exact `displayName`,
    /// compared whole. A hold id cannot be told from a name by its form
    /// (Derived), so the text is kept as given.
    IdOrName(String),
}

impl HoldKey {
    /// `--hold-id ID`, refused unless `HoldId::parse` accepts it. The
    /// value is never repeated.
    pub fn id(text: &str) -> Result<Self> {
        HoldId::parse(text).map(Self::Id).ok_or_else(|| {
            PurviewError::message(
                "--hold-id is not a hold id: an id is 1 to 128 characters with no white space, \
                 control or invisible character, none of / \\ ? # % { }, no leading -, and \
                 nothing a plan would show otherwise, such as a token-shaped word; \
                 'purview hold list <case>' lists the ids",
            )
        })
    }

    /// `<hold>`, refused when blank.
    pub fn id_or_name(text: &str) -> Result<Self> {
        if text.trim().is_empty() {
            return Err(PurviewError::message(
                "<hold> was given an empty value; pass a hold id or its exact display name",
            ));
        }
        Ok(Self::IdOrName(text.to_owned()))
    }
}

/// How `review-set get` names a review set (`docs/SPEC.md` section 3.5).
/// Either way it is found in the case's review-set list before any read of
/// the set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewSetKey {
    /// `--review-set-id`: matches a review set's `id` only, never a name.
    Id(ReviewSetId),
    /// `<review-set>`: one review set's `id` or one review set's exact
    /// `displayName`, compared whole. The id observed was a hyphenated
    /// GUID (Observed, `docs/api-notes.md`, "PR 10.0 (partial)"), but any
    /// opaque id is accepted, so the text is kept as given.
    IdOrName(String),
}

impl ReviewSetKey {
    /// `--review-set-id ID`, refused unless `ReviewSetId::parse` accepts
    /// it. The value is never repeated.
    pub fn id(text: &str) -> Result<Self> {
        ReviewSetId::parse(text).map(Self::Id).ok_or_else(|| {
            PurviewError::message(
                "--review-set-id is not a review set id: an id is 1 to 128 characters with no \
                 white space, control or invisible character, none of / \\ ? # % { }, no \
                 leading -, and nothing a plan would show otherwise, such as a token-shaped \
                 word; 'purview review-set list <case>' lists the ids",
            )
        })
    }

    /// `<review-set>`, refused when blank.
    pub fn id_or_name(text: &str) -> Result<Self> {
        if text.trim().is_empty() {
            return Err(PurviewError::message(
                "<review-set> was given an empty value; pass a review set id or its exact \
                 display name",
            ));
        }
        Ok(Self::IdOrName(text.to_owned()))
    }
}

/// An `<op>` argument: 32 hexadecimal characters (Observed).
pub fn operation_id(text: &str) -> Result<OperationId> {
    // The value is not repeated: a pasted URL or token would land in the
    // error.
    OperationId::parse(text).ok_or_else(|| {
        PurviewError::message(
            "<op> is not an operation id: an operation id is 32 hexadecimal characters with no \
             hyphens",
        )
    })
}

/// A case record with a usable id.
#[derive(Debug, Clone, PartialEq)]
pub struct CaseRef {
    pub id: CaseId,
    pub record: CaseRecord,
}

impl CaseRef {
    pub fn new(record: CaseRecord) -> Result<Self> {
        let id = record
            .id
            .as_deref()
            .and_then(CaseId::parse)
            .ok_or_else(|| PurviewError::message("Graph returned a case without a valid id"))?;
        Ok(Self { id, record })
    }
}

/// A search record with a usable id.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchRef {
    pub id: SearchId,
    pub record: SearchRecord,
}

impl SearchRef {
    pub fn new(record: SearchRecord) -> Result<Self> {
        let id = record
            .id
            .as_deref()
            .and_then(SearchId::parse)
            .ok_or_else(|| PurviewError::message("Graph returned a search without a valid id"))?;
        Ok(Self { id, record })
    }
}

/// An operation that can be polled: it has a valid id and a status.
#[derive(Debug, Clone, PartialEq)]
pub struct PollTarget {
    pub id: OperationId,
    pub status: OperationStatus,
}

impl PollTarget {
    pub fn new(record: &OperationRecord) -> Result<Self> {
        let id = record
            .id
            .as_deref()
            .and_then(OperationId::parse)
            .ok_or_else(|| {
                PurviewError::message("Graph returned an operation without a valid id")
            })?;
        if record.status == OperationStatus::Missing {
            return Err(PurviewError::message(format!(
                "Graph returned operation {id} without a status"
            )));
        }
        Ok(Self {
            id,
            status: record.status.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_guid_is_an_id_and_anything_else_a_name() {
        assert_eq!(
            CaseKey::parse(" 00000000-0000-4000-8000-000000000031 ").unwrap(),
            CaseKey::Id(CaseId::parse("00000000-0000-4000-8000-000000000031").unwrap())
        );
        assert_eq!(
            CaseKey::parse("Orders review").unwrap(),
            CaseKey::Name("Orders review".into())
        );
        assert!(CaseKey::parse(" ").is_err());
        assert!(SearchKey::parse("").is_err());
        assert!(operation_id("00000000-0000-4000-8000-000000000031").is_err());
    }

    #[test]
    fn records_without_a_usable_id_or_status_are_refused() {
        let case = CaseRecord::from_value(json!({"id": "not-a-guid"})).unwrap();
        assert!(CaseRef::new(case).is_err());
        let operation =
            OperationRecord::from_value(json!({"id": "x", "status": "running"})).unwrap();
        assert!(PollTarget::new(&operation).is_err());
        let operation = OperationRecord::from_value(json!({
            "id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001",
        }))
        .unwrap();
        assert!(PollTarget::new(&operation).is_err());
    }
}
