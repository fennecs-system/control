//! Unified, host-enforced approval and escalation state machine.
//!
//! Consolidates the lifecycle, optimistic revision fencing, typed resource
//! policy evaluation, expiry, and escalation routing of Control's six gate
//! kinds (`Port`, `Folder`, `Bot`, `KnowledgeProposal`, `Grant`,
//! `DesignQuestion`). All inputs (time, lineage, authority, policy, validated
//! resources) are caller-supplied; transitions are pure, deterministic,
//! fail-closed, and perform no I/O.

use std::{collections::BTreeMap, fmt};

/// Revision assigned when a gate is first opened.
pub const INITIAL_REVISION: u64 = 1;

/// Audit rule identifier recorded when a gate transitions to [`GateStatus::Expired`].
pub const EXPIRY_RULE_ID: &str = "expiry";

/// Stable identifier for a gate within a [`GateRegistry`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
pub struct GateId(pub String);

impl GateId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for GateId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<String> for GateId {
    fn from(id: String) -> Self {
        Self(id)
    }
}

impl From<&str> for GateId {
    fn from(id: &str) -> Self {
        Self(id.to_owned())
    }
}

impl fmt::Display for GateId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The six approval and decision gate kinds consolidated by this state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum GateKind {
    Port,
    Folder,
    Bot,
    KnowledgeProposal,
    Grant,
    DesignQuestion,
}

impl GateKind {
    /// All six supported gate kinds in canonical order.
    pub const ALL: [Self; 6] = [
        Self::Port,
        Self::Folder,
        Self::Bot,
        Self::KnowledgeProposal,
        Self::Grant,
        Self::DesignQuestion,
    ];

    /// Whether a gate of this kind may be delegated to a team lead (E1).
    /// Access, resource, bot, and knowledge gates remain operator-only.
    #[inline]
    pub const fn allows_lead_escalation(self) -> bool {
        matches!(self, Self::DesignQuestion)
    }

    /// Whether a gate of this kind represents privileged access (`Grant` or
    /// `Folder`) that requires explicit opt-in and typed resource scoping
    /// before policy auto-approval can apply.
    #[inline]
    pub const fn is_privileged_access(self) -> bool {
        matches!(self, Self::Grant | Self::Folder)
    }
}

impl fmt::Display for GateKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Port => "port",
            Self::Folder => "folder",
            Self::Bot => "bot",
            Self::KnowledgeProposal => "knowledge_proposal",
            Self::Grant => "grant",
            Self::DesignQuestion => "design_question",
        };
        f.write_str(name)
    }
}

/// Host-validated, typed resource payload carried by a [`Gate`].
///
/// Policy rules evaluate strictly against this typed structure — never against
/// human-facing [`Gate::summary`] prose.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum GateResource {
    Port {
        host: String,
        port: u16,
    },
    Folder {
        canonical_path: String,
    },
    Bot {
        role: String,
    },
    KnowledgeProposal {
        folder: String,
    },
    Grant {
        capability: String,
        target: String,
    },
    /// Operator-only vault unlock request; never auto-approvable by any policy rule.
    VaultUnlock {
        tier: String,
        secret: Option<String>,
    },
    DesignQuestion {
        topic: String,
    },
}

impl GateResource {
    /// Returns the [`GateKind`] corresponding to this typed resource.
    #[inline]
    pub const fn kind(&self) -> GateKind {
        match self {
            Self::Port { .. } => GateKind::Port,
            Self::Folder { .. } => GateKind::Folder,
            Self::Bot { .. } => GateKind::Bot,
            Self::KnowledgeProposal { .. } => GateKind::KnowledgeProposal,
            Self::Grant { .. } | Self::VaultUnlock { .. } => GateKind::Grant,
            Self::DesignQuestion { .. } => GateKind::DesignQuestion,
        }
    }

    /// Whether any declarative auto-approval rule may ever match this resource.
    /// Vault unlock prompts always require explicit human operator action.
    #[inline]
    pub const fn allows_auto_approval(&self) -> bool {
        !matches!(self, Self::VaultUnlock { .. })
    }
}

