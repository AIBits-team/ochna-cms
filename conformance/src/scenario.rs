//! The protocol-neutral scenario format.
//!
//! A [`Scenario`] is plain Rust data: a [`Fixture`] (collections, roles with
//! permissions, users, API tokens, seed rows) and a list of [`Step`]s. A step
//! is either a *logical operation* ([`Op`], the type of the GraphQL parity
//! helper, which says "list `article` where ..." without naming a protocol) run
//! as one principal, or an administrator call that changes the world (a schema
//! change, new permissions). The runner plays the same steps through REST,
//! GraphQL, SOAP 1.1 and SOAP 1.2, each on its own fresh database, and
//! compares the normalised outcomes.
//!
//! Row references. Seed rows get deterministic ids, and any string `"$row:<key>"`
//! in an operation is replaced by the id of the seed row with that key;
//! `"$user:<name>"` is the id of the fixture user. Results are normalised back
//! to the same labels, so ids never make two protocols look different.

use serde_json::Value as Json;

pub use ochna_graphql::parity::{BulkTarget, ListOp, LogicalOp as Op};
pub use ochna_query::WorkflowOp;

/// The four ways of reaching the node. SOAP 1.1 and 1.2 share an adapter but
/// not their wire format, so both are run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Proto {
    Rest,
    GraphQl,
    Soap11,
    Soap12,
}

impl Proto {
    pub const ALL: [Proto; 4] = [Proto::Rest, Proto::GraphQl, Proto::Soap11, Proto::Soap12];
    /// Everything but the reference protocol.
    pub const OTHERS: [Proto; 3] = [Proto::GraphQl, Proto::Soap11, Proto::Soap12];
    pub const SOAP: [Proto; 2] = [Proto::Soap11, Proto::Soap12];

    pub fn label(self) -> &'static str {
        match self {
            Proto::Rest => "REST",
            Proto::GraphQl => "GraphQL",
            Proto::Soap11 => "SOAP 1.1",
            Proto::Soap12 => "SOAP 1.2",
        }
    }
}

// ----------------------------------------------------------------- fixture

/// A collection created through `POST /schema/collections`.
#[derive(Debug, Clone)]
pub struct CollectionSpec {
    pub name: &'static str,
    /// The `fields` array of the request.
    pub fields: Json,
    /// Created with `"workflow": "draft_publish"` (ADR-013).
    pub workflow: bool,
}

/// A role and its permissions (`PUT /roles/{id}/permissions`). The name
/// `public` configures the Public role instead of creating one.
#[derive(Debug, Clone)]
pub struct RoleSpec {
    pub name: &'static str,
    pub permissions: Json,
}

/// A user, logged in through `/auth/login` (a JWT principal).
#[derive(Debug, Clone)]
pub struct UserSpec {
    pub name: &'static str,
    /// A role of the fixture; `None` is a user without a role.
    pub role: Option<&'static str>,
}

/// An API token (`ochna_pat_...`) of a fixture user, a principal of its own.
#[derive(Debug, Clone)]
pub struct TokenSpec {
    pub name: &'static str,
    pub user: &'static str,
}

/// A row present before the first step. Inserted directly into the table with
/// a deterministic id (`"$row:<key>"`), so that ties in a sort break the same
/// way in every run.
#[derive(Debug, Clone)]
pub struct SeedRow {
    pub key: &'static str,
    pub collection: &'static str,
    /// Column values; `"$user:<name>"` strings are replaced by the user's id.
    pub data: Json,
}

/// The state a scenario starts from.
#[derive(Debug, Clone, Default)]
pub struct Fixture {
    pub collections: Vec<CollectionSpec>,
    pub roles: Vec<RoleSpec>,
    pub users: Vec<UserSpec>,
    pub tokens: Vec<TokenSpec>,
    pub seed: Vec<SeedRow>,
    /// Every collection of the fixture is created with `"mode": "flex"` (the
    /// node gets a flex database next to the main one, ADR-008).
    pub flex: bool,
}

impl Fixture {
    pub fn new() -> Fixture {
        Fixture::default()
    }

    pub fn collection(mut self, name: &'static str, fields: Json) -> Self {
        self.collections.push(CollectionSpec {
            name,
            fields,
            workflow: false,
        });
        self
    }

    /// A collection with the draft/publish content workflow (ADR-013). Seed
    /// rows of it must give `status` (a seed row is inserted raw, without the
    /// column default).
    pub fn workflow_collection(mut self, name: &'static str, fields: Json) -> Self {
        self.collections.push(CollectionSpec {
            name,
            fields,
            workflow: true,
        });
        self
    }

