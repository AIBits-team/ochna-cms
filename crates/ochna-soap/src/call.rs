//! The adapter's view of an operation: what a request means, independent of
//! XML. [`Call`] is the SOAP counterpart of a REST request: the server turns
//! it into calls on the enforcement point and a [`Reply`] back into XML.

use ochna_query::{Filter, ItemVersion, Record, SortSpec, Target, WorkflowOp};
use uuid::Uuid;

/// What kind of permission an operation needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Create,
    Update,
    Delete,
    Publish,
    /// `update` or `publish`: pending draft versions (ADR-017).
    Draft,
}

/// Arguments of a list request (the same as `GET /items/{collection}`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ListArgs {
    /// `None`: every readable field.
    pub fields: Option<Vec<String>>,
    pub filter: Option<Filter>,
    pub sort: Vec<SortSpec>,
    pub limit: Option<u32>,
    pub offset: u64,
    pub total_count: bool,
    /// `draft` shows pending draft versions (ADR-017).
    pub version: ItemVersion,
}

/// A decoded request.
#[derive(Debug, Clone, PartialEq)]
pub enum Call {
    List {
        collection: String,
        args: ListArgs,
    },
    Get {
        collection: String,
        id: Uuid,
        fields: Option<Vec<String>>,
        version: ItemVersion,
    },
    Create {
        collection: String,
        items: Vec<Record>,
    },
    Update {
        collection: String,
        id: Uuid,
        patch: Record,
        /// Saving a draft version only if the item's pending version is
        /// still this (`0`: none) (ADR-017).
        expected_draft_version: Option<i64>,
    },
    Delete {
        collection: String,
        id: Uuid,
    },
    BulkUpdate {
        collection: String,
        /// `None`: an empty key list, which only checks the permission.
        target: Option<Target>,
        patch: Record,
    },
    BulkDelete {
        collection: String,
        target: Option<Target>,
    },
    /// Publish, unpublish or schedule one item (ADR-013).
    Workflow {
        collection: String,
        id: Uuid,
        op: WorkflowOp,
    },
    /// What is pending on an item (ADR-017).
    Draft {
        collection: String,
        id: Uuid,
    },
    /// Drop the pending version of an item (ADR-017).
    Discard {
        collection: String,
        id: Uuid,
        expected_draft_version: Option<i64>,
    },
}

impl Call {
    pub fn collection(&self) -> &str {
        match self {
            Call::List { collection, .. }
            | Call::Get { collection, .. }
            | Call::Create { collection, .. }
            | Call::Update { collection, .. }
            | Call::Delete { collection, .. }
            | Call::BulkUpdate { collection, .. }
            | Call::BulkDelete { collection, .. }
            | Call::Workflow { collection, .. }
            | Call::Draft { collection, .. }
            | Call::Discard { collection, .. } => collection,
        }
    }

    pub fn verb(&self) -> crate::names::Verb {
        use crate::names::Verb;
        match self {
            Call::List { .. } => Verb::List,
            Call::Get { .. } => Verb::Get,
            Call::Create { .. } => Verb::Create,
            Call::Update { .. } => Verb::Update,
            Call::Delete { .. } => Verb::Delete,
            Call::BulkUpdate { .. } => Verb::BulkUpdate,
            Call::BulkDelete { .. } => Verb::BulkDelete,
            Call::Draft { .. } => Verb::Draft,
            Call::Discard { .. } => Verb::Discard,
            Call::Workflow { op, .. } => match op {
                WorkflowOp::Publish { .. } => Verb::Publish,
                WorkflowOp::Unpublish { .. } => Verb::Unpublish,
                WorkflowOp::Schedule { .. } => Verb::Schedule,
            },
        }
    }
}

/// The result of a call.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    /// Rows (list, get, create, update, bulk update) and, for a list that
    /// asked for it, the total number of matching rows.
    Rows {
        rows: Vec<Record>,
        total_count: Option<u64>,
    },
    /// Number of rows removed (delete, bulk delete).
    Deleted(u64),
    /// What is pending on an item (`draft_<collection>`).
    Draft(Record),
}