/// Strict component-wise check for a normalized, non-root absolute POSIX path
/// with no traversal (`.` / `..`), empty segments, trailing slash, backslash, or
/// NUL byte.
fn is_strict_canonical_abs_path(path: &str) -> bool {
    if !path.starts_with('/') || path.len() <= 1 || path.ends_with('/') {
        return false;
    }
    if path.bytes().any(|b| b == 0 || b == b'\\') {
        return false;
    }
    path[1..]
        .split('/')
        .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

/// Returns `true` iff `canonical_path` is strictly equal to or a component-wise
/// descendant of `canonical_root` (never matching sibling prefixes such as
/// `/tmp/sandbox-evil` against `/tmp/sandbox`).
fn is_canonical_path_within(canonical_path: &str, canonical_root: &str) -> bool {
    if !is_strict_canonical_abs_path(canonical_path) || !is_strict_canonical_abs_path(canonical_root) {
        return false;
    }
    canonical_path == canonical_root
        || canonical_path
            .strip_prefix(canonical_root)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Strict component-wise check for a relative logical folder path (e.g.,
/// `"docs/architecture"`) with no leading/trailing slash, traversal segments,
/// backslashes, or NUL bytes.
fn is_valid_logical_folder(folder: &str) -> bool {
    if folder.is_empty() || folder.starts_with('/') || folder.ends_with('/') {
        return false;
    }
    if folder.bytes().any(|b| b == 0 || b == b'\\') {
        return false;
    }
    folder
        .split('/')
        .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

/// Returns `true` iff logical `folder` is equal to or nested within `root`.
fn is_logical_folder_within(folder: &str, root: &str) -> bool {
    if !is_valid_logical_folder(folder) || !is_valid_logical_folder(root) {
        return false;
    }
    folder == root || folder.strip_prefix(root).is_some_and(|rest| rest.starts_with('/'))
}

/// Typed, host-validated matcher evaluated against [`Gate::resource`].
/// Never inspects human-facing [`Gate::summary`] prose.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ResourceMatcher {
    /// Matches [`GateResource::Port`] when host equals non-empty `host` and
    /// `port` is within the inclusive non-zero range `[min_port, max_port]`.
    Port { host: String, min_port: u16, max_port: u16 },
    /// Matches [`GateResource::Folder`] when `canonical_path` is strictly equal
    /// to or a component-wise descendant of `canonical_root`.
    FolderUnder { canonical_root: String },
    /// Matches [`GateResource::Bot`] with exact non-empty `role`.
    BotRole { role: String },
    /// Matches [`GateResource::KnowledgeProposal`] whose logical `folder` is
    /// equal to or nested within `folder_root`.
    KnowledgeFolder { folder_root: String },
    /// Matches [`GateResource::Grant`] with exact non-empty `capability` and
    /// exact non-empty `target`.
    GrantExact { capability: String, target: String },
    /// Matches [`GateResource::DesignQuestion`] with exact non-empty `topic`.
    DesignTopic { topic: String },
}

impl ResourceMatcher {
    /// Returns the [`GateKind`] that this matcher applies to.
    #[inline]
    pub const fn kind(&self) -> GateKind {
        match self {
            Self::Port { .. } => GateKind::Port,
            Self::FolderUnder { .. } => GateKind::Folder,
            Self::BotRole { .. } => GateKind::Bot,
            Self::KnowledgeFolder { .. } => GateKind::KnowledgeProposal,
            Self::GrantExact { .. } => GateKind::Grant,
            Self::DesignTopic { .. } => GateKind::DesignQuestion,
        }
    }

    /// Evaluates this matcher strictly against a typed [`GateResource`].
    pub fn matches(&self, resource: &GateResource) -> bool {
        match (self, resource) {
            (
                Self::Port {
                    host,
                    min_port,
                    max_port,
                },
                GateResource::Port {
                    host: req_host,
                    port: req_port,
                },
            ) => {
                !host.is_empty()
                    && *min_port > 0
                    && *min_port <= *max_port
                    && req_host == host
                    && (*min_port..=*max_port).contains(req_port)
            }
            (Self::FolderUnder { canonical_root }, GateResource::Folder { canonical_path }) => {
                is_canonical_path_within(canonical_path, canonical_root)
            }
            (Self::BotRole { role }, GateResource::Bot { role: req_role }) => !role.is_empty() && req_role == role,
            (Self::KnowledgeFolder { folder_root }, GateResource::KnowledgeProposal { folder }) => {
                is_logical_folder_within(folder, folder_root)
            }
            (
                Self::GrantExact { capability, target },
                GateResource::Grant {
                    capability: req_capability,
                    target: req_target,
                },
            ) => !capability.is_empty() && !target.is_empty() && req_capability == capability && req_target == target,
            (Self::DesignTopic { topic }, GateResource::DesignQuestion { topic: req_topic }) => {
                !topic.is_empty() && req_topic == topic
            }
            _ => false,
        }
    }
}

/// Host-verified actor attempting or recording a gate transition.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum GateActor {
    Worker { chat_id: String },
    Lead { chat_id: String },
    Operator,
    Policy { rule_id: String },
}

impl fmt::Display for GateActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Worker { chat_id } => write!(f, "worker:{chat_id}"),
            Self::Lead { chat_id } => write!(f, "lead:{chat_id}"),
            Self::Operator => f.write_str("operator"),
            Self::Policy { rule_id } => write!(f, "policy:{rule_id}"),
        }
    }
}

