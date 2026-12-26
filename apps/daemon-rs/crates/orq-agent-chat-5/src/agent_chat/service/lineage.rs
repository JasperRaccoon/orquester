//! Port of apps/daemon/src/agent-chat/service.ts
//!
//! The lineage stamps: delegation depth, agent-made children, inherited workflow ownership.
use indexmap::IndexSet;
use orq_api_5::api_pkg::{SessionOwner, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ThreadLineage, ThreadLineageRelation};

/// How many agent-made links lie above and including the tab whose `lineage` this is (spec 2026-10-14 §5 "Delegation"; unified MCP design
/// 2026-10-15 §5.6, §13 c, [`counts_toward_delegation_depth`]): its recorded `delegation_depth`, else (a record from before the field) counted up
/// through the open tabs (`tabs`) its lineage names.
pub fn lineage_delegation_depth(lineage: Option<&ThreadLineage>, tabs: &dyn Fn(&str) -> Option<SessionSummary>) -> i64 {
    let mut depth = 0;
    let mut current = lineage.cloned();
    let mut seen = IndexSet::new();
    while let Some(lineage) = current {
        if let Some(recorded) = lineage.delegation_depth {
            return depth + recorded;
        }
        if counts_toward_delegation_depth(lineage.relation, lineage.agent_created) {
            depth += 1;
        }
        if !seen.insert(lineage.parent_thread_id.clone()) {
            break;
        }
        current = tabs(&lineage.parent_thread_id).and_then(|tab| tab.lineage);
    }
    depth
}

/// Whether a chat created from the tab with this `owner` and `lineage` (its delegate, opened chat or fork) inherits workflow ownership (unified MCP
/// design 2026-10-15 §5.4): the creator or an ancestor over the open tabs is owned by a workflow, or carries the inherited marker
/// (`ThreadLineage::workflow_owned`). Only proven ownership is stamped: the marker is permanent; a walk that meets a closed ancestor stops here, and
/// the gate's own walk (fail-closed behind agent-made links) still applies.
pub fn lineage_inherits_workflow_ownership(
    owner: Option<&SessionOwner>,
    lineage: Option<&ThreadLineage>,
    tabs: &dyn Fn(&str) -> Option<SessionSummary>,
) -> bool {
    let mut current = (owner.cloned(), lineage.cloned());
    let mut seen = IndexSet::new();
    loop {
        let (owner, lineage) = current;
        if matches!(owner, Some(SessionOwner::Workflow(_))) || lineage.as_ref().is_some_and(|lineage| lineage.workflow_owned) {
            return true;
        }
        let Some(lineage) = lineage else { return false };
        if !seen.insert(lineage.parent_thread_id.clone()) {
            return false;
        }
        let Some(parent) = tabs(&lineage.parent_thread_id) else { return false };
        current = (parent.owner, parent.lineage);
    }
}

/// The link [`created_child_lineage`] records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CreatedChildLink {
    /// `Delegate` or `Opened`; a fork's lineage is the host's.
    pub relation: ThreadLineageRelation,
    pub agent_created: bool,
}

/// The lineage the daemon records for a `delegate` or `opened` child of `parent` (spec 2026-10-14 §6; unified MCP design 2026-10-15 §4.1, §5.4,
/// §5.6, §13 c): its depth (recorded even at 0, so no later read walks the chain for this link), `agent_created` when a chat tool made it (the
/// route's principal gate already removed a forged one), and the inherited workflow-ownership marker.
pub fn created_child_lineage(
    parent: &SessionSummary,
    link: CreatedChildLink,
    tabs: &dyn Fn(&str) -> Option<SessionSummary>,
    created_at: &str,
) -> ThreadLineage {
    let own = i64::from(counts_toward_delegation_depth(link.relation, link.agent_created));
    ThreadLineage {
        delegation_depth: Some(lineage_delegation_depth(parent.lineage.as_ref(), tabs) + own),
        agent_created: link.agent_created,
        workflow_owned: lineage_inherits_workflow_ownership(parent.owner.as_ref(), parent.lineage.as_ref(), tabs),
        ..ThreadLineage::new(&parent.id, link.relation, created_at)
    }
}

/// `lineage` with the daemon's own stamps: the delegation depth, unless it is 0 (a fork's lineage without one reads as its parent's), `agent_created`
/// when a chat tool made the child (unified MCP design 2026-10-15 §13 c), and workflow ownership from the forked chat's tab (§5.4). Never the host's
/// answer, which does not know.
pub(super) fn with_lineage_stamps(lineage: ThreadLineage, depth: i64, agent_created: bool, workflow_owned: bool) -> ThreadLineage {
    ThreadLineage { delegation_depth: (depth > 0).then_some(depth), agent_created, workflow_owned, ..lineage }
}

/// Whether a lineage link counts toward `delegation_depth` (unified MCP design 2026-10-15 §5.6, §13 c; D-15): a chat tool's `opened` child
/// (`agent_created`) and every `delegate`: only the delegation tools make delegates, and a delegate from a build before `agent_created` carries no
/// flag, so counting every one keeps that older chain's cap. A fork never counts, nor does an `opened` chat the user or an external client made.
pub fn counts_toward_delegation_depth(relation: ThreadLineageRelation, agent_created: bool) -> bool {
    relation == ThreadLineageRelation::Delegate || (relation == ThreadLineageRelation::Opened && agent_created)
}
