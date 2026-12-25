//! Lowering for composite `imp.view@1` atoms (`section`, `tabs`, `action_bar`)
//! and source-bound `text` atoms into existing `@imp/components` `UiNode`s.

use super::{
    build_ref_expr, door_class_to_ts, normalize_button_variant, normalize_callout_tone,
    normalize_confirm_tone, normalize_tone, validated_rel_path, ActionBinding, ArgContext,
    Compiler, DoorClass, MountMode, TextVariant, TwoWayBinding, UiNode, ViewAtom,
    ViewCompileError, ViewCompileErrorCode,
};
use crate::surface_verify::SectionLayout;
use serde_json::json;

impl Compiler<'_> {
    pub(super) fn lower_text(&mut self, fb: &str, atom: &ViewAtom) -> Result<UiNode, ViewCompileError> {
        let ViewAtom::Text { id, variant, template, title, tone, source, value_path, .. } = atom else {
            unreachable!()
        };
        let nid = self.alloc_id(id.as_deref(), fb);
        let bound = match (source.as_deref(), value_path.as_deref()) {
            (Some(s), Some(vp)) => {
                let src = self.source_binding(s)?;
                let rel = validated_rel_path(vp)?;
                Some(build_ref_expr(&format!("{}.0.{rel}", src.ref_path()), None, Some(json!(template)))?)
            }
            _ => None,
        };
        if *variant == TextVariant::Banner {
            let mut c = UiNode::new(nid, "imp-callout");
            c.prop("tone", json!(normalize_callout_tone(tone.as_deref())));
            c.prop("text", bound.unwrap_or_else(|| json!(template)));
            if let Some(t) = title { c.prop("title", json!(t)); }
            return Ok(c);
        }
        let (vname, md) = match variant {
            TextVariant::Heading => ("heading", format!("## {template}")),
            TextVariant::Body => ("body", template.clone()),
            TextVariant::Muted => ("muted", template.clone()),
            TextVariant::Banner => unreachable!(),
        };
        let mut node = UiNode::new(nid, "imp-markdown");
        node.prop("variant", json!(vname));
        node.prop("markdown", bound.unwrap_or_else(|| json!(md)));
        if let Some(t) = title { node.prop("title", json!(t)); }
        if let Some(t) = tone { node.prop("tone", json!(normalize_tone(t))); }
        Ok(node)
    }

    pub(super) fn lower_section(&mut self, fb: &str, atom: &ViewAtom) -> Result<UiNode, ViewCompileError> {
        let ViewAtom::Section { id, title, open, layout, columns, atoms, .. } = atom else {
            unreachable!()
        };
        let nid = self.alloc_id(id.as_deref(), fb);
        let use_grid = *layout == SectionLayout::Grid && self.mode != MountMode::Inline;
        let mut body = UiNode::new(
            self.alloc_id(None, &format!("{nid}-body")),
            if use_grid { "imp-grid" } else { "imp-stack" },
        );
        body.prop("gap", json!("2"));
        if use_grid {
            if let Some(cols) = columns {
                body.prop("columns", json!(cols));
            } else {
                body.prop("min-col-width", json!("132px"));
            }
        } else {
            body.prop("direction", json!("column"));
        }
        let mut kids = Vec::with_capacity(atoms.len());
        for (ci, child) in atoms.iter().enumerate() {
            kids.push(self.lower_atom_with_fb(&format!("{nid}-{ci}"), child)?);
        }
        body.children = Some(kids);
        let mut sec = UiNode::new(nid, "imp-section");
        sec.prop("title", json!(title));
        if *open { sec.prop("open", json!(true)); }
        sec.prop("data-view-atom", json!("section"));
        sec.children = Some(vec![body]);
        Ok(sec)
    }

    pub(super) fn lower_tabs(&mut self, fb: &str, atom: &ViewAtom) -> Result<UiNode, ViewCompileError> {
        let ViewAtom::Tabs { id, param, default_tab, tabs, .. } = atom else {
            unreachable!()
        };
        let nid = self.alloc_id(id.as_deref(), fb);
        let first_id = tabs.first().map(|t| t.id.as_str()).ok_or_else(|| {
            ViewCompileError::with_node(ViewCompileErrorCode::InvalidDoc, &nid, "tabs requires at least 1 tab")
        })?;
        let has_tab = |cand: &str| tabs.iter().any(|t| t.id == cand);
        let param_val = param.as_deref().and_then(|p| self.params.get(p)).map(|f| f.default.as_str());
        let active = param_val
            .filter(|v| has_tab(v))
            .or_else(|| default_tab.as_deref().filter(|v| has_tab(v)))
            .unwrap_or(first_id)
            .to_string();
        if let Some(pm) = param.as_deref() {
            if let Some(entry) = self.params.get_mut(pm) {
                if !has_tab(&entry.default) {
                    entry.default = active.clone();
                }
            }
        }
        let tab_items: Vec<_> = tabs.iter().map(|t| json!({ "id": t.id, "label": t.label })).collect();
        let mut panels = Vec::with_capacity(tabs.len());
        for tab in tabs {
            let pid = self.alloc_id(None, &format!("{nid}-tab-{}", tab.id));
            let mut panel = UiNode::new(pid.clone(), "imp-stack");
            panel.prop("direction", json!("column"));
            panel.prop("gap", json!("2"));
            panel.prop("data-panel", json!(tab.id));
            panel.prop("data-label", json!(tab.label));
            let mut kids = Vec::with_capacity(tab.atoms.len());
            for (ci, child) in tab.atoms.iter().enumerate() {
                kids.push(self.lower_atom_with_fb(&format!("{pid}-{ci}"), child)?);
            }
            panel.children = Some(kids);
            panels.push(panel);
        }
        let mut node = UiNode::new(nid, "imp-tabs");
        node.prop("tabs", serde_json::Value::Array(tab_items));
        node.prop("value", json!(active));
        node.prop("data-view-atom", json!("tabs"));
        if let Some(pm) = param {
            if !self.tainted { self.caps.insert("ui.select".into()); }
            node.bind = Some(TwoWayBinding {
                scope: "param".into(),
                key: pm.clone(),
                default: Some(json!(active)),
                debounce_ms: None,
            });
        }
        node.children = Some(panels);
        Ok(node)
    }

    pub(super) fn lower_action_bar(&mut self, fb: &str, atom: &ViewAtom) -> Result<UiNode, ViewCompileError> {
        let ViewAtom::ActionBar { id, label, items, .. } = atom else {
            unreachable!()
        };
        let nid = self.alloc_id(id.as_deref(), fb);
        let mut buttons = Vec::with_capacity(items.len());
        for (ii, item) in items.iter().enumerate() {
            let bid = self.alloc_id(None, &format!("{nid}-act-{ii}"));
            let act = self.spec.actions.get(&item.action_id).cloned().ok_or_else(|| {
                ViewCompileError::with_node(
                    ViewCompileErrorCode::InvalidBinding,
                    &bid,
                    format!("unknown action '{}'", item.action_id),
                )
            })?;
            let text = item.label.as_deref().unwrap_or(&act.label);
            let mut btn = UiNode::new(bid.clone(), "imp-button");
            btn.prop("size", json!("sm"));
            btn.prop("label", json!(text));
            btn.prop("aria-label", json!(text));
            btn.prop("door", json!(door_class_to_ts(act.door)));
            btn.prop("data-action-id", json!(item.action_id));
            if let Some(ic) = &item.icon { btn.prop("icon", json!(ic)); }
            if act.door == DoorClass::OneWay {
                let cfm = item.confirm.as_ref().or(act.confirm.as_ref()).ok_or_else(|| {
                    ViewCompileError::with_node(
                        ViewCompileErrorCode::InvalidDoc,
                        &bid,
                        format!("one_way action '{}' requires confirm metadata", item.action_id),
                    )
                })?;
                let eff_tone = normalize_confirm_tone(
                    cfm.tone.as_deref().or_else(|| act.confirm.as_ref()?.tone.as_deref()),
                );
                btn.prop("tone", json!(eff_tone));
                btn.prop(
                    "variant",
                    json!(item
                        .variant
                        .as_deref()
                        .map(|v| normalize_button_variant(Some(v)))
                        .unwrap_or(if eff_tone == "danger" { "danger" } else { "secondary" })),
                );
                if let Some(cancel) = &cfm.cancel_label {
                    btn.prop("cancel-label", json!(cancel));
                }
                if self.tainted {
                    btn.prop("disabled", json!(true));
                } else {
                    let target_cmd = match self
                        .action_commands
                        .get(&item.action_id)
                        .filter(|_| act.confirm.as_ref() == Some(cfm))
                    {
                        Some(existing) => Some(existing.clone()),
                        None => {
                            let cid = self.alloc_cmd_id(&item.action_id, Some(&format!("ab_{bid}")));
                            self.build_command(&cid, &act, Some(cfm))?.map(|cmd| {
                                self.emitted_commands.insert(cmd.id.clone());
                                self.commands.push(cmd);
                                cid
                            })
                        }
                    };
                    if let Some(command) = target_cmd {
                        btn.on.insert(
                            "imp-action".into(),
                            ActionBinding { command, args: self.lower_arg_map(&item.args, ArgContext::Node)? },
                        );
                    } else {
                        btn.prop("disabled", json!(true));
                    }
                }
            } else {
                btn.prop("variant", json!(normalize_button_variant(item.variant.as_deref())));
                if let Some(command) = self.action_commands.get(&item.action_id).cloned() {
                    btn.on.insert(
                        "imp-action".into(),
                        ActionBinding { command, args: self.lower_arg_map(&item.args, ArgContext::Node)? },
                    );
                } else {
                    btn.prop("disabled", json!(true));
                }
            }
            buttons.push(btn);
        }
        let mut bar = UiNode::new(nid, "imp-stack");
        bar.prop("direction", json!("row"));
        bar.prop("gap", json!("2"));
        bar.prop("align", json!("center"));
        bar.prop("wrap", json!(true));
        bar.prop("role", json!("group"));
        bar.prop("data-view-atom", json!("action-bar"));
        bar.prop("aria-label", json!(label.as_deref().unwrap_or("Actions")));
        bar.children = Some(buttons);
        Ok(bar)
    }
}
