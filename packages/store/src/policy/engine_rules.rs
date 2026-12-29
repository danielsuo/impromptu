//! Rule-family commit validators for the declarative policy engine.
//!
//! Split from `policy::engine` to keep individual policy modules focused and compact.

use super::engine::{
    bare_node_id, conflict, deny, edge_dst_query, extract_node_scopes, find_rbac_table_rule,
    find_table_rule, invalid, normalize_tags_vec, owned_agent_controller, read_edges_state,
    read_node_state, read_nodes_by_tag_state, read_table_row_state, read_table_scan_state,
    sql_val_pk_str, CommitEvalContext,
};
use super::model::{
    is_policy_node_id, validate_lock_globs, AcyclicEdgeRule, AtomicTableOpCheck,
    BlockTagsWhileOpenEdgesRule, CompiledNodeRule, CompiledTagRule, EdgePolicyRule, PkPartKind,
    PolicyProvenance, PolicyRbacDoc, PolicyRole, RbacTableRule, RequireFieldIfTagRule,
    RequireIncomingEdgesRule, RequireLinkedNodeOrFieldRule, StateMachineRule, TableOpKind,
    TablePkFormat,
};
use super::pattern::patterns_overlap;
use super::scope_rbac::{
    check_edge_controller_conflict_async, check_forbid_dst_prefixes, check_forbid_proto_keys,
    check_forbidden_regex_on_body, check_node_party_prior_and_next,
    check_prior_node_visible_for_write, eval_scope_access_async, extract_lock_paths,
    is_delegated_scope_policy_write_async, is_lock_active, json_number_ge, node_matches_selector,
    opaque_deny, validate_commit_preconditions_opaque, NodePartyMode, ScopeOpKind, ScopeSubject,
};
use super::validate_node_with_builtin_state;
use crate::backend::{
    is_human_principal, member_status_is_active, opt_trimmed_str, CommitError, CommitOp, Edge,
    Handle, Node, Precondition, SqlVal, DEFAULT_HUMAN_PRINCIPAL,
};
use impromptu_core::rpc::schema::validate_json_schema;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const LAST_OWNER_SCAN_LIMIT: usize = 10_000;

impl<'a> CommitEvalContext<'a> {
    pub(super) async fn validate_all(&mut self) -> Result<(), CommitError> {
        if let Some(pw) = self.bundle.protected_writes.as_ref() {
            self.validate_protected_writes_extras(pw)?;
        }
        if let Some(rbac) = self.bundle.rbac.as_ref().filter(|r| r.enabled) {
            self.validate_rbac(rbac).await?;
        }
        if let Some(gs) = self.bundle.graph_schema_doc.as_ref() {
            self.validate_graph_schema(gs).await?;
        }
        if !self.bundle.table_rules.tables.is_empty() {
            self.validate_table_rules().await?;
        }
        if !self.bundle.tag_rules.is_empty() {
            self.validate_tag_rules()?;
        }
        if !self.bundle.node_rules.is_empty() {
            self.validate_node_rules().await?;
        }
        if !self.bundle.edge_rules.rules.is_empty() {
            self.validate_edge_rules().await?;
        }
        if !self.bundle.state_machines.machines.is_empty() {
            self.validate_state_machines().await?;
        }
        Ok(())
    }

