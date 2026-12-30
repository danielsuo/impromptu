//! Centralized symmetric cleanup of cross-app `view:*` Store tags, cross-instance
//! `link_bindings` / `follows_selection` references, instance-scoped overlay bindings, and
//! deleted-class edges (`specs/views.md` §6.4).
//!
//! Shared Store nodes are NEVER deleted and their bodies / non-`view:` tags are NEVER mutated.

use super::*;

/// Reserved internal `view:<ns>:*` prefixes that must never collide with a shorthand `view:<slug>`
/// cross-app tag.
const RESERVED_VIEW_TAG_PREFIXES: &[&str] = &[
    TAG_PREFIX_VIEW_CLASS,
    TAG_PREFIX_VIEW_SLUG,
    TAG_PREFIX_VIEW_COLLECTION,
    TAG_PREFIX_VIEW_SURFACE,
    TAG_PREFIX_VIEW_WORKBENCH,
    TAG_PREFIX_VIEW_INSTANCE,
    TAG_PREFIX_VIEW_TARGET,
];

/// Overlay node kinds that carry optional `instance_id` + `view:instance:<id>` tags.
const INSTANCE_SCOPED_OVERLAY_KINDS: &[&str] = &[
    NODE_KIND_VIEW_ANNOTATION,
    NODE_KIND_VIEW_SAVED_FILTER,
    NODE_KIND_VIEW_ROLLUP,
];

/// Exact canonical `view:*` tags representing a `ViewClass` (`view:<slug>`, `view:slug:<slug>`,
/// `view:class:<class_id>`), excluding any shorthand that would collide with reserved internal
/// `view:<ns>:*` prefixes.
pub(super) fn class_owned_view_tags(class_id: &str, slug: &str) -> Vec<String> {
    let mut tags = BTreeSet::new();
    let slug = slug.trim();
    let class_id = class_id.trim();
    if !slug.is_empty() {
        if let Ok(shorthand) = normalize_tag(&format!("{TAG_PREFIX_VIEW}{slug}")) {
            if !RESERVED_VIEW_TAG_PREFIXES
                .iter()
                .any(|p| shorthand.starts_with(p))
            {
                tags.insert(shorthand);
            }
        }
        if let Ok(slug_tag) = normalize_tag(&format!("{TAG_PREFIX_VIEW_SLUG}{slug}")) {
            tags.insert(slug_tag);
        }
    }
    if !class_id.is_empty() {
        if let Ok(class_tag) = normalize_tag(&format!("{TAG_PREFIX_VIEW_CLASS}{class_id}")) {
            tags.insert(class_tag);
        }
    }
    tags.into_iter().collect()
}

/// Exact canonical `view:instance:<instance_id>` tag for a `ViewInstance`.
pub(super) fn instance_owned_view_tag(instance_id: &str) -> Option<String> {
    let iid = instance_id.trim();
    if iid.is_empty() {
        return None;
    }
    normalize_tag(&format!("{TAG_PREFIX_VIEW_INSTANCE}{iid}")).ok()
}

/// Exact canonical `view:<page_slug>` tag (e.g. `view:v_ops`) for a promoted `v_*` page instance.
pub(super) fn page_slug_owned_view_tag(page_slug: &str) -> Option<String> {
    let pslug = page_slug.trim();
    if !crate::validate::is_valid_page_slug(pslug) {
        return None;
    }
    let tag = normalize_tag(&format!("{TAG_PREFIX_VIEW}{pslug}")).ok()?;
    (!RESERVED_VIEW_TAG_PREFIXES.iter().any(|p| tag.starts_with(p))).then_some(tag)
}

/// Returns `true` when `node` carries any registered `packages/views` node kind (managed directly
/// by the view lifecycle rather than treated as an external cross-app tagged node).
pub(super) fn is_internal_views_node(node: &Node) -> bool {
    node.tags
        .iter()
        .any(|t| VIEWS_NODE_KINDS.contains(&t.as_str()))
}

/// Returns `true` when `binding` references any instance ID in `target_ids`.
pub(super) fn binding_refs_any(
    binding: &ParamLinkBinding,
    target_ids: &BTreeSet<String>,
) -> bool {
    binding
        .from_instance
        .as_deref()
        .is_some_and(|id| target_ids.contains(id))
        || binding
            .target_instance
            .as_deref()
            .is_some_and(|id| target_ids.contains(id))
}

#[derive(Debug, Default, Clone)]
pub(super) struct CrossAppEnumeration {
    /// External (non-`VIEWS_NODE_KINDS`) nodes carrying class- or live-instance-owned `view:*` tags.
    pub tag_attachments: Vec<StashedTagAttachment>,
    /// External nodes carrying strictly `view:<slug>` / `view:slug:<slug>` / `view:class:<id>` tags.
    pub class_tag_attachments: Vec<StashedTagAttachment>,
    /// Sibling live `ViewInstance`s (outside `class_id`) whose `link_bindings` reference a live
    /// instance of `class_id`.
    pub sibling_link_bindings: Vec<StashedLinkBinding>,
    /// Cross-instance `follows_selection` edges touching any live instance of `class_id` from a
    /// sibling instance outside `class_id`.
    pub sibling_follow_edges: Vec<StashedFollowEdge>,
    /// Class-owned overlays carrying `instance_id` pointing at a live instance of `class_id`.
    pub overlay_instance_ids: Vec<String>,
    pub summary: CrossAppImpactSummary,
}

#[derive(Debug, Default)]
pub(super) struct InstanceCleanupOutcome {
    pub cleaned_tag_node_ids: Vec<String>,
    pub pruned_link_instance_ids: Vec<String>,
    pub detached_overlay_ids: Vec<String>,
    pub stashed_tags: Vec<StashedTagAttachment>,
    pub stashed_links: Vec<StashedLinkBinding>,
    pub stashed_follows: Vec<StashedFollowEdge>,
    pub stashed_overlay_ids: Vec<String>,
}

fn default_protected_writes_rules() -> &'static ProtectedWritesRules {
    static RULES: std::sync::OnceLock<ProtectedWritesRules> = std::sync::OnceLock::new();
    RULES.get_or_init(host_protected_writes_rules)
}

const STORE_NODE_ID_PREFIX: &str = "store:";

fn is_default_protected_node_id(rules: &ProtectedWritesRules, id: &str) -> bool {
    let clean = id.trim();
    !clean.is_empty()
        && (clean.starts_with(STORE_NODE_ID_PREFIX)
            || is_declarative_policy_node_id(clean)
            || rules
                .protected_node_id_prefixes
                .iter()
                .any(|p| clean.starts_with(p.as_str())))
}

fn is_default_protected_node_tag(rules: &ProtectedWritesRules, tag: &str) -> bool {
    let clean = tag.trim().to_ascii_lowercase();
    !clean.is_empty() && rules.protected_node_tags.contains(&clean)
}

fn is_default_protected_tag(rules: &ProtectedWritesRules, tag: &str) -> bool {
    let clean = tag.trim().to_ascii_lowercase();
    !clean.is_empty()
        && (rules.protected_node_tags.contains(&clean)
            || rules
                .protected_tag_prefixes
                .iter()
                .any(|p| clean.starts_with(p.as_str())))
}

fn is_default_protected_node(
    rules: &ProtectedWritesRules,
    id: Option<&str>,
    tags: &[String],
) -> bool {
    id.is_some_and(|i| is_default_protected_node_id(rules, i))
        || tags.iter().any(|t| is_default_protected_node_tag(rules, t))
}