/// Chat lineage captured by the host when a gate is opened.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Lineage {
    pub root_chat_id: String,
    pub requester_chat_id: String,
    pub lead_chat_id: Option<String>,
}

impl Lineage {
    pub fn new(
        root_chat_id: impl Into<String>,
        requester_chat_id: impl Into<String>,
        lead_chat_id: Option<String>,
    ) -> Self {
        Self {
            root_chat_id: root_chat_id.into(),
            requester_chat_id: requester_chat_id.into(),
            lead_chat_id,
        }
    }
}

/// Current lifecycle status of a [`Gate`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum GateStatus {
    Pending,
    EscalatedToLead { lead_chat_id: String },
    EscalatedToOperator,
    Approved,
    Denied,
    Withdrawn,
    Expired,
}

impl GateStatus {
    #[inline]
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Approved | Self::Denied | Self::Withdrawn | Self::Expired)
    }

    #[inline]
    pub fn is_open(&self) -> bool {
        !self.is_terminal()
    }
}

impl fmt::Display for GateStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pending => f.write_str("pending"),
            Self::EscalatedToLead { lead_chat_id } => write!(f, "escalated_to_lead:{lead_chat_id}"),
            Self::EscalatedToOperator => f.write_str("escalated_to_operator"),
            Self::Approved => f.write_str("approved"),
            Self::Denied => f.write_str("denied"),
            Self::Withdrawn => f.write_str("withdrawn"),
            Self::Expired => f.write_str("expired"),
        }
    }
}

/// Terminal decision requested against an open gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DecisionKind {
    Approve,
    Deny,
    Withdraw,
}

/// Immutable audit record appended on every state transition.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TransitionRecord {
    pub revision: u64,
    pub at_unix: u64,
    pub actor: GateActor,
    pub from: GateStatus,
    pub to: GateStatus,
    pub note: Option<String>,
}

/// Errors returned when a gate transition or lookup fails closed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum GateError {
    /// Caller supplied a revision that does not match the gate's current revision.
    /// `expected` is the gate's current revision; `got` is the caller's revision.
    StaleRevision { expected: u64, got: u64 },
    /// Gate is already in a terminal state and cannot transition further.
    AlreadyTerminal(GateStatus),
    /// Actor lacks authority for the requested action on this gate kind/lineage.
    Unauthorized { actor: GateActor, kind: GateKind },
    /// Escalation violates kind, status, or lineage constraints.
    InvalidEscalation(String),
    /// Gate identifier was not found in the registry.
    NotFound,
    /// Gate has reached or passed `expires_at_unix`.
    Expired,
}

impl fmt::Display for GateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StaleRevision { expected, got } => {
                write!(f, "stale gate revision: expected {expected}, got {got}")
            }
            Self::AlreadyTerminal(status) => write!(f, "gate is already terminal ({status})"),
            Self::Unauthorized { actor, kind } => {
                write!(f, "actor {actor} is not authorized for {kind} gate transition")
            }
            Self::InvalidEscalation(reason) => write!(f, "invalid gate escalation: {reason}"),
            Self::NotFound => f.write_str("gate not found"),
            Self::Expired => f.write_str("gate has expired"),
        }
    }
}

impl std::error::Error for GateError {}