    pub fn role(mut self, name: &'static str, permissions: Json) -> Self {
        self.roles.push(RoleSpec { name, permissions });
        self
    }

    pub fn user(mut self, name: &'static str, role: Option<&'static str>) -> Self {
        self.users.push(UserSpec { name, role });
        self
    }

    pub fn token(mut self, name: &'static str, user: &'static str) -> Self {
        self.tokens.push(TokenSpec { name, user });
        self
    }

    pub fn row(mut self, key: &'static str, collection: &'static str, data: Json) -> Self {
        self.seed.push(SeedRow {
            key,
            collection,
            data,
        });
        self
    }
}

// ------------------------------------------------------------------- steps

/// What the reference protocol (REST) must answer. The other protocols are
/// compared with REST, so this pins the scenario to the intended behaviour:
/// all four protocols failing the same wrong way cannot pass.
#[derive(Debug, Clone, PartialEq)]
pub enum Expect {
    /// Anything at all: only the agreement of the protocols is checked. For
    /// matrices where writing every expectation down would hide the point.
    Any,
    /// Success, whatever the data.
    Ok,
    /// Success with `null` (a `get` of a missing or invisible row).
    Null,
    /// Success with this many rows.
    Rows(usize),
    /// Success with this `total_count`.
    Total(u64),
    /// This error code and HTTP status.
    Err(&'static str, u16),
}

/// What a protocol is allowed to do differently, pinned exactly.
#[derive(Debug, Clone, PartialEq)]
pub enum Alt {
    /// It fails with this code and status instead.
    Err(&'static str, u16),
    /// The protocol cannot say this at all (its schema or types forbid it); no
    /// request is sent.
    NotExpressible,
}

/// A documented, by-design difference. The step still runs on that protocol
/// and its outcome must be exactly `alt`: a divergence cannot hide a different
/// bug, and one that stops happening is reported as stale.
#[derive(Debug, Clone)]
pub struct Divergence {
    pub on: Vec<Proto>,
    pub alt: Alt,
    pub reason: &'static str,
}

/// Why GraphQL answers `invalid_request` where REST has a finer code
/// (docs/graphql.md, "Differences from REST").
pub const GQL_VALIDATION: &str = "GraphQL schema validation rejects the document (unknown field, argument or operator, wrong value type) before the permission layer: invalid_request, not REST's unknown_field/invalid_operator/invalid_value (docs/graphql.md)";

/// Why a SOAP client cannot send a malformed filter or id.
pub const SOAP_TYPED_FILTER: &str = "the SOAP filter is XSD-typed (one element per field, typed operator elements), so an operator that does not exist or an operand of the wrong shape cannot be written (docs/soap.md)";

/// A call made as the administrator that changes the world (never compared
/// across protocols, it must simply succeed the same way in each run).
#[derive(Debug, Clone)]
pub struct Admin {
    pub method: &'static str,
    pub path: String,
    pub body: Option<Json>,
}

#[derive(Debug, Clone)]
pub enum Action {
    Op(Op),
    Admin(Admin),
    /// One run of the node's scheduler with a controlled clock: every
    /// scheduled publication or unpublication due at this instant (RFC 3339)
    /// is applied. The wall clock never decides a scenario.
    Tick(&'static str),
}

#[derive(Debug, Clone)]
pub struct Step {
    pub label: &'static str,
    /// `admin`, `anon`, a user name or a token name of the fixture.
    pub who: &'static str,
    pub action: Action,
    pub expect: Expect,
    pub diverge: Vec<Divergence>,
}

impl Step {
    /// A logical operation run as `who`.
    pub fn op(label: &'static str, who: &'static str, op: Op) -> Step {
        Step {
            label,
            who,
            action: Action::Op(op),
            expect: Expect::Ok,
            diverge: Vec::new(),
        }
    }

    /// An administrator call; `expect` is checked against its HTTP status
    /// (`Ok` = 2xx).
    pub fn admin(
        label: &'static str,
        method: &'static str,
        path: impl Into<String>,
        body: Option<Json>,
    ) -> Step {
        Step {
            label,
            who: "admin",
            action: Action::Admin(Admin {
                method,
                path: path.into(),
                body,
            }),
            expect: Expect::Ok,
            diverge: Vec::new(),
        }
    }

    /// Run the scheduler as if the time were `as_of` (RFC 3339).
    pub fn tick(label: &'static str, as_of: &'static str) -> Step {
        Step {
            label,
            who: "admin",
            action: Action::Tick(as_of),
            expect: Expect::Ok,
            diverge: Vec::new(),
        }
    }