/// Mirrors `ProtectedWrites::check_state_namespace` 1:1 without depending on `impromptu_store`.
fn allows_state_namespace(id: &str, caller: &str) -> bool {
    let clean = id.trim();
    if (clean.starts_with(STORE_NODE_ID_PREFIX) && clean != STORE_META_NODE_ID)
        || clean.starts_with(STORE_LEASE_PREFIX)
    {
        return is_store_principal(caller);
    }
    let Some(rest) = clean.strip_prefix("state:") else {
        return true;
    };
    if is_store_principal(caller) {
        return true;
    }
    if rest.starts_with("store:") {
        return false;
    }
    parse_actor_state_node_id(clean)
        .is_some_and(|(actor, key)| !key.is_empty() && caller.trim() == actor)
}

/// Returns `true` when `caller` passes `ProtectedWrites` actor, `state:*` namespace, protected-node,
/// and visibility checks for mutating tags on `node`.
fn can_caller_mutate_node_tags(caller: &Caller, node: &Node) -> bool {
    let p = caller.principal.trim();
    let is_store = is_store_principal(p);
    let is_priv = is_human_principal(p) || is_store;
    if !allows_state_namespace(&node.id, p) {
        return false;
    }
    if node_has_visibility_marker(node, "owner_only") && !is_priv {
        return false;
    }
    if (node_has_visibility_marker(node, "private") || node_has_visibility_marker(node, "self"))
        && !is_store
        && node.owner != p
    {
        return false;
    }
    if !is_priv {
        if (node.id.starts_with("human:") || node.id.starts_with("agent:")) && node.id != p {
            return false;
        }
        if is_default_protected_node(default_protected_writes_rules(), Some(&node.id), &node.tags) {
            return false;
        }
    }
    true
}

impl ViewsEngine {
    /// Returns `true` when `caller` is permitted by `ProtectedWrites` to `RemoveTags { id, [tag] }`.
    pub(super) fn can_caller_remove_view_tag(
        &self,
        caller: &Caller,
        node: &Node,
        tag: &str,
    ) -> bool {
        if !tag.starts_with(TAG_PREFIX_VIEW) && !tag.starts_with(TAG_PREFIX_VIEW_ORPHANED) {
            return false;
        }
        if !can_caller_mutate_node_tags(caller, node) {
            return false;
        }
        let p = caller.principal.trim();
        if is_human_principal(p) {
            return true;
        }
        let is_store = is_store_principal(p);
        let mut_prefixes = self.store.mutable_tag_prefixes();
        if mut_prefixes
            .iter()
            .any(|mp| !mp.is_empty() && tag.starts_with(mp.to_ascii_lowercase().as_str()))
        {
            return true;
        }
        // Hosts that registered `views_protected_writes_rules()` (`view:` and
        // `view_data_orphaned:` in `store_mutable_tag_prefixes`) opt in via
        // `ViewsEngine::with_store_mutable_view_tags(true)`; otherwise check tag-entry provenance
        // fail-safe.
        if is_store && self.store_mutable_view_tags {
            return true;
        }
        match node_tag_entries_backend(self.store.as_ref(), Some(&node.id), Some(tag), Some(64)) {
            Ok(entries) => !entries.iter().any(|e| {
                e.tag == tag
                    && (is_human_principal(&e.source)
                        || (!is_store && is_store_principal(&e.source)))
            }),
            Err(_) => false,
        }
    }

    /// Returns `true` when `caller` is permitted by `ProtectedWrites` to `DeleteNode { id }`
    /// (non-human callers, including `store`, cannot delete nodes carrying any human-sourced tag).
    pub(super) fn can_caller_delete_node(&self, caller: &Caller, node: &Node) -> bool {
        if !can_caller_mutate_node_tags(caller, node) {
            return false;
        }
        let p = caller.principal.trim();
        if is_human_principal(p) {
            return true;
        }
        let is_store = is_store_principal(p);
        if !is_store {
            if node.owner != p {
                return false;
            }
            let rules = default_protected_writes_rules();
            if node.tags.iter().any(|t| is_default_protected_tag(rules, t)) {
                return false;
            }
        }
        if node.tags.is_empty() {
            return true;
        }
        match node_tag_entries_backend(self.store.as_ref(), Some(&node.id), None, Some(500)) {
            Ok(entries) if entries.len() < 500 => !entries.iter().any(|e| {
                node.has_tag(&e.tag)
                    && (is_human_principal(&e.source)
                        || (!is_store && is_store_principal(&e.source)))
            }),
            _ => false,
        }
    }

    /// Deletes a view-owned artifact when `ProtectedWrites` allows `caller` to delete it;
    /// otherwise strips all removable `view:*` / `view_data_orphaned:*` index tags so non-human
    /// `view_recover` (e.g. `store`) never aborts mid-batch on human-sourced kind tags and leaves
    /// zero stale `view:*` residue (a later human `view_recover` deletes the remaining node).
    pub(super) fn append_delete_or_strip_view_node_ops(
        &self,
        caller: &Caller,
        node: &Node,
        ops: &mut Vec<CommitOp>,
    ) -> bool {
        if self.can_caller_delete_node(caller, node) {
            ops.push(CommitOp::DeleteNode {
                id: node.id.clone(),
                actor: caller.principal.clone(),
            });
            return true;
        }
        let stale: Vec<String> = node
            .tags
            .iter()
            .filter(|t| {
                (t.starts_with(TAG_PREFIX_VIEW) || t.starts_with(TAG_PREFIX_VIEW_ORPHANED))
                    && self.can_caller_remove_view_tag(caller, node, t)
            })
            .cloned()
            .collect();
        if !stale.is_empty() {
            ops.push(CommitOp::RemoveTags {
                id: node.id.clone(),
                tags: stale,
                actor: caller.principal.clone(),
            });
        }
        false
    }

    /// Returns any existing `view:*` tags on `node` that `caller` cannot currently drop under
    /// `ProtectedWrites` (e.g. human-sourced tags on a default-policy store during an agent close),
    /// so `PutNode` transitions never abort mid-batch and a subsequent privileged `view_recover`
    /// can reap them cleanly.
    pub(super) fn unremovable_view_tags(&self, caller: &Caller, node: &Node) -> Vec<String> {
        node.tags
            .iter()
            .filter(|t| {
                t.starts_with(TAG_PREFIX_VIEW) && !self.can_caller_remove_view_tag(caller, node, t)
            })
            .cloned()
            .collect()
    }

    /// Scans every external (non-`VIEWS_NODE_KINDS`, not in `skip_node_ids`) active node carrying
    /// any exact tag in `tags` without 500-row truncation, returning sorted `(Node, tags)` pairs.
    fn scan_external_tagged_nodes(
        &self,
        tags: &[String],
        skip_node_ids: &BTreeSet<String>,
    ) -> Result<Vec<(Node, Vec<String>)>, ViewsError> {
        let mut by_node: BTreeMap<String, (Node, BTreeSet<String>)> = BTreeMap::new();
        let mut dedup_tags = BTreeSet::new();
        for t in tags {
            if t.starts_with(TAG_PREFIX_VIEW) && dedup_tags.insert(t.clone()) {
                for node in self.load_all_nodes_with_tags(&[t.as_str()], &[])? {
                    if skip_node_ids.contains(&node.id) || is_internal_views_node(&node) {
                        continue;
                    }
                    if node.has_tag(t) {
                        let id = node.id.clone();
                        by_node
                            .entry(id)
                            .or_insert_with(|| (node, BTreeSet::new()))
                            .1
                            .insert(t.clone());
                    }
                }
            }
        }
        Ok(by_node
            .into_values()
            .map(|(node, ts)| (node, ts.into_iter().collect()))
            .collect())
    }