/// One declarative, strictly scoped auto-approval rule evaluated by the host.
///
/// Rules match strictly against typed [`GateResource`] values and lineage
/// identity — never against free-form [`Gate::summary`] prose. Privileged
/// access gates (`GateKind::Grant` and `GateKind::Folder`) never match unless
/// `allow_privileged` is explicitly `true` AND at least one typed
/// [`ResourceMatcher`] is configured and matches.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AutoApprovalRule {
    pub rule_id: String,
    pub kind: GateKind,
    /// Optional lineage root scope: when `Some`, `gate.lineage.root_chat_id` must match.
    pub root_chat_id: Option<String>,
    /// Optional requester allowlist: when non-empty, `gate.lineage.requester_chat_id` must match.
    pub allowed_requesters: Vec<String>,
    /// Typed resource matchers evaluated against `gate.resource`.
    /// When non-empty, at least one matcher must match. Mandatory for
    /// privileged kinds (`Grant` and `Folder`).
    pub resource_matchers: Vec<ResourceMatcher>,
    /// Explicit opt-in required before this rule may match `GateKind::Grant` or `GateKind::Folder`.
    pub allow_privileged: bool,
    /// Optional audit note attached to the policy transition record.
    pub note: Option<String>,
}

impl AutoApprovalRule {
    pub fn new(rule_id: impl Into<String>, kind: GateKind) -> Self {
        Self {
            rule_id: rule_id.into(),
            kind,
            root_chat_id: None,
            allowed_requesters: Vec::new(),
            resource_matchers: Vec::new(),
            allow_privileged: false,
            note: None,
        }
    }

    pub fn with_root_chat_id(mut self, root_chat_id: impl Into<String>) -> Self {
        self.root_chat_id = Some(root_chat_id.into());
        self
    }

    pub fn with_allowed_requesters(mut self, requesters: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.allowed_requesters = requesters.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_resource_matchers(mut self, matchers: impl IntoIterator<Item = ResourceMatcher>) -> Self {
        self.resource_matchers = matchers.into_iter().collect();
        self
    }

    pub fn allow_privileged(mut self) -> Self {
        self.allow_privileged = true;
        self
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }

    /// Returns `true` iff this rule deterministically matches `gate`.
    pub fn matches(&self, gate: &Gate) -> bool {
        if !gate.resource.allows_auto_approval()
            || self.rule_id.trim().is_empty()
            || self.kind != gate.kind
            || gate.kind != gate.resource.kind()
        {
            return false;
        }
        if gate.kind.is_privileged_access() && (!self.allow_privileged || self.resource_matchers.is_empty()) {
            return false;
        }
        if let Some(expected_root) = self.root_chat_id.as_deref()
            && (expected_root.is_empty() || gate.lineage.root_chat_id != expected_root)
        {
            return false;
        }
        if !self.allowed_requesters.is_empty()
            && !self
                .allowed_requesters
                .iter()
                .any(|allowed| !allowed.is_empty() && gate.lineage.requester_chat_id == *allowed)
        {
            return false;
        }
        if !self.resource_matchers.is_empty()
            && !self
                .resource_matchers
                .iter()
                .any(|matcher| matcher.kind() == self.kind && matcher.matches(&gate.resource))
        {
            return false;
        }
        true
    }
}

/// Ordered collection of declarative host-enforced auto-approval rules.
/// An empty policy auto-approves nothing (fail-closed default).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AutoApprovalPolicy {
    pub rules: Vec<AutoApprovalRule>,
}

impl AutoApprovalPolicy {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_rule(mut self, rule: AutoApprovalRule) -> Self {
        self.rules.push(rule);
        self
    }

    /// Returns the first matching rule in deterministic order for a `Pending` gate.
    pub fn evaluate(&self, gate: &Gate) -> Option<&AutoApprovalRule> {
        if gate.status != GateStatus::Pending {
            return None;
        }
        self.rules.iter().find(|rule| rule.matches(gate))
    }
}

/// Unified approval/escalation gate with monotonic revision, typed resource,
/// and audit trail.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Gate {
    pub id: GateId,
    pub kind: GateKind,
    pub resource: GateResource,
    pub revision: u64,
    pub lineage: Lineage,
    pub status: GateStatus,
    /// Human-readable display prose only. Never consulted by policy rules.
    pub summary: String,
    pub created_at_unix: u64,
    pub expires_at_unix: Option<u64>,
    pub history: Vec<TransitionRecord>,
}