    fn scope_subject(&self) -> ScopeSubject<'_> {
        ScopeSubject {
            principal: &self.subj.principal,
            controller: self.subj.controller.as_deref(),
            is_human: self.subj.is_human,
            role: self.subj.role,
        }
    }

    // --- 2. policy:rbac ---
    async fn validate_rbac(&self, rbac: &PolicyRbacDoc) -> Result<(), CommitError> {
        if self.subj.revoked {
            return Err(deny(format!(
                "caller '{}' is suspended or revoked",
                self.subj.principal
            )));
        }
        if self.subj.is_store {
            return Ok(());
        }
        validate_commit_preconditions_opaque(
            rbac,
            self.scope_subject(),
            self.preconditions,
            &self.prior_nodes,
            self.sf,
        )
        .await?;
        if rbac.reject_untrusted_writes && self.subj.provenance == PolicyProvenance::UntrustedData {
            return self.validate_guest_untrusted_ops(rbac).await;
        }

        for op in self.ops {
            match op {
                CommitOp::PutNode { id, tags, body, .. } => {
                    let clean = id.as_deref().map(str::trim).filter(|s| !s.is_empty());
                    let norm = normalize_tags_vec(tags)?;
                    let eff_tags = if let Some(nid) = clean {
                        self.staged_nodes
                            .get(nid)
                            .and_then(Option::as_ref)
                            .map_or(norm, |n| n.tags.clone())
                    } else {
                        norm
                    };
                    self.check_node_rbac(rbac, clean, &eff_tags, body, true)
                        .await?;
                }
                CommitOp::PatchNode { id, .. } => {
                    let nid = id.trim();
                    if let Some(Some(node)) = self.staged_nodes.get(nid) {
                        self.check_node_rbac(rbac, Some(nid), &node.tags, &node.body, true)
                            .await?;
                    }
                }
                CommitOp::DeleteNode { id, .. } => {
                    let nid = id.trim();
                    if let Some(Some(prev)) = self.prior_nodes.get(nid) {
                        self.check_node_rbac(rbac, Some(nid), &prev.tags, &prev.body, true)
                            .await?;
                    } else {
                        let delegated = is_delegated_scope_policy_write_async(
                            rbac,
                            self.scope_subject(),
                            nid,
                            self.sf,
                        )
                        .await?;
                        self.check_node_id_prefix_rbac(rbac, nid, &json!({}), delegated)?;
                    }
                }
                CommitOp::AddTags { id, .. } | CommitOp::RemoveTags { id, .. } => {
                    let nid = id.trim();
                    if let Some(Some(node)) = self.staged_nodes.get(nid) {
                        self.check_node_rbac(rbac, Some(nid), &node.tags, &node.body, true)
                            .await?;
                    }
                }
                CommitOp::EmitEvent { target, .. } => {
                    self.check_event_rbac(rbac, target.trim())?;
                }
                CommitOp::TablePut { table, pk, values, silent, .. } => {
                    self.check_table_rbac(
                        rbac,
                        table,
                        &sql_val_pk_str(pk),
                        Some(values),
                        *silent,
                        TableOpKind::Put,
                    )
                    .await?;
                }
                CommitOp::TablePatch { table, pk, fields, silent, .. } => {
                    self.check_table_rbac(
                        rbac,
                        table,
                        &sql_val_pk_str(pk),
                        Some(fields),
                        *silent,
                        TableOpKind::Patch,
                    )
                    .await?;
                }
                CommitOp::TableDelete { table, pk, silent, .. } => {
                    self.check_table_rbac(
                        rbac,
                        table,
                        &sql_val_pk_str(pk),
                        None,
                        *silent,
                        TableOpKind::Delete,
                    )
                    .await?;
                }
                CommitOp::PutEdge { .. } | CommitOp::DeleteEdge { .. } => {}
            }
        }
        Ok(())
    }

    async fn validate_guest_untrusted_ops(&self, rbac: &PolicyRbacDoc) -> Result<(), CommitError> {
        for op in self.ops {
            match op {
                CommitOp::PutNode { id, tags, body, .. } => {
                    let norm = normalize_tags_vec(tags)?;
                    let clean = id.as_deref().map(str::trim).filter(|s| !s.is_empty());
                    if !norm
                        .iter()
                        .any(|t| rbac.guest_write_allow_tags.contains(t))
                    {
                        return Err(deny(format!(
                            "untrusted/guest caller '{}' cannot write node",
                            self.subj.principal
                        )));
                    }
                    if let Some(nid) = clean {
                        if let Some(Some(prev)) = self.prior_nodes.get(nid) {
                            let same_owner = prev.owner == self.subj.principal;
                            let prev_guest_allowed = prev
                                .tags
                                .iter()
                                .any(|t| rbac.guest_write_allow_tags.contains(t));
                            if !same_owner || !prev_guest_allowed {
                                return Err(deny(format!(
                                    "untrusted/guest caller '{}' cannot overwrite node '{nid}'",
                                    self.subj.principal
                                )));
                            }
                        }
                    }
                    self.check_node_rbac(rbac, clean, &norm, body, true).await?;
                }
                CommitOp::TablePut { table, .. }
                | CommitOp::TablePatch { table, .. }
                | CommitOp::TableDelete { table, .. } => {
                    let low = table.trim().to_ascii_lowercase();
                    if !rbac
                        .guest_write_allow_tables
                        .iter()
                        .any(|t| t.eq_ignore_ascii_case(&low))
                    {
                        return Err(deny(format!(
                            "untrusted/guest caller '{}' cannot write table '{table}'",
                            self.subj.principal
                        )));
                    }
                }
                _ => {
                    return Err(deny(format!(
                        "untrusted/guest caller '{}' cannot perform commit op",
                        self.subj.principal
                    )));
                }
            }
        }
        Ok(())
    }

    async fn check_node_rbac(
        &self,
        rbac: &PolicyRbacDoc,
        nid: Option<&str>,
        tags: &[String],
        body: &Value,
        is_write: bool,
    ) -> Result<(), CommitError> {
        let prev_opt = nid.and_then(|id| self.prior_nodes.get(id).and_then(Option::as_ref));
        if let Some(prev) = prev_opt {
            check_prior_node_visible_for_write(&self.subj.principal, self.subj.role, prev)?;
        }
        let s_subj = self.scope_subject();
        let delegate_scope_policy = match (is_write, nid) {
            (true, Some(id)) => {
                is_delegated_scope_policy_write_async(rbac, s_subj, id, self.sf).await?
            }
            _ => false,
        };
        let party_mode = if !is_write {
            NodePartyMode::Read
        } else if delegate_scope_policy {
            NodePartyMode::WriteDelegatedScopePolicy
        } else {
            NodePartyMode::Write
        };
        check_node_party_prior_and_next(
            rbac,
            s_subj,
            nid,
            tags,
            body,
            prev_opt,
            party_mode,
        )?;
        if let Some(id) = nid {
            self.check_node_id_prefix_rbac(rbac, id, body, delegate_scope_policy)?;
            if let Some(acl_pfx) = rbac.scope_acl_node_prefix.as_deref() {
                if let Some(scope_id) = id.strip_prefix(acl_pfx) {
                    let party_ok = rbac
                        .scope_acl_manage_party
                        .as_ref()
                        .is_none_or(|pt| pt.allows(self.subj.is_human, Some(self.subj.role)));
                    let elev_ok = rbac
                        .acl_manage_elevation
                        .as_deref()
                        .is_some_and(|g| self.subj.has_elevation(g, Some(scope_id)));
                    let eval = eval_scope_access_async(
                        rbac,
                        s_subj,
                        scope_id,
                        ScopeOpKind::ManageAcl,
                        self.sf,
                    )
                    .await?;
                    if !party_ok || (!eval.allowed && !elev_ok) {
                        return Err(deny(format!(
                            "caller '{}' cannot modify scope ACL node '{id}'",
                            self.subj.principal
                        )));
                    }
                }
            }
            if let Some(epfx) = rbac.elevations_node_prefix.as_deref() {
                if id.starts_with(epfx)
                    && !rbac.node_id_prefix_rules.contains_key(epfx)
                    && self.subj.role < PolicyRole::Owner
                {
                    return Err(deny(format!(
                        "caller '{}' lacks role owner to modify elevation node '{id}'",
                        self.subj.principal
                    )));
                }
            }
        }
        for (kind, rule) in &rbac.node_kind_rules {
            if delegate_scope_policy && kind == "policy" {
                continue;
            }
            if tags.iter().any(|t| t == kind) {
                let min_role = if is_write {
                    rule.min_write_role
                } else {
                    rule.min_read_role
                };
                if let Some(req) = min_role {
                    let elev_ok = rule
                        .allowed_elevation
                        .as_deref()
                        .is_some_and(|g| self.subj.has_elevation(g, None));
                    let self_ok = rule.self_owned_human_allowed
                        && nid.is_some_and(|id| id == self.subj.principal);
                    if self.subj.role < req && !elev_ok && !self_ok {
                        return Err(deny(format!(
                            "caller '{}' lacks role {} for node kind '{kind}'",
                            self.subj.principal,
                            req.as_str()
                        )));
                    }
                }
                for br in &rule.body_field_prefix_min_roles {
                    if let Some(val) = body.get(&br.field).and_then(Value::as_str) {
                        if val.trim().starts_with(&br.prefix) && self.subj.role < br.min_role {
                            return Err(deny(format!(
                                "caller '{}' lacks role {} for {}.{}='{}'",
                                self.subj.principal,
                                br.min_role.as_str(),
                                kind,
                                br.field,
                                val
                            )));
                        }
                    }
                }
            }
        }
        self.check_scope_acls_for_write(rbac, nid, tags, body).await
    }

    fn check_node_id_prefix_rbac(
        &self,
        rbac: &PolicyRbacDoc,
        nid: &str,
        body: &Value,
        delegate_scope_policy: bool,
    ) -> Result<(), CommitError> {
        for (pfx, rule) in &rbac.node_id_prefix_rules {
            if delegate_scope_policy && pfx == "policy:" {
                continue;
            }
            if nid.starts_with(pfx.as_str()) {
                if let Some(req) = rule.min_write_role {
                    let elev_ok = rule
                        .allowed_elevation
                        .as_deref()
                        .is_some_and(|g| self.subj.has_elevation(g, None));
                    let self_ok = rule.self_owned_human_allowed && nid == self.subj.principal;
                    if self.subj.role < req && !elev_ok && !self_ok {
                        return Err(deny(format!(
                            "caller '{}' lacks role {} for node '{nid}'",
                            self.subj.principal,
                            req.as_str()
                        )));
                    }
                }
                for br in &rule.body_field_prefix_min_roles {
                    if let Some(val) = body.get(&br.field).and_then(Value::as_str) {
                        if val.trim().starts_with(&br.prefix) && self.subj.role < br.min_role {
                            return Err(deny(format!(
                                "caller '{}' lacks role {} for '{nid}' field '{}'",
                                self.subj.principal,
                                br.min_role.as_str(),
                                br.field
                            )));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    async fn check_scope_acls_for_write(
        &self,
        rbac: &PolicyRbacDoc,
        nid: Option<&str>,
        tags: &[String],
        body: &Value,
    ) -> Result<(), CommitError> {
        if !rbac.enforce_scope_acls {
            return Ok(());
        }
        let s_subj = self.scope_subject();
        let prev_scopes: std::collections::BTreeSet<String> = nid
            .and_then(|id| self.prior_nodes.get(id).and_then(Option::as_ref))
            .map(|prev| extract_node_scopes(rbac, nid, &prev.tags, &prev.body))
            .unwrap_or_default();
        for sc in &prev_scopes {
            let eval = eval_scope_access_async(rbac, s_subj, sc, ScopeOpKind::Write, self.sf).await?;
            if !eval.allowed {
                return Err(opaque_deny());
            }
        }
        let scopes = extract_node_scopes(rbac, nid, tags, body);
        for sc in &scopes {
            if prev_scopes.contains(sc) {
                continue;
            }
            let eval = eval_scope_access_async(rbac, s_subj, sc, ScopeOpKind::Write, self.sf).await?;
            if !eval.allowed {
                return Err(deny(format!("caller '{}' denied write to scope '{sc}'", self.subj.principal)));
            }
        }
        Ok(())
    }

    fn check_event_rbac(&self, rbac: &PolicyRbacDoc, target: &str) -> Result<(), CommitError> {
        for (pfx, rule) in &rbac.event_rules {
            if target.starts_with(pfx.as_str()) {
                let elev_ok = rule
                    .allowed_elevation
                    .as_deref()
                    .is_some_and(|g| self.subj.has_elevation(g, None));
                if self.subj.role < rule.min_role && !elev_ok {
                    return Err(deny(format!(
                        "caller '{}' lacks role {} to emit event '{target}'",
                        self.subj.principal,
                        rule.min_role.as_str()
                    )));
                }
                if let Some(ref check) = rule.require_atomic_table_op {
                    self.check_atomic_table_op(target, check)?;
                }
            }
        }
        Ok(())
    }

    fn check_atomic_table_op(
        &self,
        target: &str,
        check: &AtomicTableOpCheck,
    ) -> Result<(), CommitError> {
        let ok = self.ops.iter().any(|op| match op {
            CommitOp::TablePut { table, pk, values, .. }
                if table.trim().eq_ignore_ascii_case(&check.table) =>
            {
                let pk_s = sql_val_pk_str(pk);
                target.contains(&pk_s)
                    && values.get(&check.col).is_some_and(
                        |v| matches!(v, SqlVal::Text(s) if s.eq_ignore_ascii_case(&check.expected_value)),
                    )
            }
            CommitOp::TablePatch { table, pk, fields, .. }
                if table.trim().eq_ignore_ascii_case(&check.table) =>
            {
                let pk_s = sql_val_pk_str(pk);
                target.contains(&pk_s)
                    && fields.get(&check.col).is_some_and(
                        |v| matches!(v, SqlVal::Text(s) if s.eq_ignore_ascii_case(&check.expected_value)),
                    )
            }
            _ => false,
        });
        if !ok {
            return Err(deny(format!(
                "event '{target}' requires atomic update on table '{}' ({} = '{}')",
                check.table, check.col, check.expected_value
            )));
        }
        Ok(())
    }

    async fn check_table_rbac(
        &self,
        rbac: &PolicyRbacDoc,
        table: &str,
        pk: &str,
        cols: Option<&BTreeMap<String, SqlVal>>,
        silent: bool,
        kind: TableOpKind,
    ) -> Result<(), CommitError> {
        let low = table.trim().to_ascii_lowercase();
        let eq_tbl = |t: &Option<String>| {
            t.as_deref().is_some_and(|s| s.trim().eq_ignore_ascii_case(&low))
        };
        let is_scope_acl_tbl = eq_tbl(&rbac.scope_acl_table);
        let is_members_tbl = eq_tbl(&rbac.members_table);
        let is_elev_tbl = eq_tbl(&rbac.elevations_table);
        if (rbac.acl_tables.iter().any(|t| t.eq_ignore_ascii_case(&low))
            || is_scope_acl_tbl
            || is_members_tbl
            || is_elev_tbl)
            && silent
        {
            return Err(deny(format!(
                "silent writes are forbidden on security/ACL table '{table}'"
            )));
        }
        if is_scope_acl_tbl {
            let party_ok = rbac
                .scope_acl_manage_party
                .as_ref()
                .is_none_or(|pt| pt.allows(self.subj.is_human, Some(self.subj.role)));
            let elev_ok = rbac
                .acl_manage_elevation
                .as_deref()
                .is_some_and(|g| self.subj.has_elevation(g, Some(pk)));
            let eval = eval_scope_access_async(
                rbac,
                self.scope_subject(),
                pk,
                ScopeOpKind::ManageAcl,
                self.sf,
            )
            .await?;
            if !party_ok || (!eval.allowed && !elev_ok) {
                return Err(deny(format!(
                    "caller '{}' lacks role {} to modify ACL table '{table}'",
                    self.subj.principal,
                    rbac.acl_manage_min_role.as_str()
                )));
            }
        }
        let rule_opt = find_rbac_table_rule(&rbac.table_rules, table);
        if is_elev_tbl && rule_opt.is_none() && self.subj.role < PolicyRole::Owner {
            return Err(deny(format!(
                "caller '{}' lacks role owner to modify elevation table '{table}'",
                self.subj.principal
            )));
        }
        let Some(rule) = rule_opt else {
            if is_members_tbl {
                if self.subj.role < PolicyRole::Admin {
                    return Err(deny(format!(
                        "caller '{}' lacks role admin/owner to modify members table '{table}'",
                        self.subj.principal
                    )));
                }
                self.check_non_owner_role_cap(&low, pk, cols, kind, None, true).await?;
            }
            return Ok(());
        };
        if let Some(ref pt) = rule.write_party {
            if !pt.allows(self.subj.is_human, Some(self.subj.role)) {
                return Err(deny(format!(
                    "caller '{}' denied party write threshold on table '{table}'",
                    self.subj.principal
                )));
            }
        }
        if rule.silent_forbidden && silent {
            return Err(deny(format!("silent writes are forbidden on table '{table}'")));
        }
        if rule.append_only && kind != TableOpKind::Put {
            return Err(deny(format!("table '{table}' is append-only")));
        }
        if kind == TableOpKind::Put
            && (rule.allow_self_pending_insert || rule.create_only_self_owned_agent_allowed)
        {
            let create_only = self.preconditions.iter().any(|p| {
                matches!(p, Precondition::TableVersion { table: pt, pk: ppk, expected: 0 }
                    if pt.eq_ignore_ascii_case(table) && sql_val_pk_str(ppk) == pk)
            });
            let self_pending = rule.allow_self_pending_insert
                && cols.is_some_and(|m| {
                    m.get("status").and_then(sql_val_as_str) == Some("pending")
                        && m.get("principal").and_then(sql_val_as_str)
                            == Some(self.subj.principal.as_str())
                });
            let self_agent = rule.create_only_self_owned_agent_allowed
                && cols.is_some_and(|m| {
                    m.get("agent")
                        .and_then(sql_val_as_str)
                        .and_then(owned_agent_controller)
                        .is_some_and(|ctrl| ctrl == self.subj.principal)
                });
            if create_only && (self_pending || self_agent) {
                return Ok(());
            }
        }
        if let Some(min_w) = rule.write_min_role {
            if self.subj.role < min_w {
                return Err(deny(format!(
                    "caller '{}' lacks role {} to write table '{table}'",
                    self.subj.principal,
                    min_w.as_str()
                )));
            }
        }
        if !rule.immutable_cols.is_empty() && matches!(kind, TableOpKind::Put | TableOpKind::Patch) {
            if let Some(m) = cols {
                if let Some(existing) = read_table_row_state(self.sf, table, pk).await? {
                    for ic in &rule.immutable_cols {
                        let prev_val = existing.get(ic);
                        if kind == TableOpKind::Put {
                            if let Some(pv) = prev_val.filter(|v| !v.is_null()) {
                                let same = m.get(ic).is_some_and(|nv| sql_val_eq_json(nv, Some(pv)));
                                if !same {
                                    return Err(deny(format!(
                                        "cannot mutate or drop immutable column '{table}.{ic}'"
                                    )));
                                }
                            }
                        } else if let Some(next_val) = m.get(ic) {
                            if !sql_val_eq_json(next_val, prev_val) {
                                return Err(deny(format!(
                                    "cannot mutate immutable column '{table}.{ic}'"
                                )));
                            }
                        }
                    }
                }
            }
        }
        if !rule.status_gate_roles.is_empty() {
            if let Some(m) = cols {
                let scol = rule.status_col.as_deref().unwrap_or("status");
                if let Some(SqlVal::Text(st)) = m.get(scol) {
                    if let Some(&req_role) = rule.status_gate_roles.get(st.trim()) {
                        if self.subj.role < req_role {
                            return Err(deny(format!(
                                "caller '{}' lacks role {} to set {table}.{scol}='{st}'",
                                self.subj.principal,
                                req_role.as_str()
                            )));
                        }
                    }
                }
            }
        }
        self.check_non_owner_role_cap(&low, pk, cols, kind, Some(rule), is_members_tbl).await?;
        if rule.last_owner_guard {
            self.check_last_owner_guard(&low, rule, is_members_tbl).await?;
        }
        Ok(())
    }

    async fn check_non_owner_role_cap(
        &self,
        low: &str,
        pk: &str,
        cols: Option<&BTreeMap<String, SqlVal>>,
        kind: TableOpKind,
        rule: Option<&RbacTableRule>,
        is_members_tbl: bool,
    ) -> Result<(), CommitError> {
        let Some(max_role) = (match (self.subj.role < PolicyRole::Owner, is_members_tbl, rule) {
            (true, true, None) => Some(PolicyRole::Member),
            (true, true, Some(r)) => {
                Some(r.admin_max_role_value.map_or(PolicyRole::Admin, |m| m.min(PolicyRole::Admin)))
            }
            (true, false, Some(r)) => r.admin_max_role_value,
            _ => None,
        }) else {
            return Ok(());
        };
        let caller = &self.subj.principal;
        let rcol = rule.and_then(|r| r.role_col.as_deref()).unwrap_or("role");
        let next_raw = cols.and_then(|m| m.get(rcol)).map(sql_val_as_str);
        let req_put = is_members_tbl && kind == TableOpKind::Put;
        if let Some(p) = parse_role_col(next_raw, req_put, low, rcol)?.filter(|&r| r > max_role) {
            return Err(deny(format!(
                "caller '{caller}' cannot assign role '{}' above {} in '{low}'",
                p.as_str(),
                max_role.as_str()
            )));
        }
        let keys = match pk.trim() {
            "" => return Ok(()),
            t if t == pk => [Some(pk), None],
            t => [Some(pk), Some(t)],
        };
        for key in keys.into_iter().flatten() {
            if let Some(existing) = read_table_row_state(self.sf, low, key).await? {
                let cur_raw = existing.get(rcol).map(Value::as_str);
                if parse_role_col(cur_raw, is_members_tbl, low, rcol)?.is_some_and(|r| r > max_role)
                {
                    return Err(deny(format!(
                        "caller '{caller}' cannot modify higher-privileged row '{pk}' in '{low}'"
                    )));
                }
            }
        }
        Ok(())
    }

    async fn check_last_owner_guard(
        &self,
        low: &str,
        rule: &RbacTableRule,
        is_members_tbl: bool,
    ) -> Result<(), CommitError> {
        let rcol = rule.role_col.as_deref().unwrap_or("role");
        let scol = rule.status_col.as_deref().unwrap_or("status");
        let rows = read_table_scan_state(self.sf, low).await?;
        if rows.len() >= LAST_OWNER_SCAN_LIMIT {
            return Err(deny(format!(
                "table '{low}' exceeds bounded verification limit ({LAST_OWNER_SCAN_LIMIT})"
            )));
        }
        let is_owner = |v: Option<&str>| v.is_some_and(|s| s.trim().eq_ignore_ascii_case("owner"));
        let is_active = |v: Option<&str>| v.is_some_and(|s| member_status_is_active(s) == Ok(true));
        let row_state = |r: &Value| {
            (
                is_owner(r.get(rcol).and_then(Value::as_str)),
                is_active(r.get(scol).and_then(Value::as_str)),
            )
        };
        let is_active_owner = |k: &str, (o, a): (bool, bool)| {
            o && a
                && !k.is_empty()
                && (!is_members_tbl
                    || (is_human_principal(k) && !k.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)))
        };
        let mut initial: BTreeMap<String, (bool, bool)> = BTreeMap::new();
        for r in &rows {
            let pk_raw = r.get("principal").or_else(|| r.get("id")).and_then(Value::as_str);
            if let Some(row_pk) = opt_trimmed_str(pk_raw) {
                initial.insert(row_pk.to_string(), row_state(r));
            }
        }
        if !initial.iter().any(|(k, &st)| is_active_owner(k, st)) {
            return Ok(());
        }
        let mut states = initial.clone();
        let mut written: BTreeMap<String, (bool, bool)> = BTreeMap::new();
        let same_tbl = |ot: &str| ot.trim().eq_ignore_ascii_case(low);
        for op in self.ops {
            match op {
                CommitOp::TableDelete { table: ot, pk: opk, .. } if same_tbl(ot) => {
                    let k = sql_val_pk_str(opk).trim().to_string();
                    states.remove(&k);
                    written.remove(&k);
                }
                CommitOp::TablePut { table: ot, pk: opk, values, .. } if same_tbl(ot) => {
                    let k = sql_val_pk_str(opk).trim().to_string();
                    let st = (
                        is_owner(values.get(rcol).and_then(sql_val_as_str)),
                        is_active(values.get(scol).and_then(sql_val_as_str)),
                    );
                    states.insert(k.clone(), st);
                    written.insert(k, st);
                }
                CommitOp::TablePatch { table: ot, pk: opk, fields, .. } if same_tbl(ot) => {
                    let k = sql_val_pk_str(opk).trim().to_string();
                    let entry = states.get_mut(&k).ok_or_else(|| {
                        conflict(format!("row '{k}' in table '{low}' does not exist"))
                    })?;
                    let w = written.entry(k).or_insert((false, false));
                    if let Some(rv) = fields.get(rcol) {
                        entry.0 = is_owner(sql_val_as_str(rv));
                        w.0 = entry.0;
                    }
                    if let Some(sv) = fields.get(scol) {
                        entry.1 = is_active(sql_val_as_str(sv));
                        w.1 = entry.1;
                    }
                }
                _ => {}
            }
        }
        if !states.iter().any(|(k, &st)| is_active_owner(k, st)) {
            return Err(conflict(format!(
                "cannot demote or delete the last active owner in '{low}'"
            )));
        }
        let dropped = initial
            .iter()
            .any(|(k, &st)| is_active_owner(k, st) && states.get(k) != Some(&(true, true)));
        let wrote_full = written
            .iter()
            .any(|(k, &w)| is_active_owner(k, w) && states.get(k) == Some(&(true, true)));
        if dropped && !wrote_full {
            let (surv_pk, prev) = states
                .iter()
                .find_map(|(k, &st)| {
                    is_active_owner(k, st).then(|| initial.get(k)).flatten().map(|&p| (k, p))
                })
                .ok_or_else(|| conflict(format!("no surviving owner to pin in '{low}'")))?;
            let cur = read_table_row_state(self.sf, low, surv_pk).await?;
            if cur.as_ref().map(row_state) != Some(prev) {
                return Err(conflict(format!(
                    "surviving owner '{surv_pk}' in '{low}' changed concurrently"
                )));
            }
        }
        Ok(())
    }

    // --- 3. policy:graph_schema ---
    async fn validate_graph_schema(
        &self,
        gs: &super::model::PolicyGraphSchemaDoc,
    ) -> Result<(), CommitError> {
        super::model::check_deprecated_graph_writes(gs, self)?;
        let reg = &self.bundle.graph_schema_registry;
        for anon in &self.anon_nodes {
            for cgn in &self.bundle.compiled_graph_nodes {
                if anon.tags.iter().any(|t| t == cgn.schema.kind.as_str())
                    && (cgn.schema.id_prefix.is_some() || cgn.id_regex.is_some())
                    && !gs.warn_only
                {
                    return Err(invalid(format!(
                        "node kind '{}' requires an explicit id matching its id_prefix/id_regex",
                        cgn.schema.kind
                    )));
                }
            }
            if let Err(err) = validate_node_with_builtin_state(reg, None, None, &anon.tags, &anon.body) {
                if !gs.warn_only {
                    return Err(err);
                }
            }
        }
        for (nid, staged_opt) in &self.staged_nodes {
            let Some(node) = staged_opt.as_ref() else {
                continue;
            };
            let touched = self.ops.iter().any(|op| match op {
                CommitOp::PutNode { id: Some(id), .. } => id.trim() == nid,
                CommitOp::PatchNode { id, .. }
                | CommitOp::AddTags { id, .. }
                | CommitOp::RemoveTags { id, .. } => id.trim() == nid,
                _ => false,
            });
            if !touched {
                continue;
            }
            if is_policy_node_id(nid) && reg.node_schema("policy").is_none() {
                continue;
            }
            let prev_tags = self
                .prior_nodes
                .get(nid)
                .and_then(Option::as_ref)
                .map(|p| p.tags.as_slice());
            if let Err(err) = validate_node_with_builtin_state(
                reg,
                Some(nid.as_str()),
                prev_tags,
                &node.tags,
                &node.body,
            ) {
                if !gs.warn_only {
                    return Err(err);
                }
            }
            for cs in &self.bundle.compiled_graph_nodes {
                let matches_kind = node.has_tag(cs.schema.kind.as_str());
                let matches_pfx = cs
                    .schema
                    .id_prefix
                    .as_deref()
                    .is_some_and(|p| nid.starts_with(p));
                if !matches_kind && !matches_pfx {
                    continue;
                }
                if cs.schema.exempt_tags.iter().any(|t| node.has_tag(t)) {
                    continue;
                }
                if let Some(ref re) = cs.id_regex {
                    if !re.is_match(nid) && !gs.warn_only {
                        return Err(invalid(format!(
                            "node id '{nid}' does not match required pattern for kind '{}'",
                            cs.schema.kind.as_str()
                        )));
                    }
                }
                for rule in &cs.schema.field_equals_id_suffix {
                    let id_suffix = cs
                        .schema
                        .id_prefix
                        .as_deref()
                        .and_then(|p| nid.strip_prefix(p))
                        .or_else(|| {
                            nid.strip_prefix(&format!("{}:", cs.schema.kind.as_str()))
                        })
                        .or_else(|| nid.split_once(':').map(|(_, s)| s))
                        .unwrap_or(nid);
                    if let Some(val) = node.body.get(rule.field()).and_then(Value::as_str) {
                        let clean_val = val.trim();
                        let stripped = rule
                            .strip_prefix()
                            .and_then(|p| clean_val.strip_prefix(p))
                            .or_else(|| {
                                clean_val.strip_prefix(&format!("{}:", cs.schema.kind.as_str()))
                            })
                            .unwrap_or(clean_val);
                        if !stripped.eq_ignore_ascii_case(id_suffix) && !gs.warn_only {
                            return Err(invalid(format!(
                                "node '{nid}' field '{}' ('{val}') must match id suffix '{id_suffix}'",
                                rule.field()
                            )));
                        }
                    }
                }
            }
        }
        for (src, dst, kind) in &self.added_edges {
            match reg.validate_put_edge_schema(Some(kind.as_str()), kind) {
                Ok(Some(es)) if es.constrains_source() || es.constrains_target() => {
                    let src_node = self.staged_nodes.get(bare_node_id(src)).and_then(Option::as_ref);
                    let dst_id = dst.as_str();
                    let dst_node = self.staged_nodes.get(bare_node_id(&dst_id)).and_then(Option::as_ref);
                    if let Err(e) = es.validate_endpoints(
                        src,
                        src_node.map(|n| n.tags.as_slice()),
                        dst,
                        dst_node.map(|n| n.tags.as_slice()),
                    ) {
                        if !gs.warn_only {
                            return Err(CommitError::Validation(e));
                        }
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    if !gs.warn_only {
                        return Err(CommitError::Validation(e));
                    }
                }
            }
        }
        Ok(())
    }

    // --- 4. policy:table_rules ---
    async fn validate_table_rules(&self) -> Result<(), CommitError> {
        let tables = &self.bundle.table_rules.tables;
        for op in self.ops {
            let (table, pk, cols, kind) = match op {
                CommitOp::TablePut { table, pk, values, .. } => {
                    (table.as_str(), pk, Some(values), TableOpKind::Put)
                }
                CommitOp::TablePatch { table, pk, fields, .. } => {
                    (table.as_str(), pk, Some(fields), TableOpKind::Patch)
                }
                CommitOp::TableDelete { table, pk, .. } => {
                    (table.as_str(), pk, None, TableOpKind::Delete)
                }
                _ => continue,
            };
            let Some(rule) = find_table_rule(tables, table) else {
                continue;
            };
            if rule.reject_untrusted_provenance
                && self.subj.provenance == PolicyProvenance::UntrustedData
            {
                return Err(deny(format!(
                    "untrusted provenance cannot modify table '{table}'"
                )));
            }
            if let Some(ref allowed) = rule.allowed_ops {
                if !allowed.contains(&kind) {
                    return Err(invalid(format!(
                        "operation '{kind:?}' is forbidden on table '{table}'"
                    )));
                }
            }
            if let (Some(allowed_cols), Some(map)) = (&rule.allowed_columns, cols) {
                for c in map.keys() {
                    if !allowed_cols.contains(c) {
                        return Err(invalid(format!("unknown column '{c}' on table '{table}'")));
                    }
                }
            }
            let pk_str = sql_val_pk_str(pk);
            if let Some(ref pk_fmt) = rule.pk_format {
                self.check_table_pk_format(table, &pk_str, cols, pk_fmt)?;
            }
            if let Some(ref caller_col) = rule.caller_col {
                if !self.subj.is_store && self.subj.role < PolicyRole::Owner {
                    if let Some(map) = cols {
                        if let Some(SqlVal::Text(v)) = map.get(caller_col) {
                            if v.trim() != self.subj.principal {
                                return Err(deny(format!(
                                    "table '{table}' column '{caller_col}' must equal caller '{}'",
                                    self.subj.principal
                                )));
                            }
                        }
                    }
                }
            }
            if let Some(map) = cols {
                for col in &rule.non_negative_cols {
                    if let Some(val) = map.get(col) {
                        match val {
                            SqlVal::Int(n) if *n >= 0 => {}
                            SqlVal::Int(n) => {
                                return Err(invalid(format!(
                                    "column '{table}.{col}' must be non-negative, got {n}"
                                )));
                            }
                            _ => {
                                return Err(invalid(format!(
                                    "column '{table}.{col}' must be an integer"
                                )));
                            }
                        }
                    }
                }
                if !rule.monotonic_max_cols.is_empty() {
                    if let Some(existing) = read_table_row_state(self.sf, table, &pk_str).await? {
                        for col in &rule.monotonic_max_cols {
                            if let Some(SqlVal::Int(next_n)) = map.get(col) {
                                if let Some(prev_n) = existing.get(col).and_then(Value::as_i64) {
                                    if *next_n < prev_n {
                                        return Err(invalid(format!(
                                            "monotonic column '{table}.{col}' cannot regress ({next_n} < {prev_n})"
                                        )));
                                    }
                                }
                            }
                        }
                    }
                }
                for col in &rule.stamp_now_cols {
                    if let Some(val) = map.get(col) {
                        if !matches!(val, SqlVal::Int(n) if *n == self.ctx.server_now_ms) {
                            return Err(invalid(format!(
                                "column '{table}.{col}' must match server_now_ms={}",
                                self.ctx.server_now_ms
                            )));
                        }
                    }
                }
                for check in &rule.target_node_checks {
                    if let Some(SqlVal::Text(nid)) = map.get(&check.col) {
                        let target_node = self
                            .staged_nodes
                            .get(nid.trim())
                            .cloned()
                            .flatten()
                            .or(read_node_state(self.sf, nid).await?);
                        if check.must_exist && target_node.is_none() {
                            return Err(invalid(format!(
                                "table '{table}.{col}' references missing node '{nid}'",
                                col = check.col
                            )));
                        }
                        if let Some(ref tn) = target_node {
                            for req_tag in &check.required_tags {
                                if !tn.has_tag(req_tag) {
                                    return Err(invalid(format!(
                                        "target node '{}' missing required tag '{req_tag}'",
                                        tn.id
                                    )));
                                }
                            }
                            if let Some(rbac) = self.bundle.rbac.as_ref().filter(|r| r.enabled) {
                                if (check.check_scope_acl_read || check.check_scope_acl_write)
                                    && rbac.enforce_scope_acls
                                {
                                    for sc in extract_node_scopes(
                                        rbac,
                                        Some(&tn.id),
                                        &tn.tags,
                                        &tn.body,
                                    ) {
                                        let s_subj = self.scope_subject();
                                        if check.check_scope_acl_read {
                                            let eval = eval_scope_access_async(
                                                rbac,
                                                s_subj,
                                                &sc,
                                                ScopeOpKind::Read,
                                                self.sf,
                                            )
                                            .await?;
                                            if !eval.allowed {
                                                return Err(deny(format!(
                                                    "caller '{}' denied read access to scope '{sc}'",
                                                    self.subj.principal
                                                )));
                                            }
                                        }
                                        if check.check_scope_acl_write {
                                            let eval = eval_scope_access_async(
                                                rbac,
                                                s_subj,
                                                &sc,
                                                ScopeOpKind::Write,
                                                self.sf,
                                            )
                                            .await?;
                                            if !eval.allowed {
                                                return Err(deny(format!(
                                                    "caller '{}' denied write access to scope '{sc}'",
                                                    self.subj.principal
                                                )));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(ref scope_rule) = rule.acl_scope_col {
                    if let Some(SqlVal::Text(raw_sc)) = map.get(&scope_rule.col) {
                        let sc = scope_rule
                            .strip_prefix
                            .as_deref()
                            .and_then(|p| raw_sc.trim().strip_prefix(p))
                            .unwrap_or_else(|| raw_sc.trim());
                        if !sc.is_empty() {
                            if let Some(rbac) = self.bundle.rbac.as_ref().filter(|r| r.enabled) {
                                if rbac.enforce_scope_acls {
                                    let s_subj = self.scope_subject();
                                    if scope_rule.require_read {
                                        let eval = eval_scope_access_async(
                                            rbac,
                                            s_subj,
                                            sc,
                                            ScopeOpKind::Read,
                                            self.sf,
                                        )
                                        .await?;
                                        if !eval.allowed {
                                            return Err(deny(format!(
                                                "caller '{}' denied read scope '{sc}'",
                                                self.subj.principal
                                            )));
                                        }
                                    }
                                    if scope_rule.require_write {
                                        let eval = eval_scope_access_async(
                                            rbac,
                                            s_subj,
                                            sc,
                                            ScopeOpKind::Write,
                                            self.sf,
                                        )
                                        .await?;
                                        if !eval.allowed {
                                            return Err(deny(format!(
                                                "caller '{}' denied write scope '{sc}'",
                                                self.subj.principal
                                            )));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                for fk in &rule.fk_lookups {
                    if let Some(val) = map.get(&fk.col) {
                        let fk_pk = sql_val_pk_str(val);
                        let row = read_table_row_state(self.sf, &fk.target_table, &fk_pk)
                            .await?
                            .ok_or_else(|| {
                                invalid(format!(
                                    "table '{table}.{}' references missing row '{fk_pk}' in '{}'",
                                    fk.col, fk.target_table
                                ))
                            })?;
                        if let (Some(ac), Some(av)) = (&fk.active_col, &fk.active_val) {
                            if !sql_val_eq_json(av, row.get(ac)) {
                                return Err(invalid(format!(
                                    "foreign row '{}.{}' is not active",
                                    fk.target_table, fk_pk
                                )));
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn check_table_pk_format(
        &self,
        table: &str,
        pk_str: &str,
        cols: Option<&BTreeMap<String, SqlVal>>,
        fmt: &TablePkFormat,
    ) -> Result<(), CommitError> {
        match fmt {
            TablePkFormat::SelfLengthPrefixed {
                prefix,
                principal_col,
                scope_col,
                id_col,
                max_scope_bytes,
            } => {
                let rest = pk_str.strip_prefix(prefix.as_str()).ok_or_else(|| {
                    invalid(format!("table '{table}' pk must start with '{prefix}'"))
                })?;
                let (len_s, after_len) = rest.split_once(':').ok_or_else(|| {
                    invalid(format!("table '{table}' pk '{pk_str}' has invalid length prefix"))
                })?;
                let p_len: usize = len_s.parse().map_err(|_| {
                    invalid(format!("table '{table}' pk '{pk_str}' has non-numeric length"))
                })?;
                if p_len == 0
                    || !after_len.is_char_boundary(p_len)
                    || len_s != p_len.to_string()
                {
                    return Err(invalid(format!(
                        "table '{table}' pk '{pk_str}' has invalid principal length"
                    )));
                }
                let (principal, after_p) = after_len.split_at(p_len);
                let scope_key = after_p.strip_prefix(':').ok_or_else(|| {
                    invalid(format!("table '{table}' pk '{pk_str}' missing scope segment"))
                })?;
                if scope_key.is_empty()
                    || max_scope_bytes.is_some_and(|m| scope_key.len() > m)
                {
                    return Err(invalid(format!(
                        "table '{table}' scope '{scope_key}' is empty or too long"
                    )));
                }
                if !self.subj.is_store
                    && self.subj.role < PolicyRole::Owner
                    && principal != self.subj.principal
                {
                    return Err(deny(format!(
                        "caller '{}' cannot modify self-pk row owned by '{principal}'",
                        self.subj.principal
                    )));
                }
                if let Some(map) = cols {
                    if let Some(pc) = principal_col {
                        if let Some(SqlVal::Text(v)) = map.get(pc) {
                            if v.trim() != principal {
                                return Err(invalid(format!(
                                    "table '{table}.{pc}' must match pk principal '{principal}'"
                                )));
                            }
                        }
                    }
                    if let Some(sc) = scope_col {
                        if let Some(SqlVal::Text(v)) = map.get(sc) {
                            if v.trim() != scope_key {
                                return Err(invalid(format!(
                                    "table '{table}.{sc}' must match pk scope '{scope_key}'"
                                )));
                            }
                        }
                    }
                    if let Some(ic) = id_col {
                        if let Some(SqlVal::Text(v)) = map.get(ic) {
                            if v != pk_str {
                                return Err(invalid(format!(
                                    "table '{table}.{ic}' must match pk '{pk_str}'"
                                )));
                            }
                        }
                    }
                }
            }
            TablePkFormat::CompositeDelimited { delimiter, parts } => {
                let segs: Vec<&str> = pk_str.split(delimiter.as_str()).collect();
                if segs.len() < parts.len() {
                    return Err(invalid(format!(
                        "table '{table}' pk '{pk_str}' does not match composite format"
                    )));
                }
                for (idx, part) in parts.iter().enumerate() {
                    let seg = segs[idx].trim();
                    if seg.is_empty() {
                        return Err(invalid(format!(
                            "table '{table}' pk segment '{}' cannot be empty",
                            part.col
                        )));
                    }
                    if part.kind == PkPartKind::Caller
                        && !self.subj.is_store
                        && self.subj.role < PolicyRole::Owner
                        && seg != self.subj.principal
                    {
                        return Err(deny(format!(
                            "caller '{}' cannot modify row for '{}'",
                            self.subj.principal, seg
                        )));
                    }
                    if let Some(map) = cols {
                        if let Some(v) = map.get(&part.col) {
                            if sql_val_pk_str(v).trim() != seg {
                                return Err(invalid(format!(
                                    "table '{table}.{}' must match pk segment '{seg}'",
                                    part.col
                                )));
                            }
                        }
                    }
                }
            }
            TablePkFormat::CallerSelf => {
                if !self.subj.is_store
                    && self.subj.role < PolicyRole::Owner
                    && pk_str != self.subj.principal
                {
                    return Err(deny(format!(
                        "caller '{}' cannot modify self-pk row '{pk_str}' in '{table}'",
                        self.subj.principal
                    )));
                }
            }
        }
        Ok(())
    }

    // --- 5. policy:tag_rules ---
    fn validate_tag_rules(&self) -> Result<(), CommitError> {
        for (nid, staged_opt) in &self.staged_nodes {
            let Some(node) = staged_opt.as_ref() else {
                continue;
            };
            let prev_tags: BTreeSet<String> = self
                .prior_nodes
                .get(nid)
                .and_then(Option::as_ref)
                .map(|p| p.tags.iter().cloned().collect())
                .unwrap_or_default();
            let next_tags: BTreeSet<String> = node.tags.iter().cloned().collect();
            for ctr in &self.bundle.tag_rules {
                self.check_tag_rule_on_node(nid, &prev_tags, &next_tags, ctr)?;
            }
        }
        let empty_prev = BTreeSet::new();
        for (idx, anon) in self.anon_nodes.iter().enumerate() {
            let label = format!("<anonymous#{idx}>");
            let next_tags: BTreeSet<String> = anon.tags.iter().cloned().collect();
            for ctr in &self.bundle.tag_rules {
                self.check_tag_rule_on_node(&label, &empty_prev, &next_tags, ctr)?;
            }
        }
        Ok(())
    }

    fn check_tag_rule_on_node(
        &self,
        nid: &str,
        prev_tags: &BTreeSet<String>,
        next_tags: &BTreeSet<String>,
        ctr: &CompiledTagRule,
    ) -> Result<(), CommitError> {
        let r = &ctr.rule;
        if !r.applies_to_kinds.is_empty()
            && !r.applies_to_kinds.iter().any(|k| next_tags.contains(k))
        {
            return Ok(());
        }
        if r.exclude_kinds.iter().any(|k| next_tags.contains(k)) {
            return Ok(());
        }
        let matching: Vec<&String> = next_tags
            .iter()
            .filter(|t| t.starts_with(r.prefix.as_str()))
            .collect();
        if let Some(max) = r.max_per_node {
            if matching.len() > max {
                return Err(invalid(format!(
                    "node '{nid}' has {} tags with prefix '{}' (max {max})",
                    matching.len(),
                    r.prefix
                )));
            }
        }
        for tag in &matching {
            let suffix = &tag[r.prefix.len()..];
            if r.single_segment_suffix && suffix.contains(':') {
                return Err(invalid(format!(
                    "tag '{tag}' on '{nid}' must have single-segment suffix"
                )));
            }
            if let Some(ref re) = ctr.syntax_regex {
                if !re.is_match(tag) {
                    return Err(invalid(format!(
                        "tag '{tag}' on '{nid}' does not match required syntax"
                    )));
                }
            }
        }
        let delta_tags: Vec<&String> = next_tags
            .symmetric_difference(prev_tags)
            .filter(|t| t.starts_with(r.prefix.as_str()))
            .collect();
        for tag in delta_tags {
            if r.reject_provenance.contains(&self.subj.provenance) {
                return Err(deny(format!(
                    "provenance '{:?}' cannot modify tag '{tag}' on '{nid}'",
                    self.subj.provenance
                )));
            }
            if let Some(min_prov) = r.provenance_min_for_human_target {
                let hp = r.human_target_prefix.as_deref().unwrap_or("human:");
                let suffix = &tag[r.prefix.len()..];
                if suffix.starts_with(hp) {
                    let self_ok = r.allow_self_human_target && suffix == self.subj.principal;
                    if !self_ok && self.subj.provenance < min_prov {
                        return Err(deny(format!(
                            "caller '{}' lacks provenance {:?} to modify human-targeted tag '{tag}'",
                            self.subj.principal, min_prov
                        )));
                    }
                }
            }
        }
        Ok(())
    }

    // --- 6. policy:node_rules ---
    async fn validate_node_rules(&self) -> Result<(), CommitError> {
        for (nid, staged_opt) in &self.staged_nodes {
            let Some(node) = staged_opt.as_ref() else {
                continue;
            };
            let touched = self.ops.iter().any(|op| match op {
                CommitOp::PutNode { id: Some(id), .. } => id.trim() == nid,
                CommitOp::PatchNode { id, .. }
                | CommitOp::AddTags { id, .. }
                | CommitOp::RemoveTags { id, .. } => id.trim() == nid,
                _ => false,
            });
            if !touched {
                continue;
            }
            let prev = self.prior_nodes.get(nid).and_then(Option::as_ref);
            for cnr in &self.bundle.node_rules {
                if node_matches_selector(nid, &node.tags, &cnr.rule.selector) {
                    self.check_node_rule(nid, None, prev, node, cnr).await?;
                }
            }
        }
        for (idx, anon) in self.anon_nodes.iter().enumerate() {
            let label = format!("<anonymous#{idx}>");
            for cnr in &self.bundle.node_rules {
                if node_matches_selector("", &anon.tags, &cnr.rule.selector) {
                    self.check_node_rule(&label, Some(idx), None, anon, cnr)
                        .await?;
                }
            }
        }
        Ok(())
    }

    async fn check_node_rule(
        &self,
        nid: &str,
        anon_idx: Option<usize>,
        prev: Option<&Node>,
        node: &Node,
        cnr: &CompiledNodeRule,
    ) -> Result<(), CommitError> {
        let r = &cnr.rule;
        if r.reject_provenance.contains(&self.subj.provenance) {
            return Err(deny(format!(
                "provenance '{:?}' cannot modify node '{nid}'",
                self.subj.provenance
            )));
        }
        for f in &r.human_only_fields {
            if !self.subj.is_human && !self.subj.is_store {
                let changed = match prev {
                    Some(p) => p.body.get(f) != node.body.get(f),
                    None => node.body.get(f).is_some_and(|v| !v.is_null()),
                };
                if changed {
                    return Err(deny(format!(
                        "non-human caller '{}' cannot set human-only field '{f}' on '{nid}'",
                        self.subj.principal
                    )));
                }
            }
        }
        if !r.human_only_tag_values.is_empty() && !self.subj.is_human && !self.subj.is_store {
            let prev_tags: BTreeSet<&str> = prev
                .map(|p| p.tags.iter().map(String::as_str).collect())
                .unwrap_or_default();
            let next_tags: BTreeSet<&str> = node.tags.iter().map(String::as_str).collect();
            for tag in prev_tags.symmetric_difference(&next_tags) {
                if r.human_only_tag_values.iter().any(|pat| {
                    if pat.ends_with(':') {
                        tag.starts_with(pat.as_str())
                    } else {
                        *tag == pat.as_str()
                    }
                }) {
                    return Err(deny(format!(
                        "non-human caller '{}' cannot modify human-only tag '{tag}' on '{nid}'",
                        self.subj.principal
                    )));
                }
            }
        }
        if let Some(max_bytes) = r.max_body_bytes {
            let sz = serde_json::to_vec(&node.body).map_or(usize::MAX, |v| v.len());
            if sz > max_bytes {
                return Err(invalid(format!(
                    "node '{nid}' body size {sz} exceeds max_body_bytes {max_bytes}"
                )));
            }
        }
        if r.forbid_proto_keys {
            check_forbid_proto_keys(nid, &node.body)?;
        }
        for (f, &min_role) in &r.role_gated_fields {
            let changed = match prev {
                Some(p) => p.body.get(f) != node.body.get(f),
                None => node.body.get(f).is_some_and(|v| !v.is_null()),
            };
            if changed && self.subj.role < min_role {
                return Err(deny(format!(
                    "caller '{}' lacks role {} for field '{f}' on '{nid}'",
                    self.subj.principal,
                    min_role.as_str()
                )));
            }
        }
        for (tag, &min_role) in &r.role_gated_tags {
            let had = prev.is_some_and(|p| p.has_tag(tag));
            let has = node.has_tag(tag);
            if has != had && self.subj.role < min_role {
                return Err(deny(format!(
                    "caller '{}' lacks role {} for tag '{tag}' on '{nid}'",
                    self.subj.principal,
                    min_role.as_str()
                )));
            }
        }
        if let Some(ref rgk) = r.role_gated_kinds {
            let kind_val = node
                .body
                .get(&rgk.field)
                .and_then(Value::as_str)
                .or_else(|| {
                    rgk.fallback_field
                        .as_deref()
                        .and_then(|ff| node.body.get(ff).and_then(Value::as_str))
                })
                .map(str::trim);
            if let Some(kv) = kind_val {
                if let Some(&req_role) = rgk.roles.get(kv) {
                    let prev_kind = prev.and_then(|p| {
                        p.body
                            .get(&rgk.field)
                            .and_then(Value::as_str)
                            .or_else(|| {
                                rgk.fallback_field
                                    .as_deref()
                                    .and_then(|ff| p.body.get(ff).and_then(Value::as_str))
                            })
                            .map(str::trim)
                    });
                    let kind_changed = prev_kind != Some(kv);
                    let on_create = (prev.is_none() || kind_changed) && rgk.check_on_create;
                    let on_resolve = rgk.check_on_resolve
                        && rgk.resolve_tags.iter().any(|t| {
                            node.has_tag(t) && !prev.is_some_and(|p| p.has_tag(t))
                        });
                    if (on_create || on_resolve)
                        && self.subj.role < req_role
                        && !self.subj.has_elevation_for_kind(kv)
                    {
                        return Err(deny(format!(
                            "caller '{}' lacks role {} for {}='{kv}' on '{nid}'",
                            self.subj.principal,
                            req_role.as_str(),
                            rgk.field
                        )));
                    }
                }
            }
        }
        for ft in &r.forbid_tags {
            if node.has_tag(ft) {
                return Err(invalid(format!("forbidden tag '{ft}' on '{nid}'")));
            }
        }
        for fp in &r.forbid_tag_prefixes {
            if node.tags.iter().any(|t| t.starts_with(fp.as_str())) {
                return Err(invalid(format!(
                    "forbidden tag prefix '{fp}' on '{nid}'"
                )));
            }
        }
        if let Some(ref fr) = r.forbid_regex_fields {
            for bf in &fr.forbid_bool_true_fields {
                if node.body.get(bf).and_then(Value::as_bool) == Some(true) {
                    return Err(invalid(format!(
                        "forbidden field '{bf}=true' on '{nid}'"
                    )));
                }
            }
            if !cnr.forbid_patterns.is_empty() {
                check_forbidden_regex_on_body(nid, &node.body, fr, &cnr.forbid_patterns)?;
            }
        }
        if let Some(p) = prev {
            for (field, ordered) in &r.monotonic_min_enum {
                let p_idx = p
                    .body
                    .get(field)
                    .and_then(Value::as_str)
                    .and_then(|s| ordered.iter().position(|v| v.eq_ignore_ascii_case(s)));
                let n_idx = node
                    .body
                    .get(field)
                    .and_then(Value::as_str)
                    .and_then(|s| ordered.iter().position(|v| v.eq_ignore_ascii_case(s)));
                if let Some(pi) = p_idx {
                    match n_idx {
                        Some(ni) if ni < pi => {
                            return Err(invalid(format!(
                                "monotonic enum field '{field}' on '{nid}' cannot regress"
                            )));
                        }
                        None => {
                            return Err(invalid(format!(
                                "monotonic enum field '{field}' on '{nid}' cannot be cleared or invalidated"
                            )));
                        }
                        Some(_) => {}
                    }
                }
            }
            for f in &r.monotonic_false_only_fields {
                if p.body.get(f).and_then(Value::as_bool) == Some(false)
                    && node.body.get(f).and_then(Value::as_bool) != Some(false)
                {
                    return Err(invalid(format!(
                        "field '{f}' on '{nid}' is monotonic false-only and cannot be cleared or flipped back to true"
                    )));
                }
            }
            for f in &r.monotonic_max_fields {
                if let Some(pv) = p.body.get(f).filter(|v| v.is_number()) {
                    let ok = match node.body.get(f) {
                        Some(nv) => json_number_ge(nv, pv),
                        None => false,
                    };
                    if !ok {
                        return Err(invalid(format!(
                            "monotonic_max field '{f}' on '{nid}' cannot decrease or be cleared"
                        )));
                    }
                }
            }
            if !self.subj.is_human && !self.subj.is_store {
                for f in &r.immutable_fields_for_non_human {
                    if p.body.get(f) != node.body.get(f) {
                        return Err(deny(format!(
                            "non-human caller '{}' cannot modify immutable field '{f}' on '{nid}'",
                            self.subj.principal
                        )));
                    }
                }
            }
        }
        if let Some(ref sff) = r.schema_from_field {
            let active = sff.require_when_tags.is_empty()
                || sff.require_when_tags.iter().any(|t| node.has_tag(t));
            if active {
                if let Some(schema_val) = node.body.get(&sff.schema_field).filter(|v| !v.is_null()) {
                    let must_have_target = sff
                        .target_must_be_present_when_tags
                        .iter()
                        .any(|t| node.has_tag(t));
                    match node.body.get(&sff.target_field).filter(|v| !v.is_null()) {
                        Some(target_val) => {
                            validate_json_schema(schema_val, target_val).map_err(|e| {
                                invalid(format!(
                                    "node '{nid}' field '{}' failed dynamic schema '{}': {e}",
                                    sff.target_field, sff.schema_field
                                ))
                            })?;
                        }
                        None if must_have_target => {
                            return Err(invalid(format!(
                                "node '{nid}' requires '{}' matching '{}'",
                                sff.target_field, sff.schema_field
                            )));
                        }
                        None => {}
                    }
                }
            }
        }
        if let Some(ref js) = r.json_schema {
            validate_json_schema(js, &node.body)
                .map_err(|e| invalid(format!("node '{nid}' failed node_rules json_schema: {e}")))?;
        }
        if let Some(ref lr) = r.unique_active_lock {
            self.check_unique_active_lock(nid, anon_idx, node, cnr, lr).await?;
        }
        if let Some(ref fse) = r.forbid_self_exempt {
            let added_exempt = fse
                .exempt_tags
                .iter()
                .any(|t| node.has_tag(t) && !prev.is_some_and(|p| p.has_tag(t)));
            let set_false = fse.exempt_bool_false_fields.iter().any(|f| {
                node.body.get(f).and_then(Value::as_bool) == Some(false)
                    && prev.and_then(|p| p.body.get(f)).and_then(Value::as_bool) != Some(false)
            });
            if added_exempt || set_false {
                let is_self = node.owner == self.subj.principal
                    || node
                        .body
                        .get("owner")
                        .and_then(Value::as_str)
                        .is_some_and(|o| o == self.subj.principal);
                if self.subj.role < fse.min_exempt_role || (is_self && !self.subj.is_store) {
                    return Err(deny(format!(
                        "caller '{}' cannot self-exempt node '{nid}'",
                        self.subj.principal
                    )));
                }
            }
        }
        Ok(())
    }

    async fn check_unique_active_lock(
        &self,
        nid: &str,
        anon_idx: Option<usize>,
        node: &Node,
        cnr: &CompiledNodeRule,
        lr: &super::model::UniqueActiveLockRule,
    ) -> Result<(), CommitError> {
        let paths = extract_lock_paths(&node.body, &lr.paths_field, lr.path_field.as_deref());
        validate_lock_globs(nid, &paths).map_err(invalid)?;
        let active_now = is_lock_active(&node.body, &node.tags, lr, self.ctx.server_now_ms);
        if !active_now {
            return Ok(());
        }
        let my_mode = node
            .body
            .get(&lr.mode_field)
            .and_then(Value::as_str)
            .unwrap_or("exclusive");
        let my_shared = my_mode.eq_ignore_ascii_case("shared") || my_mode.eq_ignore_ascii_case("read");
        let tag_queries: Vec<&str> = if cnr.rule.selector.kinds.is_empty() {
            vec!["lock"]
        } else {
            cnr.rule.selector.kinds.iter().map(String::as_str).collect()
        };
        let mut peers_by_id: BTreeMap<String, Node> = BTreeMap::new();
        for tag_query in tag_queries {
            for peer in read_nodes_by_tag_state(self.sf, tag_query).await? {
                peers_by_id.entry(peer.id.clone()).or_insert(peer);
            }
        }
        let mut candidates: Vec<(String, Node)> = Vec::new();
        let mut seen_named: BTreeSet<String> = BTreeSet::new();
        for (pid, peer) in peers_by_id {
            if anon_idx.is_none() && pid == nid {
                continue;
            }
            if self.staged_nodes.get(&pid).is_some_and(Option::is_none) {
                continue;
            }
            let effective = self
                .staged_nodes
                .get(&pid)
                .and_then(Option::as_ref)
                .unwrap_or(&peer)
                .clone();
            seen_named.insert(pid.clone());
            candidates.push((pid, effective));
        }
        for (pid, staged_opt) in &self.staged_nodes {
            if (anon_idx.is_none() && pid == nid) || seen_named.contains(pid) {
                continue;
            }
            if let Some(sn) = staged_opt.as_ref() {
                if node_matches_selector(pid, &sn.tags, &cnr.rule.selector) {
                    seen_named.insert(pid.clone());
                    candidates.push((pid.clone(), sn.clone()));
                }
            }
        }
        for (idx, anon) in self.anon_nodes.iter().enumerate() {
            if anon_idx == Some(idx) {
                continue;
            }
            if node_matches_selector("", &anon.tags, &cnr.rule.selector) {
                candidates.push((format!("<anonymous#{idx}>"), anon.clone()));
            }
        }
        for (peer_label, effective) in candidates {
            if !is_lock_active(&effective.body, &effective.tags, lr, self.ctx.server_now_ms) {
                continue;
            }
            let peer_mode = effective
                .body
                .get(&lr.mode_field)
                .and_then(Value::as_str)
                .unwrap_or("exclusive");
            let peer_shared =
                peer_mode.eq_ignore_ascii_case("shared") || peer_mode.eq_ignore_ascii_case("read");
            if my_shared && peer_shared {
                continue;
            }
            let peer_paths =
                extract_lock_paths(&effective.body, &lr.paths_field, lr.path_field.as_deref());
            for a in &paths {
                for b in &peer_paths {
                    if patterns_overlap(a, b) {
                        return Err(conflict(format!(
                            "lock '{nid}' path '{a}' conflicts with active lock '{peer_label}' path '{b}'"
                        )));
                    }
                }
            }
        }
        Ok(())
    }

    // --- 7. policy:edge_rules ---
    async fn validate_edge_rules(&self) -> Result<(), CommitError> {
        for (src, dst, kind) in &self.added_edges {
            let Some(rule) = self.bundle.edge_rules.rules.get(kind) else {
                continue;
            };
            self.check_put_edge_rule(src, dst, kind, rule).await?;
        }
        Ok(())
    }

    async fn check_put_edge_rule(
        &self,
        src: &str,
        dst: &Handle,
        kind: &str,
        rule: &EdgePolicyRule,
    ) -> Result<(), CommitError> {
        if rule.src_must_equal_caller && !self.subj.is_store && src != self.subj.principal {
            return Err(deny(format!(
                "edge '{kind}' requires src == caller '{}', got '{src}'",
                self.subj.principal
            )));
        }
        let dst_handle = dst.as_str();
        let dst_bare = bare_node_id(&dst_handle);
        let src_bare = bare_node_id(src);
        let src_node = self.staged_nodes.get(src_bare).and_then(Option::as_ref);
        let dst_node = self.staged_nodes.get(dst_bare).and_then(Option::as_ref);
        if rule.require_src_exists && src_node.is_none() {
            return Err(invalid(format!("edge '{kind}' missing source '{src}'")));
        }
        if rule.require_dst_exists && dst_node.is_none() {
            return Err(invalid(format!("edge '{kind}' missing target '{dst_bare}'")));
        }

        if rule.forbid_self_target_owner {
            if let Some(dn) = dst_node {
                let mut owners = BTreeSet::new();
                if !dn.owner.trim().is_empty() {
                    owners.insert(dn.owner.trim().to_string());
                }
                for f in &rule.owner_fields {
                    if let Some(s) = dn.body.get(f).and_then(Value::as_str) {
                        if !s.trim().is_empty() {
                            owners.insert(s.trim().to_string());
                        }
                    }
                }
                if !self.subj.is_store
                    && (owners.contains(&self.subj.principal)
                        || owners.contains(src)
                        || self
                            .subj
                            .controller
                            .as_ref()
                            .is_some_and(|c| owners.contains(c)))
                {
                    return Err(deny(format!(
                        "caller '{}' cannot create edge '{kind}' on own/authored target '{dst_bare}'",
                        self.subj.principal
                    )));
                }
                if !rule.implementer_edge_kinds.is_empty() {
                    let incoming = read_edges_state(self.sf, None, Some(&dst_handle), None).await?;
                    for ek in &rule.implementer_edge_kinds {
                        let is_impl = incoming.iter().any(|e| {
                            e.kind == *ek
                                && (e.src == self.subj.principal || e.src == src)
                        }) || self.added_edges.iter().any(|(s, d, k)| {
                            k == ek && d == dst && (s == &self.subj.principal || s == src)
                        });
                        if is_impl && !self.subj.is_store {
                            return Err(deny(format!(
                                "implementer '{}' cannot create edge '{kind}' on '{dst_bare}'",
                                self.subj.principal
                            )));
                        }
                    }
                }
            }
        }

        if rule.check_controller_conflict && !self.subj.is_store {
            check_edge_controller_conflict_async(
                self.sf,
                &self.subj.principal,
                self.subj.controller.as_deref(),
                dst_node,
                dst_bare,
                kind,
                self.ops,
            )
            .await?;
        }

        if !rule.mutually_exclusive_with.is_empty() {
            let existing = read_edges_state(self.sf, Some(src), Some(&dst_handle), None).await?;
            for other_k in &rule.mutually_exclusive_with {
                let in_db = existing.iter().any(|e| e.kind == *other_k)
                    && !self.deleted_edges.iter().any(|(s, d, k)| s == src && d == dst && k == other_k);
                let added = self.added_edges.iter().any(|(s, d, k)| s == src && d == dst && k == other_k);
                if in_db || added {
                    return Err(conflict(format!("edge '{kind}' conflicts with '{other_k}' on '{src}'->'{dst_bare}'")));
                }
            }
        }
        if let Some(ref acy) = rule.acyclic {
            self.check_edge_acyclic(src_bare, dst_bare, kind, acy).await?
        }
        if let Some(ref fdp) = rule.forbid_dst_prefixes_when_src_tags {
            let src_loaded = match src_node {
                Some(n) => Some(n.clone()),
                None => read_node_state(self.sf, src_bare).await?,
            };
            check_forbid_dst_prefixes(fdp, src_loaded.as_ref(), src_bare, dst_bare, kind)?;
        }
        Ok(())
    }

    async fn check_edge_acyclic(
        &self,
        src_bare: &str,
        dst_bare: &str,
        kind: &str,
        acy: &AcyclicEdgeRule,
    ) -> Result<(), CommitError> {
        if src_bare == dst_bare {
            return Err(invalid(format!(
                "self-referential edge '{kind}' on '{src_bare}' creates a cycle"
            )));
        }
        let mut queue: VecDeque<(String, usize)> = VecDeque::new();
        let mut visited: BTreeSet<String> = BTreeSet::new();
        queue.push_back((dst_bare.to_string(), 0));
        visited.insert(dst_bare.to_string());

        while let Some((cur, depth)) = queue.pop_front() {
            if depth >= acy.max_depth || visited.len() >= acy.max_visited {
                return Err(invalid(format!(
                    "acyclic check for edge '{kind}' exceeded bounded traversal limit"
                )));
            }
            let out = read_edges_state(self.sf, Some(&cur), None, Some(kind)).await?;
            for e in out {
                if self
                    .deleted_edges
                    .iter()
                    .any(|(s, d, k)| s == &e.src && d.as_str() == e.dst && k == &e.kind)
                {
                    continue;
                }
                let nxt = bare_node_id(&e.dst);
                if nxt == src_bare {
                    return Err(invalid(format!(
                        "edge '{kind}' from '{src_bare}' to '{dst_bare}' introduces a cycle"
                    )));
                }
                if visited.insert(nxt.to_string()) {
                    queue.push_back((nxt.to_string(), depth + 1));
                }
            }
            for (s, d, k) in &self.added_edges {
                if k == kind && bare_node_id(s) == cur {
                    let ds = d.as_str();
                    let nxt = bare_node_id(&ds);
                    if nxt == src_bare {
                        return Err(invalid(format!(
                            "edge '{kind}' from '{src_bare}' to '{dst_bare}' introduces a cycle"
                        )));
                    }
                    if visited.insert(nxt.to_string()) {
                        queue.push_back((nxt.to_string(), depth + 1));
                    }
                }
            }
            for rk in &acy.reverse_kinds {
                let inc = read_edges_state(self.sf, None, Some(&cur), Some(rk)).await?;
                for e in inc {
                    if self
                        .deleted_edges
                        .iter()
                        .any(|(s, d, k)| s == &e.src && d.as_str() == e.dst && k == &e.kind)
                    {
                        continue;
                    }
                    let sb = bare_node_id(&e.src);
                    if sb == src_bare {
                        return Err(invalid(format!(
                            "edge '{kind}' from '{src_bare}' to '{dst_bare}' introduces a cycle via '{rk}'"
                        )));
                    }
                    if visited.insert(sb.to_string()) {
                        queue.push_back((sb.to_string(), depth + 1));
                    }
                }
                for (s, d, k) in &self.added_edges {
                    let ds = d.as_str();
                    if k == rk && bare_node_id(&ds) == cur {
                        let sb = bare_node_id(s);
                        if sb == src_bare {
                            return Err(invalid(format!(
                                "edge '{kind}' from '{src_bare}' to '{dst_bare}' introduces a cycle via '{rk}'"
                            )));
                        }
                        if visited.insert(sb.to_string()) {
                            queue.push_back((sb.to_string(), depth + 1));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    // --- 8. policy:state_machine ---
    async fn validate_state_machines(&self) -> Result<(), CommitError> {
        for (nid, staged_opt) in &self.staged_nodes {
            let Some(node) = staged_opt.as_ref() else {
                continue;
            };
            let touched = self.ops.iter().any(|op| match op {
                CommitOp::PutNode { id: Some(id), .. } => id.trim() == nid,
                CommitOp::PatchNode { id, .. }
                | CommitOp::AddTags { id, .. }
                | CommitOp::RemoveTags { id, .. } => id.trim() == nid,
                CommitOp::PutEdge { src, dst, .. } | CommitOp::DeleteEdge { src, dst, .. } => {
                    bare_node_id(src) == nid || bare_node_id(&dst.as_str()) == nid
                }
                _ => false,
            });
            if !touched {
                continue;
            }
            let prev = self.prior_nodes.get(nid).and_then(Option::as_ref);
            for sm in &self.bundle.state_machines.machines {
                if node.has_tag(&sm.kind) {
                    self.check_state_machine(nid, prev, node, sm).await?;
                }
            }
        }
        for anon in &self.anon_nodes {
            for sm in &self.bundle.state_machines.machines {
                if anon.has_tag(&sm.kind) {
                    self.check_state_machine("", None, anon, sm).await?;
                }
            }
        }
        Ok(())
    }

    async fn check_state_machine(
        &self,
        nid: &str,
        prev: Option<&Node>,
        node: &Node,
        sm: &StateMachineRule,
    ) -> Result<(), CommitError> {
        let state_tags: Vec<&str> = node
            .tags
            .iter()
            .filter_map(|t| t.strip_prefix(sm.tag_prefix.as_str()))
            .collect();
        if sm.single_value && state_tags.len() > 1 {
            return Err(invalid(format!(
                "node '{nid}' has multiple '{}' tags",
                sm.tag_prefix
            )));
        }
        if !sm.allowed_values.is_empty() {
            for val in &state_tags {
                if !sm.allowed_values.iter().any(|a| a == val) {
                    return Err(invalid(format!(
                        "node '{nid}' has disallowed state '{}{val}'",
                        sm.tag_prefix
                    )));
                }
            }
        }
        for req in &sm.require_incoming_edges {
            if state_tags.iter().any(|v| *v == req.status) {
                self.check_require_incoming_edges(nid, node, req).await?;
            }
        }
        for blk in &sm.block_tags_while_open_edges {
            if blk.blocked_tags.iter().any(|t| node.has_tag(t)) {
                self.check_block_while_open_edges(nid, blk).await?;
            }
        }
        for rf in &sm.require_field_if_tag {
            self.check_require_field_if_tag(nid, prev, node, rf).await?;
        }
        for rl in &sm.require_linked_node_or_field {
            self.check_require_linked_node_or_field(nid, node, rl).await?;
        }
        Ok(())
    }

    async fn check_require_incoming_edges(
        &self,
        nid: &str,
        node: &Node,
        req: &RequireIncomingEdgesRule,
    ) -> Result<(), CommitError> {
        if !self.subj.is_store && req.bypass_roles.contains(&self.subj.role) {
            return Ok(());
        }
        if self.subj.is_store && req.bypass_roles.contains(&PolicyRole::Owner) {
            return Ok(());
        }
        if let Some(ref child_ek) = req.exempt_when_child_edge_kind {
            if self.has_live_incoming_child(nid, child_ek).await? {
                return Ok(());
            }
        }
        let edges = self.effective_edges(None, Some(nid)).await?;
        for bk in &req.blocking_edge_kinds {
            if edges.iter().any(|e| e.kind == *bk) {
                return Err(conflict(format!(
                    "node '{nid}' blocked by active '{bk}' edge"
                )));
            }
        }
        let required = req
            .count_field
            .as_deref()
            .and_then(|cf| node.body.get(cf).and_then(Value::as_u64))
            .map(|n| (n as usize).max(1))
            .unwrap_or(req.default_count.max(1));
        let mut sources = BTreeSet::new();
        for e in edges {
            if e.kind == req.edge_kind {
                let key = if req.collapse_by_controller {
                    owned_agent_controller(&e.src).unwrap_or(e.src)
                } else {
                    e.src
                };
                sources.insert(key);
            }
        }
        if sources.len() < required {
            return Err(conflict(format!(
                "node '{nid}' status '{}' requires {} '{}' edges (found {})",
                req.status,
                required,
                req.edge_kind,
                sources.len()
            )));
        }
        Ok(())
    }

    async fn check_block_while_open_edges(
        &self,
        nid: &str,
        blk: &BlockTagsWhileOpenEdgesRule,
    ) -> Result<(), CommitError> {
        if !self.subj.is_store && blk.bypass_roles.contains(&self.subj.role) {
            return Ok(());
        }
        if self.subj.is_store && blk.bypass_roles.contains(&PolicyRole::Owner) {
            return Ok(());
        }
        let mut linked_ids: Vec<String> = Vec::new();
        if !blk.edge_kinds.is_empty() {
            for e in self.effective_edges(Some(nid), None).await? {
                if blk.edge_kinds.contains(&e.kind) {
                    linked_ids.push(bare_node_id(&e.dst).to_string());
                }
            }
        }
        if !blk.reverse_edge_kinds.is_empty() {
            for e in self.effective_edges(None, Some(nid)).await? {
                if blk.reverse_edge_kinds.contains(&e.kind) {
                    linked_ids.push(bare_node_id(&e.src).to_string());
                }
            }
        }
        for lid in linked_ids {
            let target = if let Some(opt) = self.staged_nodes.get(&lid) {
                opt.clone()
            } else {
                read_node_state(self.sf, &lid).await?
            };
            let Some(tn) = target else {
                continue;
            };
            let tag_resolved = blk.resolved_tags.iter().any(|t| tn.has_tag(t));
            let body_resolved = !blk.resolved_body_fields.is_empty()
                && blk
                    .resolved_body_fields
                    .iter()
                    .all(|(k, v)| tn.body.get(k) == Some(v));
            if !tag_resolved && !body_resolved {
                return Err(conflict(format!(
                    "node '{nid}' cannot enter blocked status while linked node '{lid}' is still open"
                )));
            }
        }
        Ok(())
    }

    async fn check_require_field_if_tag(
        &self,
        nid: &str,
        _prev: Option<&Node>,
        node: &Node,
        rf: &RequireFieldIfTagRule,
    ) -> Result<(), CommitError> {
        let has_main = node.has_tag(&rf.tag);
        let has_sel = !rf.selector_tags.is_empty()
            && rf.selector_tags.iter().any(|t| node.has_tag(t))
            && rf
                .trigger_when_fields_present
                .iter()
                .any(|f| json_field_non_empty(node.body.get(f)));
        if !has_main && !has_sel {
            return Ok(());
        }
        if !self.subj.is_store && rf.bypass_roles.contains(&self.subj.role) {
            return Ok(());
        }
        if rf.exempt_tags.iter().any(|t| node.has_tag(t)) {
            return Ok(());
        }
        for (k, allowed) in &rf.exempt_field_values {
            if node
                .body
                .get(k)
                .and_then(Value::as_str)
                .is_some_and(|v| allowed.iter().any(|a| a.eq_ignore_ascii_case(v)))
            {
                return Ok(());
            }
        }
        if rf
            .exempt_bool_false_field
            .as_deref()
            .is_some_and(|f| node.body.get(f).and_then(Value::as_bool) == Some(false))
        {
            return Ok(());
        }
        if let Some(ref child_ek) = rf.exempt_when_child_edge_kind {
            if self.has_live_incoming_child(nid, child_ek).await? {
                return Ok(());
            }
        }
        if !rf.required_fields_any.is_empty()
            && !rf
                .required_fields_any
                .iter()
                .any(|f| json_field_non_empty(node.body.get(f)))
        {
            return Err(invalid(format!(
                "node '{nid}' with '{}' requires one of fields {:?}",
                rf.tag, rf.required_fields_any
            )));
        }
        if !rf.required_tags_any_prefix.is_empty()
            && !rf
                .required_tags_any_prefix
                .iter()
                .any(|p| node.tags.iter().any(|t| t.starts_with(p.as_str())))
        {
            return Err(invalid(format!(
                "node '{nid}' with '{}' requires a tag matching {:?}",
                rf.tag, rf.required_tags_any_prefix
            )));
        }
        for f in &rf.positive_int_fields {
            if node.body.get(f).and_then(Value::as_i64).is_none_or(|n| n <= 0) {
                return Err(invalid(format!(
                    "node '{nid}' with '{}' requires positive integer '{f}'",
                    rf.tag
                )));
            }
        }
        for f in &rf.require_true_fields {
            if node.body.get(f).and_then(Value::as_bool) != Some(true) {
                return Err(invalid(format!(
                    "node '{nid}' with '{}' requires '{f}=true'",
                    rf.tag
                )));
            }
        }
        Ok(())
    }

    async fn check_require_linked_node_or_field(
        &self,
        nid: &str,
        node: &Node,
        rl: &RequireLinkedNodeOrFieldRule,
    ) -> Result<(), CommitError> {
        if !node.has_tag(&rl.tag) {
            return Ok(());
        }
        if !rl.trigger_fields_any.is_empty()
            && !rl
                .trigger_fields_any
                .iter()
                .any(|f| json_field_non_empty(node.body.get(f)))
        {
            return Ok(());
        }
        if !self.subj.is_store && rl.bypass_roles.contains(&self.subj.role) {
            return Ok(());
        }
        if rl.exempt_tags.iter().any(|t| node.has_tag(t)) {
            return Ok(());
        }
        for (k, allowed) in &rl.exempt_field_values {
            if node
                .body
                .get(k)
                .and_then(Value::as_str)
                .is_some_and(|v| allowed.iter().any(|a| a.eq_ignore_ascii_case(v)))
            {
                return Ok(());
            }
        }
        if let Some(ref child_ek) = rl.exempt_when_child_edge_kind {
            if self.has_live_incoming_child(nid, child_ek).await? {
                return Ok(());
            }
        }
        if rl
            .required_fields_any
            .iter()
            .any(|f| json_field_non_empty(node.body.get(f)))
        {
            return Ok(());
        }
        if let Some(ref ek) = rl.linked_edge_kind {
            let mut linked_ids: Vec<String> = Vec::new();
            for e in self.effective_edges(Some(nid), None).await? {
                if e.kind == *ek {
                    linked_ids.push(bare_node_id(&e.dst).to_string());
                }
            }
            for e in self.effective_edges(None, Some(nid)).await? {
                if e.kind == *ek {
                    linked_ids.push(bare_node_id(&e.src).to_string());
                }
            }
            for lid in linked_ids {
                let target = if let Some(opt) = self.staged_nodes.get(&lid) {
                    opt.clone()
                } else {
                    read_node_state(self.sf, &lid).await?
                };
                if let Some(tn) = target {
                    let kind_ok = rl
                        .linked_node_kind
                        .as_deref()
                        .is_none_or(|k| tn.has_tag(k));
                    let field_ok = rl
                        .linked_match_field
                        .as_deref()
                        .is_none_or(|f| json_field_non_empty(tn.body.get(f)));
                    if kind_ok && field_ok {
                        return Ok(());
                    }
                }
            }
        }
        Err(invalid(format!(
            "node '{nid}' with '{}' requires field {:?} or linked node",
            rl.tag, rl.required_fields_any
        )))
    }

    async fn effective_edges(
        &self,
        src: Option<&str>,
        dst: Option<&str>,
    ) -> Result<Vec<Edge>, CommitError> {
        if src.is_some_and(|s| bare_node_id(s).is_empty())
            || dst.is_some_and(|d| bare_node_id(d).is_empty())
        {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for e in read_edges_state(self.sf, src, dst, None).await? {
            if !self
                .deleted_edges
                .iter()
                .any(|(s, d, k)| s == &e.src && d.as_str() == e.dst && k == &e.kind)
            {
                out.push(e);
            }
        }
        for (s, d, k) in &self.added_edges {
            let ds = d.as_str();
            let src_ok = src.is_none_or(|want| bare_node_id(want) == bare_node_id(s));
            let dst_ok = dst.is_none_or(|want| edge_dst_query(want) == ds);
            if src_ok && dst_ok && !out.iter().any(|e| &e.src == s && e.dst == ds && &e.kind == k)
            {
                out.push(Edge {
                    src: s.clone(),
                    dst: ds,
                    kind: k.clone(),
                    created_at: self.ctx.server_now_ms,
                });
            }
        }
        Ok(out)
    }

    async fn has_live_incoming_child(&self, nid: &str, child_ek: &str) -> Result<bool, CommitError> {
        let (want_kind, target) = (child_ek.trim(), bare_node_id(nid).trim());
        if want_kind.is_empty() || target.is_empty() {
            return Ok(false);
        }
        for e in self.effective_edges(None, Some(nid)).await? {
            let src = bare_node_id(&e.src).trim();
            if !e.kind.trim().eq_ignore_ascii_case(want_kind) || src.is_empty() || src == target {
                continue;
            }
            let live = match self.staged_nodes.get(src) {
                Some(opt) => opt.as_ref().is_some_and(|n| !n.deleted),
                None => read_node_state(self.sf, src).await?.is_some(),
            };
            if live {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

// ---------------------------------------------------------------------------
// Generic pure helper predicates
// ---------------------------------------------------------------------------

fn sql_val_as_str(v: &SqlVal) -> Option<&str> {
    match v {
        SqlVal::Text(s) => Some(s.as_str()),
        _ => None,
    }
}

fn parse_role_col(
    raw: Option<Option<&str>>,
    required: bool,
    table: &str,
    rcol: &str,
) -> Result<Option<PolicyRole>, CommitError> {
    match raw {
        Some(Some(s)) => PolicyRole::parse(s).map(Some).map_err(invalid),
        Some(None) => Err(invalid(format!("column '{table}.{rcol}' must be a string"))),
        None if required => Err(invalid(format!("missing role column '{table}.{rcol}'"))),
        None => Ok(None),
    }
}

fn sql_val_eq_json(sql: &SqlVal, json_val: Option<&Value>) -> bool {
    match (sql, json_val) {
        (SqlVal::Null, None | Some(Value::Null)) => true,
        (SqlVal::Text(s), Some(Value::String(js))) => s == js,
        (SqlVal::Int(i), Some(Value::Number(n))) => n.as_i64() == Some(*i),
        (SqlVal::Bool(b), Some(Value::Bool(jb))) => b == jb,
        (SqlVal::Bool(b), Some(Value::Number(n))) => (n.as_i64().unwrap_or(0) != 0) == *b,
        (SqlVal::Json(v), Some(jv)) => v == jv,
        _ => false,
    }
}

fn json_field_non_empty(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(_)) => true,
    }
}