    /// Enumerates all cross-app references to `cls` and its `live_instances` for Phase-1
    /// `ClassDeletionPlan` and `plan_hash` staleness detection.
    pub(super) fn enumerate_cross_app_impact(
        &self,
        cls: &ViewClassBody,
        live_instances: &[(Node, ViewInstanceBody)],
        owned_nodes: &[Node],
        owned_triggers: &[String],
    ) -> Result<CrossAppEnumeration, ViewsError> {
        let class_tags = class_owned_view_tags(&cls.id, &cls.slug);
        let class_tag_set: BTreeSet<String> = class_tags.iter().cloned().collect();
        let mut all_tags = class_tags;
        let mut inst_ids = BTreeSet::new();
        for (_, inst) in live_instances {
            inst_ids.insert(inst.id.clone());
            if let Some(itag) = instance_owned_view_tag(&inst.id) {
                all_tags.push(itag);
            }
            if let Some(ptag) = inst
                .placement
                .page_slug
                .as_deref()
                .and_then(page_slug_owned_view_tag)
            {
                all_tags.push(ptag);
            }
        }
        let skip_triggers: BTreeSet<String> = owned_triggers.iter().cloned().collect();
        let tag_attachments: Vec<StashedTagAttachment> = self
            .scan_external_tagged_nodes(&all_tags, &skip_triggers)?
            .into_iter()
            .map(|(node, tags)| StashedTagAttachment {
                node_id: node.id,
                tags,
            })
            .collect();
        let mut affected_tags = BTreeSet::new();
        let mut tag_attachment_count = 0usize;
        let mut class_tag_attachments = Vec::new();
        for att in &tag_attachments {
            tag_attachment_count += att.tags.len();
            let mut ctags = Vec::new();
            for t in &att.tags {
                affected_tags.insert(t.clone());
                if class_tag_set.contains(t) {
                    ctags.push(t.clone());
                }
            }
            if !ctags.is_empty() {
                class_tag_attachments.push(StashedTagAttachment {
                    node_id: att.node_id.clone(),
                    tags: ctags,
                });
            }
        }

        let mut sibling_link_bindings = Vec::new();
        let mut sibling_follow_edges = Vec::new();
        let mut sibling_link_count = 0usize;
        if !inst_ids.is_empty() {
            for snode in self.load_all_nodes_with_tags(&[NODE_KIND_VIEW_INSTANCE], &["status:closed"])? {
                if inst_ids.contains(&snode.id) {
                    continue;
                }
                let Ok(sinst) = ViewInstanceBody::from_node(&snode) else {
                    continue;
                };
                if let Some(ref lbs) = sinst.link_bindings {
                    let matched: Vec<ParamLinkBinding> = lbs
                        .iter()
                        .filter(|b| binding_refs_any(b, &inst_ids))
                        .cloned()
                        .collect();
                    if !matched.is_empty() {
                        sibling_link_count += matched.len();
                        sibling_link_bindings.push(StashedLinkBinding {
                            instance_id: sinst.id.clone(),
                            bindings: matched,
                        });
                    }
                }
            }
            for iid in &inst_ids {
                let dst = Handle::Node(iid.clone()).to_string();
                for edge in self
                    .store
                    .edge_list_kind(None, Some(&dst), Some(EDGE_KIND_FOLLOWS_SELECTION))
                    .map_err(ViewsError::Internal)?
                {
                    if !inst_ids.contains(&edge.src) {
                        sibling_follow_edges.push(StashedFollowEdge {
                            follower_id: edge.src,
                            target_id: iid.clone(),
                        });
                    }
                }
            }
            sibling_link_bindings.sort_by(|a, b| a.instance_id.cmp(&b.instance_id));
            sibling_follow_edges.sort_by(|a, b| {
                a.follower_id
                    .cmp(&b.follower_id)
                    .then_with(|| a.target_id.cmp(&b.target_id))
            });
            sibling_follow_edges.dedup();
            sibling_link_count += sibling_follow_edges.len();
        }

        let mut overlay_instance_ids = Vec::new();
        if !inst_ids.is_empty() {
            for onode in owned_nodes {
                if INSTANCE_SCOPED_OVERLAY_KINDS
                    .iter()
                    .any(|k| onode.has_tag(k))
                    && onode
                        .body
                        .get("instance_id")
                        .and_then(Value::as_str)
                        .is_some_and(|iid| inst_ids.contains(iid))
                {
                    overlay_instance_ids.push(onode.id.clone());
                }
            }
            overlay_instance_ids.sort();
            overlay_instance_ids.dedup();
        }

        let summary = CrossAppImpactSummary {
            tagged_node_count: tag_attachments.len(),
            tag_attachment_count,
            affected_tags: affected_tags.into_iter().collect(),
            sibling_link_count,
            overlay_instance_ref_count: overlay_instance_ids.len(),
        };
        Ok(CrossAppEnumeration {
            tag_attachments,
            class_tag_attachments,
            sibling_link_bindings,
            sibling_follow_edges,
            overlay_instance_ids,
            summary,
        })
    }

    /// Appends `CommitOp::RemoveTags` for every external node currently carrying any tag in
    /// `tags_to_strip` (skipping `skip_node_ids` and any node already staged for `DeleteNode` in
    /// `ops`; strictly limited to removable `view:*` tags; never mutates bodies or non-`view:`
    /// tags). Returns the stripped `(node_id, tags)` list for journal stashing and reporting.
    pub(super) fn append_strip_external_view_tags_ops(
        &self,
        caller: &Caller,
        tags_to_strip: &[String],
        skip_node_ids: &BTreeSet<String>,
        ops: &mut Vec<CommitOp>,
    ) -> Result<Vec<StashedTagAttachment>, ViewsError> {
        let mut skip = skip_node_ids.clone();
        for op in ops.iter() {
            if let CommitOp::DeleteNode { id, .. } = op {
                skip.insert(id.clone());
            }
        }
        let found = self.scan_external_tagged_nodes(tags_to_strip, &skip)?;
        let mut stripped = Vec::new();
        for (node, tags) in found {
            let removable: Vec<String> = tags
                .into_iter()
                .filter(|t| {
                    t.starts_with(TAG_PREFIX_VIEW)
                        && node.has_tag(t)
                        && self.can_caller_remove_view_tag(caller, &node, t)
                })
                .collect();
            if !removable.is_empty() {
                ops.push(CommitOp::RemoveTags {
                    id: node.id.clone(),
                    tags: removable.clone(),
                    actor: caller.principal.clone(),
                });
                stripped.push(StashedTagAttachment {
                    node_id: node.id,
                    tags: removable,
                });
            }
        }
        Ok(stripped)
    }

    /// Restores previously stashed external `view:*` tag attachments onto surviving non-views
    /// nodes (skipping any node deleted in the interim; never touches node bodies or other tags).
    pub(super) fn append_restore_external_view_tags_ops(
        &self,
        caller: &Caller,
        stashed: &[StashedTagAttachment],
        allowed_tags: &BTreeSet<String>,
        ops: &mut Vec<CommitOp>,
    ) -> Result<Vec<String>, ViewsError> {
        let mut restored_nodes = Vec::new();
        for att in stashed {
            let Some(node) = self
                .store
                .node_get(&att.node_id)
                .map_err(ViewsError::Internal)?
            else {
                continue;
            };
            if is_internal_views_node(&node) || !can_caller_mutate_node_tags(caller, &node) {
                continue;
            }
            let is_chat = node.has_tag("message") || node.has_tag("post");
            let mut has_single_view = is_chat
                && node.tags.iter().any(|t| {
                    t.strip_prefix(TAG_PREFIX_VIEW)
                        .is_some_and(|rest| !rest.contains(':'))
                });
            let mut missing = Vec::new();
            for t in &att.tags {
                if !t.starts_with(TAG_PREFIX_VIEW)
                    || !allowed_tags.contains(t)
                    || node.has_tag(t)
                {
                    continue;
                }
                let is_single = t
                    .strip_prefix(TAG_PREFIX_VIEW)
                    .is_some_and(|rest| !rest.contains(':'));
                if is_chat && (!is_single || has_single_view) {
                    continue;
                }
                if is_chat && is_single {
                    has_single_view = true;
                }
                missing.push(t.clone());
            }
            if !missing.is_empty() {
                ops.push(CommitOp::AddTags {
                    id: node.id.clone(),
                    tags: missing,
                    actor: caller.principal.clone(),
                });
                restored_nodes.push(node.id);
            }
        }
        restored_nodes.sort();
        restored_nodes.dedup();
        Ok(restored_nodes)
    }