impl Gate {
    /// Opens a new gate in [`GateStatus::Pending`] at [`INITIAL_REVISION`] (`1`),
    /// deriving `kind` directly from the typed [`GateResource`].
    pub fn open(
        id: impl Into<GateId>,
        resource: GateResource,
        lineage: Lineage,
        summary: impl Into<String>,
        created_at_unix: u64,
        expires_at_unix: Option<u64>,
    ) -> Self {
        let kind = resource.kind();
        Self {
            id: id.into(),
            kind,
            resource,
            revision: INITIAL_REVISION,
            lineage,
            status: GateStatus::Pending,
            summary: summary.into(),
            created_at_unix,
            expires_at_unix,
            history: Vec::new(),
        }
    }

    #[inline]
    pub fn is_terminal(&self) -> bool {
        self.status.is_terminal()
    }

    #[inline]
    pub fn is_open(&self) -> bool {
        self.status.is_open()
    }

    #[inline]
    pub fn is_expired(&self, now_unix: u64) -> bool {
        self.expires_at_unix.is_some_and(|exp| now_unix >= exp)
    }

    fn check_mutable(&self, expected_revision: u64, now_unix: u64) -> Result<(), GateError> {
        if expected_revision != self.revision {
            return Err(GateError::StaleRevision {
                expected: self.revision,
                got: expected_revision,
            });
        }
        if self.status.is_terminal() {
            return Err(GateError::AlreadyTerminal(self.status.clone()));
        }
        if self.is_expired(now_unix) {
            return Err(GateError::Expired);
        }
        Ok(())
    }

    fn record_transition(&mut self, at_unix: u64, actor: GateActor, to: GateStatus, note: Option<String>) {
        let from = std::mem::replace(&mut self.status, to.clone());
        self.revision = self.revision.saturating_add(1);
        self.history.push(TransitionRecord {
            revision: self.revision,
            at_unix,
            actor,
            from,
            to,
            note,
        });
    }

    /// Evaluates `policy` deterministically against a `Pending`, non-expired gate.
    /// Returns `Ok(Some(rule_id))` when a rule matched and approved the gate, or
    /// `Ok(None)` when no rule matched (or the gate was already escalated).
    pub fn apply_policy(&mut self, policy: &AutoApprovalPolicy, now_unix: u64) -> Result<Option<String>, GateError> {
        if self.status.is_terminal() {
            return Err(GateError::AlreadyTerminal(self.status.clone()));
        }
        if self.is_expired(now_unix) {
            return Err(GateError::Expired);
        }
        let Some(rule) = policy.evaluate(self) else {
            return Ok(None);
        };
        let rule_id = rule.rule_id.clone();
        let note = rule.note.clone();
        self.record_transition(
            now_unix,
            GateActor::Policy {
                rule_id: rule_id.clone(),
            },
            GateStatus::Approved,
            note,
        );
        Ok(Some(rule_id))
    }

    /// Escalates a `Pending` [`GateKind::DesignQuestion`] gate to the requester's
    /// configured lead. Access, port, folder, bot, and knowledge gates are
    /// operator-only and always rejected.
    pub fn escalate_to_lead(
        &mut self,
        expected_revision: u64,
        now_unix: u64,
        note: Option<String>,
    ) -> Result<(), GateError> {
        self.check_mutable(expected_revision, now_unix)?;
        if !self.kind.allows_lead_escalation() || !self.resource.kind().allows_lead_escalation() {
            return Err(GateError::InvalidEscalation(format!(
                "{} gates are operator-only and cannot be escalated to a lead",
                self.kind
            )));
        }
        if self.status != GateStatus::Pending {
            return Err(GateError::InvalidEscalation(format!(
                "cannot escalate to lead from status {}",
                self.status
            )));
        }
        let Some(lead_chat_id) = self.lineage.lead_chat_id.as_deref().filter(|id| !id.is_empty()) else {
            return Err(GateError::InvalidEscalation("lineage has no lead_chat_id".to_owned()));
        };
        if lead_chat_id == self.lineage.requester_chat_id {
            return Err(GateError::InvalidEscalation(
                "requester cannot escalate a gate to itself as lead".to_owned(),
            ));
        }
        let actor = GateActor::Worker {
            chat_id: self.lineage.requester_chat_id.clone(),
        };
        let to = GateStatus::EscalatedToLead {
            lead_chat_id: lead_chat_id.to_owned(),
        };
        self.record_transition(now_unix, actor, to, note);
        Ok(())
    }