    pub fn expect(mut self, e: Expect) -> Step {
        self.expect = e;
        self
    }

    pub fn fails(self, code: &'static str, status: u16) -> Step {
        self.expect(Expect::Err(code, status))
    }

    /// GraphQL validates the document against its schema before the permission
    /// layer: whatever REST answers for an unknown collection, field or a
    /// value of the wrong type, GraphQL answers `invalid_request` (400).
    pub fn gql_validation(self) -> Step {
        self.diverges(
            &[Proto::GraphQl],
            Alt::Err("invalid_request", 400),
            GQL_VALIDATION,
        )
    }

    /// The SOAP request cannot be written: the WSDL/XSD types the verb, the
    /// filter operators and the ids, so a client cannot say it.
    pub fn soap_typed(self, reason: &'static str) -> Step {
        self.diverges(&Proto::SOAP, Alt::NotExpressible, reason)
    }

    pub fn diverges(mut self, on: &[Proto], alt: Alt, reason: &'static str) -> Step {
        self.diverge.push(Divergence {
            on: on.to_vec(),
            alt,
            reason,
        });
        self
    }
}

/// One conformance scenario.
#[derive(Debug, Clone)]
pub struct Scenario {
    /// Stable id, `group.name`.
    pub id: &'static str,
    pub title: &'static str,
    pub fixture: Fixture,
    pub steps: Vec<Step>,
}

impl Scenario {
    pub fn new(id: &'static str, title: &'static str, fixture: Fixture) -> Scenario {
        Scenario {
            id,
            title,
            fixture,
            steps: Vec::new(),
        }
    }

    pub fn step(mut self, s: Step) -> Scenario {
        self.steps.push(s);
        self
    }