    /// Prunes inbound `link_bindings` on live sibling `ViewInstance`s referencing any ID in
    /// `closed_ids`, excluding instances already handled in `skip_ids`.
    pub(super) fn append_prune_inbound_link_bindings_ops(
        &self,
        caller: &Caller,
        privileged: bool,
        closed_ids: &BTreeSet<String>,
        skip_ids: &BTreeSet<String>,
        ops: &mut Vec<CommitOp>,
    ) -> Result<Vec<StashedLinkBinding>, ViewsError> {
        if closed_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut pruned = Vec::new();
        for snode in self.load_all_nodes_with_tags(&[NODE_KIND_VIEW_INSTANCE], &["status:closed"])? {
            if closed_ids.contains(&snode.id) || skip_ids.contains(&snode.id) {
                continue;
            }
            if !privileged && snode.owner != caller.principal {
                continue;
            }
            let Ok(mut sinst) = ViewInstanceBody::from_node(&snode) else {
                continue;
            };
            let Some(lbs) = sinst.link_bindings.take() else {
                continue;
            };
            let (removed, kept): (Vec<_>, Vec<_>) = lbs
                .into_iter()
                .partition(|b| binding_refs_any(b, closed_ids));
            if removed.is_empty() {
                continue;
            }
            sinst.link_bindings = (!kept.is_empty()).then_some(kept);
            let keep = self.unremovable_view_tags(caller, &snode);
            ops.push(typed_put_op(OMITTED_ACTOR, sinst.id.clone(), &sinst, &keep)?);
            pruned.push(StashedLinkBinding {
                instance_id: sinst.id,
                bindings: removed,
            });
        }
        pruned.sort_by(|a, b| a.instance_id.cmp(&b.instance_id));
        Ok(pruned)
    }

    /// Clears `instance_id` and removes `view:instance:<iid>` on surviving overlays scoped to
    /// `closed_instance_id` (skipping any overlay in `skip_overlay_ids`, e.g. already purged).
    pub(super) fn append_detach_instance_overlays_ops(
        &self,
        caller: &Caller,
        privileged: bool,
        closed_instance_id: &str,
        skip_overlay_ids: &BTreeSet<String>,
        ops: &mut Vec<CommitOp>,
    ) -> Result<Vec<String>, ViewsError> {
        let Some(inst_tag) = instance_owned_view_tag(closed_instance_id) else {
            return Ok(Vec::new());
        };
        let mut detached = Vec::new();
        for onode in self.load_all_nodes_with_tags(&[inst_tag.as_str()], &[])? {
            if skip_overlay_ids.contains(&onode.id) {
                continue;
            }
            if !INSTANCE_SCOPED_OVERLAY_KINDS
                .iter()
                .any(|k| onode.has_tag(k))
            {
                continue;
            }
            if !privileged && onode.owner != caller.principal {
                continue;
            }
            let has_field = onode.body.get("instance_id").and_then(Value::as_str)
                == Some(closed_instance_id);
            let mut touched = false;
            if has_field {
                ops.push(CommitOp::PatchNode {
                    id: onode.id.clone(),
                    patch: json!({ "instance_id": Value::Null }),
                    actor: caller.principal.clone(),
                });
                touched = true;
            }
            if onode.has_tag(&inst_tag) && self.can_caller_remove_view_tag(caller, &onode, &inst_tag)
            {
                ops.push(CommitOp::RemoveTags {
                    id: onode.id.clone(),
                    tags: vec![inst_tag.clone()],
                    actor: caller.principal.clone(),
                });
                touched = true;
            }
            if touched {
                detached.push(onode.id);
            }
        }
        detached.sort();
        detached.dedup();
        Ok(detached)
    }

    /// Removes residual `derived_from` and inbound `instance_of` / `owned_by_class` edges on a
    /// permanently `deleted` `ViewClass` (retaining `owned_by_class` only when `keep_retained_owned`
    /// is true for surviving retained orphans).
    pub(super) fn append_deleted_class_edge_cleanup_ops(
        &self,
        actor: &str,
        class_id: &str,
        keep_retained_owned: bool,
        ops: &mut Vec<CommitOp>,
    ) -> Result<(), ViewsError> {
        let self_handle = Handle::Node(class_id.to_string()).to_string();
        for edge in self
            .store
            .edge_list_kind(Some(class_id), None, Some(EDGE_KIND_DERIVED_FROM))
            .map_err(ViewsError::Internal)?
        {
            if let Ok(Handle::Node(dst)) = Handle::parse(&edge.dst) {
                ops.push(del_edge_op(actor, class_id, &dst, EDGE_KIND_DERIVED_FROM));
            }
        }
        for edge in self
            .store
            .edge_list_kind(None, Some(&self_handle), Some(EDGE_KIND_DERIVED_FROM))
            .map_err(ViewsError::Internal)?
        {
            let src_is_views = self
                .store
                .node_get(&edge.src)
                .map_err(ViewsError::Internal)?
                .is_none_or(|n| is_internal_views_node(&n));
            if src_is_views {
                ops.push(del_edge_op(actor, &edge.src, class_id, EDGE_KIND_DERIVED_FROM));
            }
        }
        for kind in [EDGE_KIND_INSTANCE_OF, EDGE_KIND_REVISION_OF] {
            for edge in self
                .store
                .edge_list_kind(None, Some(&self_handle), Some(kind))
                .map_err(ViewsError::Internal)?
            {
                ops.push(del_edge_op(actor, &edge.src, class_id, kind));
            }
        }
        if !keep_retained_owned {
            for edge in self
                .store
                .edge_list_kind(None, Some(&self_handle), Some(EDGE_KIND_OWNED_BY_CLASS))
                .map_err(ViewsError::Internal)?
            {
                ops.push(del_edge_op(actor, &edge.src, class_id, EDGE_KIND_OWNED_BY_CLASS));
            }
        }
        Ok(())
    }