    /// Escalates an open gate (`Pending` or `EscalatedToLead`) to the operator.
    /// Authorized for the requester worker, the assigned lineage lead (for
    /// `DesignQuestion` gates), or the operator.
    pub fn escalate_to_operator(
        &mut self,
        expected_revision: u64,
        actor: GateActor,
        now_unix: u64,
        note: Option<String>,
    ) -> Result<(), GateError> {
        self.check_mutable(expected_revision, now_unix)?;
        if self.status == GateStatus::EscalatedToOperator {
            return Err(GateError::InvalidEscalation(
                "gate is already escalated to operator".to_owned(),
            ));
        }
        let authorized = match &actor {
            GateActor::Worker { chat_id } => *chat_id == self.lineage.requester_chat_id,
            GateActor::Lead { chat_id } => {
                self.kind.allows_lead_escalation()
                    && self.resource.kind().allows_lead_escalation()
                    && *chat_id != self.lineage.requester_chat_id
                    && self.lineage.lead_chat_id.as_deref() == Some(chat_id.as_str())
                    && match &self.status {
                        GateStatus::EscalatedToLead { lead_chat_id } => lead_chat_id == chat_id,
                        GateStatus::Pending => true,
                        _ => false,
                    }
            }
            GateActor::Operator => true,
            GateActor::Policy { .. } => false,
        };
        if !authorized {
            return Err(GateError::Unauthorized { actor, kind: self.kind });
        }
        self.record_transition(now_unix, actor, GateStatus::EscalatedToOperator, note);
        Ok(())
    }

    /// Applies a terminal decision (`Approve`, `Deny`, `Withdraw`) after
    /// enforcing revision, non-terminal, non-expired, and strict actor authority
    /// invariants.
    pub fn decide(
        &mut self,
        expected_revision: u64,
        actor: GateActor,
        decision: DecisionKind,
        now_unix: u64,
        note: Option<String>,
    ) -> Result<(), GateError> {
        self.check_mutable(expected_revision, now_unix)?;
        let authorized = match (&actor, decision) {
            (GateActor::Worker { chat_id }, DecisionKind::Withdraw) => *chat_id == self.lineage.requester_chat_id,
            (GateActor::Worker { .. }, DecisionKind::Approve | DecisionKind::Deny) => false,
            (GateActor::Lead { chat_id }, DecisionKind::Approve | DecisionKind::Deny) => {
                self.kind.allows_lead_escalation()
                    && self.resource.kind().allows_lead_escalation()
                    && *chat_id != self.lineage.requester_chat_id
                    && self.lineage.lead_chat_id.as_deref() == Some(chat_id.as_str())
                    && matches!(
                        &self.status,
                        GateStatus::EscalatedToLead { lead_chat_id } if lead_chat_id == chat_id
                    )
            }
            (GateActor::Lead { .. }, DecisionKind::Withdraw) => false,
            (GateActor::Operator, DecisionKind::Approve | DecisionKind::Deny | DecisionKind::Withdraw) => true,
            (GateActor::Policy { .. }, _) => false,
        };
        if !authorized {
            return Err(GateError::Unauthorized { actor, kind: self.kind });
        }
        let to = match decision {
            DecisionKind::Approve => GateStatus::Approved,
            DecisionKind::Deny => GateStatus::Denied,
            DecisionKind::Withdraw => GateStatus::Withdrawn,
        };
        self.record_transition(now_unix, actor, to, note);
        Ok(())
    }

    /// Transitions a non-terminal gate to [`GateStatus::Expired`] once
    /// `now_unix >= expires_at_unix`. Returns `true` iff a transition occurred.
    pub fn expire_if_due(&mut self, now_unix: u64) -> bool {
        if self.status.is_terminal() || !self.is_expired(now_unix) {
            return false;
        }
        self.record_transition(
            now_unix,
            GateActor::Policy {
                rule_id: EXPIRY_RULE_ID.to_owned(),
            },
            GateStatus::Expired,
            None,
        );
        true
    }
}

/// Pure in-memory collection of [`Gate`]s indexed by [`GateId`] with
/// deterministic ordering and query views.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct GateRegistry {
    gates: BTreeMap<GateId, Gate>,
}