    /// The group of the id (`list` for `list.sort`).
    pub fn group(&self) -> &'static str {
        self.id.split('.').next().unwrap_or(self.id)
    }
}

// ---------------------------------------------------------------- builders

/// Every field of the collection, system columns included. Expanded by the
/// runner against the live schema (GraphQL has to name its fields); only use
/// it for principals that may read everything.
pub const ALL: &[&str] = &["*"];

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// `list` of a collection.
pub fn list(collection: &str, fields: &[&str]) -> ListB {
    ListB(ListOp {
        collection: collection.into(),
        fields: strings(fields),
        ..ListOp::default()
    })
}

/// Builder for a list operation.
pub struct ListB(ListOp);

impl ListB {
    pub fn filter(mut self, f: Json) -> Self {
        self.0.filter = Some(f);
        self
    }
    /// Keys as in REST: `"-views"` is descending.
    pub fn sort(mut self, keys: &[&str]) -> Self {
        self.0.sort = keys
            .iter()
            .map(|k| match k.strip_prefix('-') {
                Some(f) => ochna_query::SortSpec::desc(f),
                None => ochna_query::SortSpec::asc(*k),
            })
            .collect();
        self
    }
    pub fn limit(mut self, n: u32) -> Self {
        self.0.limit = Some(n);
        self
    }
    pub fn offset(mut self, n: u64) -> Self {
        self.0.offset = Some(n);
        self
    }
    pub fn count(mut self) -> Self {
        self.0.total_count = true;
        self
    }
    pub fn op(self) -> Op {
        Op::List(self.0)
    }
}

pub fn get(collection: &str, id: &str, fields: &[&str]) -> Op {
    Op::Get {
        collection: collection.into(),
        id: id.into(),
        fields: strings(fields),
    }
}

pub fn create(collection: &str, fields: &[&str], data: Json) -> Op {
    Op::Create {
        collection: collection.into(),
        fields: strings(fields),
        data,
    }
}

pub fn create_many(collection: &str, fields: &[&str], data: Vec<Json>) -> Op {
    Op::CreateMany {
        collection: collection.into(),
        fields: strings(fields),
        data,
    }
}

pub fn update(collection: &str, id: &str, fields: &[&str], data: Json) -> Op {
    Op::Update {
        collection: collection.into(),
        id: id.into(),
        fields: strings(fields),
        data,
    }
}

pub fn update_keys(collection: &str, keys: &[&str], fields: &[&str], data: Json) -> Op {
    Op::UpdateMany {
        collection: collection.into(),
        fields: strings(fields),
        target: BulkTarget::Keys(keys.iter().map(|k| k.to_string()).collect()),
        data,
    }
}

pub fn update_where(collection: &str, filter: Json, fields: &[&str], data: Json) -> Op {
    Op::UpdateMany {
        collection: collection.into(),
        fields: strings(fields),
        target: BulkTarget::Filter(filter),
        data,
    }
}

pub fn delete(collection: &str, id: &str) -> Op {
    Op::Delete {
        collection: collection.into(),
        id: id.into(),
    }
}

pub fn delete_keys(collection: &str, keys: &[&str]) -> Op {
    Op::DeleteMany {
        collection: collection.into(),
        target: BulkTarget::Keys(keys.iter().map(|k| k.to_string()).collect()),
    }
}

pub fn delete_where(collection: &str, filter: Json) -> Op {
    Op::DeleteMany {
        collection: collection.into(),
        target: BulkTarget::Filter(filter),
    }
}

pub fn publish(collection: &str, id: &str, fields: &[&str]) -> Op {
    Op::Workflow {
        collection: collection.into(),
        id: id.into(),
        fields: strings(fields),
        step: WorkflowOp::Publish {
            expected_draft_version: None,
        },
    }
}

/// Publish the item only if its pending draft version is `expected`
/// (`0`: none), ADR-017.
pub fn publish_expect(collection: &str, id: &str, expected: i64, fields: &[&str]) -> Op {
    Op::Workflow {
        collection: collection.into(),
        id: id.into(),
        fields: strings(fields),
        step: WorkflowOp::Publish {
            expected_draft_version: Some(expected),
        },
    }
}

/// The item with its pending draft version applied (ADR-017).
pub fn get_draft(collection: &str, id: &str, fields: &[&str]) -> Op {
    Op::GetDraft {
        collection: collection.into(),
        id: id.into(),
        fields: strings(fields),
    }
}

/// Every item, with pending draft versions applied (ADR-017).
pub fn list_draft(l: ListB) -> Op {
    Op::ListDraft(l.0)
}

/// An update that checks the item's pending draft version.
pub fn update_expect(
    collection: &str,
    id: &str,
    fields: &[&str],
    data: Json,
    expected: Option<i64>,
) -> Op {
    Op::UpdateExpect {
        collection: collection.into(),
        id: id.into(),
        fields: strings(fields),
        data,
        expected_draft_version: expected,
    }
}

/// What is pending on an item.
pub fn draft_info(collection: &str, id: &str) -> Op {
    Op::DraftInfo {
        collection: collection.into(),
        id: id.into(),
    }
}

/// Discard the pending draft version of an item.
pub fn discard_draft(collection: &str, id: &str, expected: Option<i64>, fields: &[&str]) -> Op {
    Op::DiscardDraft {
        collection: collection.into(),
        id: id.into(),
        fields: strings(fields),
        expected_draft_version: expected,
    }
}

/// Unpublish to `draft`, or to `archived` with `archive`.
pub fn unpublish(collection: &str, id: &str, archive: bool, fields: &[&str]) -> Op {
    Op::Workflow {
        collection: collection.into(),
        id: id.into(),
        fields: strings(fields),
        step: WorkflowOp::Unpublish { archive },
    }
}

/// Schedule: `None` leaves a date alone, `Some(None)` clears it.
pub fn schedule(
    collection: &str,
    id: &str,
    publish_at: Option<Option<&str>>,
    unpublish_at: Option<Option<&str>>,
    fields: &[&str],
) -> Op {
    Op::Workflow {
        collection: collection.into(),
        id: id.into(),
        fields: strings(fields),
        step: WorkflowOp::Schedule {
            publish_at: publish_at.map(|d| d.map(String::from)),
            unpublish_at: unpublish_at.map(|d| d.map(String::from)),
        },
    }
}

/// The collection an operation addresses.
pub fn collection_of(op: &Op) -> &str {
    match op {
        Op::List(l) | Op::ListDraft(l) => &l.collection,
        Op::Get { collection, .. }
        | Op::GetDraft { collection, .. }
        | Op::UpdateExpect { collection, .. }
        | Op::DraftInfo { collection, .. }
        | Op::DiscardDraft { collection, .. }
        | Op::Create { collection, .. }
        | Op::CreateMany { collection, .. }
        | Op::Update { collection, .. }
        | Op::UpdateMany { collection, .. }
        | Op::Delete { collection, .. }
        | Op::DeleteMany { collection, .. }
        | Op::Workflow { collection, .. } => collection,
    }
}

/// Does the operation change data?
pub fn is_write(op: &Op) -> bool {
    !matches!(
        op,
        Op::List(_)
            | Op::Get { .. }
            | Op::ListDraft(_)
            | Op::GetDraft { .. }
            | Op::DraftInfo { .. }
    )
}