    /// Idempotently rewrites legacy persisted `view_instance` nodes carrying
    /// `placement.{workspace_id,workspace_scope}` or `view:workspace:<id>` tags into canonical
    /// `workbench_id`/`workbench_scope` and `view:workbench:<id>` (omitting `view:workbench:<id>`
    /// on finalized `closed` instances). Preserves owner, unrelated body fields, and non-`view:`
    /// tags, and never aborts on unremovable privileged tags or foreign private nodes.
    pub(super) fn migrate_legacy_view_instances(
        &self,
        caller: &Caller,
        privileged: bool,
        resp: &mut ViewRecoverResp,
    ) -> Result<(), ViewsError> {
        let mut nodes = self.load_all_nodes_with_tags(&[NODE_KIND_VIEW_INSTANCE], &[])?;
        nodes.sort_by(|a, b| a.id.cmp(&b.id));
        for inode in nodes {
            if (!privileged && inode.owner != caller.principal)
                || !can_caller_mutate_node_tags(caller, &inode)
            {
                continue;
            }
            let has_legacy_body = crate::schema::has_legacy_instance_placement(&inode.body);
            let legacy_tags: Vec<String> = inode
                .tags
                .iter()
                .filter(|t| t.starts_with(LEGACY_TAG_PREFIX_VIEW_WORKSPACE))
                .cloned()
                .collect();
            if !has_legacy_body && legacy_tags.is_empty() {
                continue;
            }
            let Ok(inst) = ViewInstanceBody::from_node(&inode) else {
                continue;
            };
            let mut ops = Vec::new();
            if has_legacy_body {
                let scope_val = match inst.placement.workbench_scope {
                    Some(scope) => serde_json::to_value(scope)
                        .map_err(|e| ViewsError::Internal(e.to_string()))?,
                    None => Value::Null,
                };
                let mut pl_patch = serde_json::Map::new();
                pl_patch.insert("workbench_id".into(), json!(inst.placement.workbench_id));
                pl_patch.insert("workbench_scope".into(), scope_val);
                pl_patch.insert(crate::schema::LEGACY_PLACEMENT_WORKSPACE_ID.into(), Value::Null);
                pl_patch.insert(
                    crate::schema::LEGACY_PLACEMENT_WORKSPACE_SCOPE.into(),
                    Value::Null,
                );
                ops.push(CommitOp::PatchNode {
                    id: inode.id.clone(),
                    patch: json!({ "placement": pl_patch }),
                    actor: caller.principal.clone(),
                });
            }
            if inst.lifecycle != ViewInstanceLifecycle::Closed {
                if let Ok(wb_tag) = normalize_tag(&format!(
                    "{TAG_PREFIX_VIEW_WORKBENCH}{}",
                    inst.placement.workbench_id
                )) {
                    if !inode.has_tag(&wb_tag) {
                        ops.push(CommitOp::AddTags {
                            id: inode.id.clone(),
                            tags: vec![wb_tag],
                            actor: caller.principal.clone(),
                        });
                    }
                }
            }
            let removable_legacy: Vec<String> = legacy_tags
                .into_iter()
                .filter(|t| self.can_caller_remove_view_tag(caller, &inode, t))
                .collect();
            if !removable_legacy.is_empty() {
                ops.push(CommitOp::RemoveTags {
                    id: inode.id.clone(),
                    tags: removable_legacy,
                    actor: caller.principal.clone(),
                });
            }
            if ops.is_empty() {
                continue;
            }
            let pre = [Precondition::NodeVersion {
                id: inode.id.clone(),
                expected: inode.version,
            }];
            commit_views_checked(self.store.as_ref(), caller, &pre, ops).map_err(map_commit_err)?;
            if !resp.migrated_instance_ids.contains(&inode.id) {
                resp.migrated_instance_ids.push(inode.id);
            }
        }
        Ok(())
    }