impl GateRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, gate: Gate) -> Option<Gate> {
        self.gates.insert(gate.id.clone(), gate)
    }

    pub fn get(&self, id: &GateId) -> Option<&Gate> {
        self.gates.get(id)
    }

    pub fn get_mut(&mut self, id: &GateId) -> Option<&mut Gate> {
        self.gates.get_mut(id)
    }

    pub fn remove(&mut self, id: &GateId) -> Option<Gate> {
        self.gates.remove(id)
    }

    pub fn len(&self) -> usize {
        self.gates.len()
    }

    pub fn is_empty(&self) -> bool {
        self.gates.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Gate> {
        self.gates.values()
    }

    pub fn apply_policy(
        &mut self,
        id: &GateId,
        policy: &AutoApprovalPolicy,
        now_unix: u64,
    ) -> Result<Option<String>, GateError> {
        self.gates
            .get_mut(id)
            .ok_or(GateError::NotFound)?
            .apply_policy(policy, now_unix)
    }

    pub fn escalate_to_lead(
        &mut self,
        id: &GateId,
        expected_revision: u64,
        now_unix: u64,
        note: Option<String>,
    ) -> Result<(), GateError> {
        self.gates
            .get_mut(id)
            .ok_or(GateError::NotFound)?
            .escalate_to_lead(expected_revision, now_unix, note)
    }

    pub fn escalate_to_operator(
        &mut self,
        id: &GateId,
        expected_revision: u64,
        actor: GateActor,
        now_unix: u64,
        note: Option<String>,
    ) -> Result<(), GateError> {
        self.gates.get_mut(id).ok_or(GateError::NotFound)?.escalate_to_operator(
            expected_revision,
            actor,
            now_unix,
            note,
        )
    }

    pub fn decide(
        &mut self,
        id: &GateId,
        expected_revision: u64,
        actor: GateActor,
        decision: DecisionKind,
        now_unix: u64,
        note: Option<String>,
    ) -> Result<(), GateError> {
        self.gates
            .get_mut(id)
            .ok_or(GateError::NotFound)?
            .decide(expected_revision, actor, decision, now_unix, note)
    }

    fn collect_sorted(&self, mut predicate: impl FnMut(&Gate) -> bool) -> Vec<&Gate> {
        let mut matches: Vec<&Gate> = self.gates.values().filter(|gate| predicate(gate)).collect();
        matches.sort_by(|a, b| a.created_at_unix.cmp(&b.created_at_unix).then_with(|| a.id.cmp(&b.id)));
        matches
    }

    /// All non-terminal gates in deterministic `(created_at_unix, id)` order.
    pub fn pending(&self) -> Vec<&Gate> {
        self.collect_sorted(Gate::is_open)
    }

    /// All open `DesignQuestion` gates currently escalated to `chat_id` as a valid lead.
    pub fn pending_for_lead(&self, chat_id: &str) -> Vec<&Gate> {
        self.collect_sorted(|gate| {
            gate.kind.allows_lead_escalation()
                && gate.resource.kind().allows_lead_escalation()
                && gate.lineage.requester_chat_id != chat_id
                && gate.lineage.lead_chat_id.as_deref() == Some(chat_id)
                && matches!(
                    &gate.status,
                    GateStatus::EscalatedToLead { lead_chat_id } if lead_chat_id == chat_id
                )
        })
    }

    /// All open gates awaiting operator action (`Pending` or `EscalatedToOperator`).
    pub fn pending_for_operator(&self) -> Vec<&Gate> {
        self.collect_sorted(|gate| matches!(gate.status, GateStatus::Pending | GateStatus::EscalatedToOperator))
    }

    /// All open gates matching `kind` in deterministic `(created_at_unix, id)` order.
    pub fn pending_by_kind(&self, kind: GateKind) -> Vec<&Gate> {
        self.collect_sorted(|gate| gate.is_open() && gate.kind == kind)
    }

    /// Expires all due non-terminal gates at `now_unix` and returns their IDs in
    /// deterministic [`GateId`] order.
    pub fn sweep_expired(&mut self, now_unix: u64) -> Vec<GateId> {
        let mut expired = Vec::new();
        for (id, gate) in &mut self.gates {
            if gate.expire_if_due(now_unix) {
                expired.push(id.clone());
            }
        }
        expired
    }
}

#[cfg(test)]
mod tests;