    /// Reconciles pre-existing / orphaned `view:*` tags, closed/deleted artifact index tags,
    /// completed soft-close stash journals, and dangling `link_bindings` / `follows_selection`
    /// edges during privileged `view_recover` runs (100% idempotent; never touches active classes,
    /// live/soft-closed instances, trashed classes still within TTL, retained `view_data_orphaned:*`
    /// owned data, or non-`view:` tags/bodies).
    pub(super) fn sweep_orphaned_view_references(
        &self,
        caller: &Caller,
        ui_dir: Option<&Path>,
        resp: &mut ViewRecoverResp,
    ) -> Result<(), ViewsError> {
        let mut ops = Vec::new();
        let mut cleaned_nodes = BTreeSet::new();
        let mut pruned_insts = BTreeSet::new();
        let mut detached_overlays = BTreeSet::new();
        let projected = self.projected_catalog_with_ui_dir(ui_dir);
        let catalog_active = self.catalog_ctx.is_active();
        let removable_view_tags = |node: &Node| -> Vec<String> {
            node.tags
                .iter()
                .filter(|t| {
                    t.starts_with(TAG_PREFIX_VIEW)
                        && self.can_caller_remove_view_tag(caller, node, t)
                })
                .cloned()
                .collect()
        };

        // 1. Collect deleted/live classes & closed/live instances.
        let mut live_class_ids = BTreeSet::new();
        let mut live_slugs = BTreeSet::new();
        let mut deleted_classes: BTreeSet<(String, String)> = BTreeSet::new();
        for rec in &projected.classes {
            if rec.class.lifecycle != ViewClassLifecycle::Deleted {
                live_class_ids.insert(rec.class.id.clone());
                live_slugs.insert(rec.class.slug.clone());
            }
        }
        for cnode in self.load_all_nodes_with_tags(&[NODE_KIND_VIEW_CLASS], &[])? {
            let Ok(cls) = ViewClassBody::from_node(&cnode) else {
                continue;
            };
            if cls.lifecycle == ViewClassLifecycle::Deleted {
                let stale_tags = removable_view_tags(&cnode);
                if !stale_tags.is_empty() {
                    ops.push(CommitOp::RemoveTags {
                        id: cnode.id.clone(),
                        tags: stale_tags,
                        actor: caller.principal.clone(),
                    });
                    cleaned_nodes.insert(cnode.id.clone());
                }
                let has_retained = !self.load_owned_data_nodes(&cls.id)?.is_empty();
                self.append_deleted_class_edge_cleanup_ops(
                    &caller.principal,
                    &cls.id,
                    has_retained,
                    &mut ops,
                )?;
                deleted_classes.insert((cls.id, cls.slug));
            } else {
                live_class_ids.insert(cls.id);
                live_slugs.insert(cls.slug);
            }
        }

        // 2. Collect instance states, strip residual `view:*` from finalized `status:closed`
        //    instances, and prune dangling `link_bindings` pointing at closed/missing instances.
        let all_inst_nodes = self.load_all_nodes_with_tags(&[NODE_KIND_VIEW_INSTANCE], &[])?;
        let mut live_inst_ids: BTreeSet<String> = projected
            .instances
            .iter()
            .filter(|r| r.instance.lifecycle.is_live())
            .map(|r| r.instance.id.clone())
            .collect();
        let mut live_page_slugs: BTreeSet<String> = projected
            .instances
            .iter()
            .filter(|r| r.instance.lifecycle.is_live())
            .filter_map(|r| r.instance.placement.page_slug.clone())
            .collect();
        let mut soft_closed_inst_ids = BTreeSet::new();
        let mut closed_inst_ids = BTreeSet::new();
        let mut live_insts = Vec::new();
        for inode in all_inst_nodes {
            let Ok(inst) = ViewInstanceBody::from_node(&inode) else {
                continue;
            };
            if inst.lifecycle == ViewInstanceLifecycle::Closed {
                let stale = removable_view_tags(&inode);
                if !stale.is_empty() {
                    ops.push(CommitOp::RemoveTags {
                        id: inode.id.clone(),
                        tags: stale,
                        actor: caller.principal.clone(),
                    });
                    cleaned_nodes.insert(inode.id.clone());
                }
                closed_inst_ids.insert(inst.id);
            } else {
                if inst.lifecycle == ViewInstanceLifecycle::SoftClosed {
                    soft_closed_inst_ids.insert(inst.id.clone());
                }
                if let Some(ref ps) = inst.placement.page_slug {
                    live_page_slugs.insert(ps.clone());
                }
                // Detached snapshots drop `view:class:<deleted_cid>` so `/api/tags` is clean.
                if inst.detached_snapshot.is_some() {
                    let ctag = format!("{TAG_PREFIX_VIEW_CLASS}{}", inst.class_id);
                    if !live_class_ids.contains(&inst.class_id)
                        && inode.has_tag(&ctag)
                        && self.can_caller_remove_view_tag(caller, &inode, &ctag)
                    {
                        ops.push(CommitOp::RemoveTags {
                            id: inode.id.clone(),
                            tags: vec![ctag],
                            actor: caller.principal.clone(),
                        });
                        cleaned_nodes.insert(inode.id.clone());
                    }
                }
                live_inst_ids.insert(inst.id.clone());
                live_insts.push((inode, inst));
            }
        }

        // Strip residual `view:class:*` from completed deletion journals and reap orphaned
        // `soft_close:<iid>` stash journals whose instance is no longer `soft_closed`.
        for jnode in self.load_all_nodes_with_tags(
            &[NODE_KIND_VIEW_DELETION_JOURNAL, "status:completed"],
            &[],
        )? {
            if let Ok(j) = ViewDeletionJournalBody::from_node(&jnode) {
                if let Some(sc_iid) = j.plan_hash.strip_prefix("soft_close:") {
                    if !soft_closed_inst_ids.contains(sc_iid) {
                        if self.append_delete_or_strip_view_node_ops(caller, &jnode, &mut ops) {
                            continue;
                        }
                        if !j.stashed_tag_refs.is_empty()
                            || !j.stashed_link_bindings.is_empty()
                            || !j.stashed_follow_edges.is_empty()
                            || !j.stashed_overlay_ids.is_empty()
                        {
                            let mut cleared = j;
                            cleared.stashed_tag_refs.clear();
                            cleared.stashed_link_bindings.clear();
                            cleared.stashed_follow_edges.clear();
                            cleared.stashed_overlay_ids.clear();
                            let keep = self.unremovable_view_tags(caller, &jnode);
                            ops.push(typed_put_op(OMITTED_ACTOR, cleared.id.clone(), &cleared, &keep)?);
                        }
                        continue;
                    }
                } else if !live_class_ids.contains(&j.class_id) {
                    deleted_classes.insert((j.class_id, j.slug));
                }
            }
            let stale = removable_view_tags(&jnode);
            if !stale.is_empty() {
                ops.push(CommitOp::RemoveTags {
                    id: jnode.id.clone(),
                    tags: stale,
                    actor: caller.principal.clone(),
                });
                cleaned_nodes.insert(jnode.id);
            }
        }

        for (inode, mut inst) in live_insts {
            let Some(lbs) = inst.link_bindings.take() else {
                continue;
            };
            let is_dead_ref = |r: Option<&str>| {
                r.is_some_and(|id| closed_inst_ids.contains(id) || !live_inst_ids.contains(id))
            };
            let kept: Vec<ParamLinkBinding> = lbs
                .iter()
                .filter(|b| !is_dead_ref(b.from_instance.as_deref()) && !is_dead_ref(b.target_instance.as_deref()))
                .cloned()
                .collect();
            if kept.len() != lbs.len() {
                inst.link_bindings = (!kept.is_empty()).then_some(kept);
                let keep = self.unremovable_view_tags(caller, &inode);
                ops.push(typed_put_op(OMITTED_ACTOR, inst.id.clone(), &inst, &keep)?);
                pruned_insts.insert(inst.id);
            }
        }

        // Dangling `follows_selection` edges whose src or dst is closed/missing.
        for edge in self
            .store
            .edge_list_kind(None, None, Some(EDGE_KIND_FOLLOWS_SELECTION))
            .map_err(ViewsError::Internal)?
        {
            if let Ok(Handle::Node(dst)) = Handle::parse(&edge.dst) {
                if !live_inst_ids.contains(&edge.src) || !live_inst_ids.contains(&dst) {
                    ops.push(del_edge_op(
                        &caller.principal,
                        &edge.src,
                        &dst,
                        EDGE_KIND_FOLLOWS_SELECTION,
                    ));
                    if live_inst_ids.contains(&edge.src) {
                        pruned_insts.insert(edge.src);
                    }
                }
            }
        }

        // 3. Collect stale external `view:*` tags for deleted classes and closed/missing instances
        //    via `StoreRead::TagCounts { prefix: Some("view:") }` (zero full-table scan).
        let mut stale_external_tags = BTreeSet::new();
        for (cid, slug) in &deleted_classes {
            for t in class_owned_view_tags(cid, slug) {
                // Skip if another live class legitimately owns this tag.
                if t.strip_prefix(TAG_PREFIX_VIEW_CLASS)
                    .is_some_and(|id| live_class_ids.contains(id))
                {
                    continue;
                }
                if t.strip_prefix(TAG_PREFIX_VIEW_SLUG)
                    .is_some_and(|s| live_slugs.contains(s))
                {
                    continue;
                }
                if !RESERVED_VIEW_TAG_PREFIXES.iter().any(|p| t.starts_with(p))
                    && t.strip_prefix(TAG_PREFIX_VIEW)
                        .is_some_and(|s| live_slugs.contains(s))
                {
                    continue;
                }
                stale_external_tags.insert(t);
            }
        }
        let mut dead_inst_tags = BTreeSet::new();
        let counts = self
            .store
            .tag_counts(Some(TAG_PREFIX_VIEW))
            .map_err(ViewsError::Internal)?;
        for tc in counts {
            // Keep `view:class:<cid>` on intentionally retained `view_data_orphaned:<cid>`
            // owned data nodes while stripping `view:class:<deleted_cid>` from external nodes.
            if let Some(cid) = tc.tag.strip_prefix(TAG_PREFIX_VIEW_CLASS) {
                if !live_class_ids.contains(cid) && (catalog_active || !cid.contains('.')) {
                    stale_external_tags.insert(tc.tag);
                }
            } else if let Some(slug) = tc.tag.strip_prefix(TAG_PREFIX_VIEW_SLUG) {
                if !live_slugs.contains(slug) {
                    stale_external_tags.insert(tc.tag);
                }
            } else if let Some(iid) = tc.tag.strip_prefix(TAG_PREFIX_VIEW_INSTANCE) {
                if !live_inst_ids.contains(iid) {
                    dead_inst_tags.insert(iid.to_string());
                    stale_external_tags.insert(tc.tag);
                }
            } else if tc.tag.starts_with(LEGACY_TAG_PREFIX_VIEW_WORKSPACE) {
                stale_external_tags.insert(tc.tag);
            } else if let Some(ps) = tc.tag.strip_prefix(TAG_PREFIX_VIEW) {
                if crate::validate::is_valid_page_slug(ps)
                    && !live_page_slugs.contains(ps)
                    && !live_slugs.contains(ps)
                {
                    stale_external_tags.insert(tc.tag);
                }
            }
        }
        let empty_skip = BTreeSet::new();
        let stale_vec: Vec<String> = stale_external_tags.into_iter().collect();
        for att in
            self.append_strip_external_view_tags_ops(caller, &stale_vec, &empty_skip, &mut ops)?
        {
            cleaned_nodes.insert(att.node_id);
        }
        for iid in dead_inst_tags {
            for oid in
                self.append_detach_instance_overlays_ops(caller, true, &iid, &empty_skip, &mut ops)?
            {
                detached_overlays.insert(oid);
            }
        }

        // Reap (or strip `view:*` from) any lingering `view_revision` or `status:trashed` owned
        // nodes of permanently deleted classes (e.g. left un-deleted after a `store` recovery run
        // because `ProtectedWrites` locks `DeleteNode` on human-sourced kind tags).
        let dead_class_ids: BTreeSet<&str> = deleted_classes
            .iter()
            .map(|(cid, _)| cid.as_str())
            .filter(|cid| !live_class_ids.contains(*cid))
            .collect();
        if !dead_class_ids.is_empty() {
            for rnode in self.load_all_nodes_with_tags(&[NODE_KIND_VIEW_REVISION], &[])? {
                if rnode
                    .body
                    .get("class_id")
                    .and_then(Value::as_str)
                    .is_some_and(|cid| dead_class_ids.contains(cid))
                {
                    self.append_delete_or_strip_view_node_ops(caller, &rnode, &mut ops);
                }
            }
            for kind in VIEWS_OWNED_DATA_NODE_KINDS {
                for onode in self.load_all_nodes_with_tags(&[kind, "status:trashed"], &[])? {
                    if onode
                        .body
                        .get("class_id")
                        .and_then(Value::as_str)
                        .is_some_and(|cid| dead_class_ids.contains(cid))
                        && self.append_delete_or_strip_view_node_ops(caller, &onode, &mut ops)
                    {
                        resp.purged_owned_node_ids.push(onode.id);
                    }
                }
            }
        }

        if !ops.is_empty() {
            commit_views_checked(self.store.as_ref(), caller, &[], ops).map_err(map_commit_err)?;
        }
        for nid in cleaned_nodes {
            if !resp.cleaned_tag_node_ids.contains(&nid) {
                resp.cleaned_tag_node_ids.push(nid);
            }
        }
        for iid in pruned_insts {
            if !resp.pruned_link_instance_ids.contains(&iid) {
                resp.pruned_link_instance_ids.push(iid);
            }
        }
        for oid in detached_overlays {
            if !resp.detached_overlay_ids.contains(&oid) {
                resp.detached_overlay_ids.push(oid);
            }
        }
        Ok(())
    }

    /// Soft-close stash journal ID for a `ViewInstance` (`vdel_inst_<instance_id>`).
    pub(super) fn soft_close_journal_id(instance_id: &str) -> String {
        let clean: String = instance_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        format!("vdel_inst_{clean}")
    }

    /// Executes soft-close or permanent-close cross-app cleanup for a single `ViewInstance`.
    pub(super) fn append_instance_cross_app_cleanup_ops(
        &self,
        ctx: &InstanceCloseCtx<'_>,
        ops: &mut Vec<CommitOp>,
    ) -> Result<InstanceCleanupOutcome, ViewsError> {
        let caller = ctx.caller;
        let privileged = ctx.privileged;
        let inst = ctx.inst;
        let mut out = InstanceCleanupOutcome::default();
        if !ctx.defer_links_and_tags {
            let mut inst_tags = Vec::new();
            if let Some(itag) = instance_owned_view_tag(&inst.id) {
                inst_tags.push(itag);
            }
            if let Some(ptag) = ctx
                .page_slug
                .or(inst.placement.page_slug.as_deref())
                .and_then(page_slug_owned_view_tag)
            {
                inst_tags.push(ptag);
            }
            if !inst_tags.is_empty() {
                let skip_triggers: BTreeSet<String> = ctx.trigger_ids.iter().cloned().collect();
                let stripped = self.append_strip_external_view_tags_ops(
                    caller,
                    &inst_tags,
                    &skip_triggers,
                    ops,
                )?;
                out.cleaned_tag_node_ids = stripped.iter().map(|a| a.node_id.clone()).collect();
                out.stashed_tags = stripped;
            }
            let mut closed_set = BTreeSet::new();
            closed_set.insert(inst.id.clone());
            let pruned = self.append_prune_inbound_link_bindings_ops(
                caller,
                privileged,
                &closed_set,
                ctx.skip_instance_ids,
                ops,
            )?;
            out.pruned_link_instance_ids = pruned.iter().map(|p| p.instance_id.clone()).collect();
            out.stashed_links = pruned;
        }

        // Outbound & inbound `follows_selection` edges.
        for edge in self
            .store
            .edge_list_kind(Some(&inst.id), None, Some(EDGE_KIND_FOLLOWS_SELECTION))
            .map_err(ViewsError::Internal)?
        {
            if let Ok(Handle::Node(dst)) = Handle::parse(&edge.dst) {
                ops.push(del_edge_op(
                    &caller.principal,
                    &inst.id,
                    &dst,
                    EDGE_KIND_FOLLOWS_SELECTION,
                ));
                out.stashed_follows.push(StashedFollowEdge {
                    follower_id: inst.id.clone(),
                    target_id: dst,
                });
            }
        }
        let self_handle = Handle::Node(inst.id.clone()).to_string();
        for edge in self
            .store
            .edge_list_kind(None, Some(&self_handle), Some(EDGE_KIND_FOLLOWS_SELECTION))
            .map_err(ViewsError::Internal)?
        {
            if ctx.skip_instance_ids.contains(&edge.src) {
                continue;
            }
            let can_unlink = privileged
                || edge.src == inst.id
                || self
                    .store
                    .node_get(&edge.src)
                    .ok()
                    .flatten()
                    .is_some_and(|n| n.owner == caller.principal);
            if can_unlink {
                ops.push(del_edge_op(
                    &caller.principal,
                    &edge.src,
                    &inst.id,
                    EDGE_KIND_FOLLOWS_SELECTION,
                ));
                if edge.src != inst.id && !out.pruned_link_instance_ids.contains(&edge.src) {
                    out.pruned_link_instance_ids.push(edge.src.clone());
                }
                out.stashed_follows.push(StashedFollowEdge {
                    follower_id: edge.src,
                    target_id: inst.id.clone(),
                });
            }
        }
        out.pruned_link_instance_ids.sort();

        let detached = self.append_detach_instance_overlays_ops(
            caller,
            privileged,
            &inst.id,
            ctx.skip_overlay_ids,
            ops,
        )?;
        out.stashed_overlay_ids = detached.clone();
        out.detached_overlay_ids = detached;
        Ok(out)
    }

    /// Restores stashed `view:instance:<id>` tags, sibling `link_bindings`, `follows_selection`
    /// edges, and overlay `instance_id` bindings from a soft-close stash journal upon undo.
    pub(super) fn append_restore_instance_stash_ops(
        &self,
        caller: &Caller,
        privileged: bool,
        inst: &ViewInstanceBody,
        journal: &ViewDeletionJournalBody,
        ops: &mut Vec<CommitOp>,
    ) -> Result<(Vec<String>, Vec<String>), ViewsError> {
        let mut allowed = BTreeSet::new();
        if let Some(itag) = instance_owned_view_tag(&inst.id) {
            allowed.insert(itag);
        }
        if let Some(ptag) = inst
            .placement
            .page_slug
            .as_deref()
            .and_then(page_slug_owned_view_tag)
        {
            allowed.insert(ptag);
        }
        let restored_tags = self.append_restore_external_view_tags_ops(
            caller,
            &journal.stashed_tag_refs,
            &allowed,
            ops,
        )?;
        let mut restored_links = BTreeSet::new();
        for sl in &journal.stashed_link_bindings {
            let Some(snode) = self
                .store
                .node_get(&sl.instance_id)
                .map_err(ViewsError::Internal)?
            else {
                continue;
            };
            if !snode.has_tag(NODE_KIND_VIEW_INSTANCE)
                || (!privileged && snode.owner != caller.principal)
            {
                continue;
            }
            let Ok(mut sinst) = ViewInstanceBody::from_node(&snode) else {
                continue;
            };
            if !sinst.lifecycle.is_live() {
                continue;
            }
            let mut merged = sinst.link_bindings.unwrap_or_default();
            let mut added = false;
            for b in &sl.bindings {
                if !merged.contains(b) {
                    merged.push(b.clone());
                    added = true;
                }
            }
            if added
                && self
                    .validate_link_acyclic(&sinst.id, Some(&merged), None)
                    .is_ok()
            {
                sinst.link_bindings = Some(merged);
                let keep = self.unremovable_view_tags(caller, &snode);
                ops.push(typed_put_op(OMITTED_ACTOR, sinst.id.clone(), &sinst, &keep)?);
                restored_links.insert(sinst.id);
            }
        }
        for sf in &journal.stashed_follow_edges {
            let other_id = if sf.follower_id == inst.id {
                &sf.target_id
            } else {
                &sf.follower_id
            };
            let other_node = self
                .store
                .node_get(other_id)
                .map_err(ViewsError::Internal)?
                .filter(|n| n.has_tag(NODE_KIND_VIEW_INSTANCE));
            let can_relink = privileged
                || sf.follower_id == inst.id
                || other_node
                    .as_ref()
                    .is_some_and(|n| n.owner == caller.principal);
            let other_live = other_node
                .and_then(|n| ViewInstanceBody::from_node(&n).ok())
                .is_some_and(|o| o.lifecycle.is_live());
            if can_relink
                && other_live
                && self
                    .validate_link_acyclic(&sf.follower_id, None, Some(Some(&sf.target_id)))
                    .is_ok()
            {
                ops.push(put_edge_op(
                    &caller.principal,
                    &sf.follower_id,
                    &sf.target_id,
                    EDGE_KIND_FOLLOWS_SELECTION,
                ));
                if sf.follower_id != inst.id {
                    restored_links.insert(sf.follower_id.clone());
                }
            }
        }
        if let Some(itag) = instance_owned_view_tag(&inst.id) {
            for oid in &journal.stashed_overlay_ids {
                let Some(onode) = self.store.node_get(oid).map_err(ViewsError::Internal)? else {
                    continue;
                };
                if !INSTANCE_SCOPED_OVERLAY_KINDS
                    .iter()
                    .any(|k| onode.has_tag(k))
                    || (!privileged && onode.owner != caller.principal)
                {
                    continue;
                }
                if onode.body.get("instance_id").is_none_or(Value::is_null) {
                    ops.push(CommitOp::PatchNode {
                        id: onode.id.clone(),
                        patch: json!({ "instance_id": inst.id }),
                        actor: caller.principal.clone(),
                    });
                    if !onode.has_tag(&itag) {
                        ops.push(CommitOp::AddTags {
                            id: onode.id,
                            tags: vec![itag.clone()],
                            actor: caller.principal.clone(),
                        });
                    }
                }
            }
        }
        Ok((restored_tags, restored_links.into_iter().collect()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_core::state::{PluginStoreHost, ALL_POLICY_NODE_IDS};
    use impromptu_store::tools::DefaultPluginStoreHost;
    use impromptu_store::ProtectedWrites;

    #[test]
    fn default_protected_writes_predicates_match_store_policy() {
        let pw = ProtectedWrites::default();
        let rules = default_protected_writes_rules();

        let mut ids: Vec<String> = vec![
            "",
            "   ",
            "task-1",
            "vc_demo",
            STORE_META_NODE_ID,
            " store:meta ",
            "policy:custom",
            "policy:",
            "store:lease:",
            "store:lease:cron:1",
            " store:lease:x ",
            "store:",
            "store:custom",
            " store:custom ",
            "lease:store:cron:1",
            "human:alice",
            "agent:worker",
            "agent:plugin.views",
            "state:",
            "state:malformed",
            "state:store:",
            "state:store:secret",
            "state:human:alice:",
            "state:human:alice:k",
            " state:human:alice:k ",
            "state:agent:worker:k",
            "state:agent:worker:",
            "state:role:admin:k",
            "state:unknown:foo:bar",
            "state:worker:k",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        for pid in ALL_POLICY_NODE_IDS {
            ids.push(pid.to_string());
            ids.push(format!(" {pid} "));
        }
        for pfx in &rules.protected_node_id_prefixes {
            ids.push(pfx.clone());
            ids.push(format!("{pfx}sample"));
        }

        let callers = [
            "store",
            "STORE",
            "human:alice",
            " human:alice ",
            "human:bob",
            "human:owner",
            "agent:worker",
            "agent:other",
            "agent:plugin.views",
            "",
        ];

        for id in &ids {
            assert_eq!(
                is_default_protected_node_id(rules, id),
                pw.is_protected_node_id(id),
                "is_protected_node_id mismatch for {id:?}"
            );
            assert_eq!(
                is_default_protected_node(rules, Some(id), &[]),
                pw.is_protected_node(Some(id), &[]),
                "is_protected_node(id) mismatch for {id:?}"
            );
            for caller in callers {
                assert_eq!(
                    allows_state_namespace(id, caller),
                    pw.check_state_namespace(id, caller).is_ok(),
                    "check_state_namespace mismatch for id={id:?} caller={caller:?}"
                );
            }
        }
        // Explicitly verify malformed `state:*` is denied for all non-store callers (incl. human).
        for bad in ["state:", "state:malformed", "state:human:alice:", "state:store:secret"] {
            assert!(!allows_state_namespace(bad, "human:owner"), "{bad}");
            assert!(!allows_state_namespace(bad, "human:alice"), "{bad}");
            assert!(!allows_state_namespace(bad, "agent:worker"), "{bad}");
        }
        // Explicitly verify non-meta `store:*` and `lease:store:*` allow only `"store"`, while
        // `store:meta` passes `allows_state_namespace` and stays protected.
        for reserved in [
            "store:lease:",
            "store:lease:cron:1",
            " store:lease:x ",
            "store:",
            "store:custom",
            " store:custom ",
        ] {
            assert!(is_default_protected_node_id(rules, reserved), "{reserved:?}");
            assert!(allows_state_namespace(reserved, "store"), "{reserved:?}");
            for who in ["STORE", "system", "human:owner", "human:alice", "agent:worker", ""] {
                assert!(!allows_state_namespace(reserved, who), "{reserved:?} {who:?}");
            }
        }
        assert!(allows_state_namespace("lease:store:cron:1", "store"));
        assert!(!allows_state_namespace("lease:store:cron:1", "human:owner"));
        for meta_id in [STORE_META_NODE_ID, " store:meta "] {
            assert!(is_default_protected_node_id(rules, meta_id), "{meta_id:?}");
            assert!(allows_state_namespace(meta_id, "human:owner"), "{meta_id:?}");
            assert!(allows_state_namespace(meta_id, "agent:worker"), "{meta_id:?}");
        }

        let mut tags: Vec<String> = vec![
            "",
            "  ",
            "task",
            "view:class:vc_1",
            "view_data_orphaned:vc_1",
            "role:owner",
            "ROLE:ADMIN",
            "policy",
            "channel:general",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        for t in &rules.protected_node_tags {
            tags.push(t.clone());
            tags.push(format!(" {} ", t.to_ascii_uppercase()));
        }
        for pfx in &rules.protected_tag_prefixes {
            tags.push(pfx.clone());
            tags.push(format!("{pfx}item"));
            tags.push(format!(" {}ITEM ", pfx.to_ascii_uppercase()));
        }
        for tag in &tags {
            assert_eq!(
                is_default_protected_tag(rules, tag),
                pw.is_protected_tag(tag),
                "is_protected_tag mismatch for {tag:?}"
            );
            let slice = std::slice::from_ref(tag);
            assert_eq!(
                is_default_protected_node(rules, Some("task-1"), slice),
                pw.is_protected_node(Some("task-1"), slice),
                "is_protected_node(tag) mismatch for {tag:?}"
            );
            assert_eq!(
                is_default_protected_node(rules, None, slice),
                pw.is_protected_node(None, slice),
                "is_protected_node(None, tag) mismatch for {tag:?}"
            );
        }
    }

    #[test]
    fn store_mutable_view_tags_flag_gates_human_sourced_removal() {
        let backend = DefaultPluginStoreHost.in_memory_backend();
        let human = Caller::new("human:alice");
        let agent = Caller::agent("worker").unwrap();
        let store_caller = Caller::store();
        backend
            .commit_as(
                &human,
                &[],
                &[CommitOp::PutNode {
                    id: Some("doc-1".into()),
                    tags: vec!["doc".into(), "view:slug:demo".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({}),
                }],
            )
            .unwrap();
        let node = backend.node_get("doc-1").unwrap().unwrap();

        let default_eng = ViewsEngine::new(Arc::clone(&backend));
        assert!(!default_eng.can_caller_remove_view_tag(&store_caller, &node, "view:slug:demo"));
        assert!(!default_eng.can_caller_remove_view_tag(&agent, &node, "view:slug:demo"));
        assert!(default_eng.can_caller_remove_view_tag(&human, &node, "view:slug:demo"));

        let opted_eng = ViewsEngine::new(backend).with_store_mutable_view_tags(true);
        assert!(opted_eng.can_caller_remove_view_tag(&store_caller, &node, "view:slug:demo"));
        assert!(!opted_eng.can_caller_remove_view_tag(&agent, &node, "view:slug:demo"));
        assert!(opted_eng.can_caller_remove_view_tag(&human, &node, "view:slug:demo"));
    }
}
