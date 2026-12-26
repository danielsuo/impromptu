//! Peer- and window-level scoping filter for [`super::atspi::AtspiClient`].

use super::atspi::{
    build_parent_map, find_enclosing_frame_item, is_secondary_toplevel_role,
    is_toplevel_window_role, AtspiCacheItem, AtspiObjectRef, ROLE_APPLICATION, STATE_ACTIVE,
    STATE_DEFUNCT, STATE_FOCUSED,
};
use std::collections::{BTreeMap, BTreeSet};

/// Peer- and window-level scoping filter for [`super::atspi::AtspiClient`] queries.
pub trait AtspiFilter: Sync {
    /// Target process PID matched first via `GetConnectionUnixProcessID`.
    fn target_pid(&self) -> Option<u32> {
        None
    }
    /// Returns `true` if `name` is unconditionally denied (even on PID match).
    fn is_denied_app(&self, name: &str) -> bool;
    /// Fallback app-name match used only when `target_pid` is `None` or matches
    /// no live peer (e.g. PID-namespaced applications).
    fn allow_app_name(&self, name: &str) -> bool;
    /// When `true`, `snapshot_filtered` filters top-level window subtrees via
    /// [`Self::allow_window`] and [`Self::is_denied_window`].
    fn filter_windows(&self) -> bool {
        false
    }
    fn allow_window(&self, _title: Option<&str>) -> bool {
        true
    }
    /// Rejects nested dialogs/frames matching a denylist without enforcing
    /// `allow_window_titles` on benign in-window dialogs.
    fn is_denied_window(&self, _title: Option<&str>) -> bool {
        false
    }
    fn focused_window_only(&self) -> bool {
        false
    }
    fn focused_window_title(&self) -> Option<&str> {
        None
    }
}

fn opt_title(s: &str) -> Option<&str> {
    let trimmed = s.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

pub(super) fn filter_snapshot_windows(
    items: &[AtspiCacheItem],
    filter: &dyn AtspiFilter,
) -> Vec<AtspiCacheItem> {
    let by_ref: BTreeMap<&AtspiObjectRef, &AtspiCacheItem> =
        items.iter().map(|i| (&i.obj, i)).collect();
    let parent_map = build_parent_map(items, &by_ref);
    let mut enclosing: BTreeMap<&AtspiObjectRef, &AtspiObjectRef> = BTreeMap::new();
    let mut toplevels: Vec<&AtspiCacheItem> = Vec::new();
    let mut seen_top: BTreeSet<&AtspiObjectRef> = BTreeSet::new();
    let mut active_tops: BTreeSet<&AtspiObjectRef> = BTreeSet::new();
    for item in items {
        if let Some(frame) = find_enclosing_frame_item(&item.obj, &by_ref, &parent_map) {
            enclosing.insert(&item.obj, &frame.obj);
            if seen_top.insert(&frame.obj) {
                toplevels.push(frame);
            }
            if frame.has_state(STATE_ACTIVE)
                || (!item.has_state(STATE_DEFUNCT) && item.has_state(STATE_FOCUSED))
            {
                active_tops.insert(&frame.obj);
            }
        }
    }
    if toplevels.is_empty() {
        return if filter.allow_window(filter.focused_window_title()) {
            items.to_vec()
        } else {
            Vec::new()
        };
    }
    let allowed: Vec<&AtspiCacheItem> = toplevels
        .iter()
        .copied()
        .filter(|w| filter.allow_window(opt_title(&w.name)))
        .collect();
    let kept_tops: BTreeSet<&AtspiObjectRef> = if filter.focused_window_only() {
        let want = filter.focused_window_title().and_then(opt_title);
        let norm_eq = |a: &str, b: &str| a.split_whitespace().eq(b.split_whitespace());
        let active: Vec<_> = allowed
            .iter()
            .copied()
            .filter(|w| active_tops.contains(&w.obj))
            .collect();
        let chosen: Vec<&AtspiCacheItem> = if let Some(wt) = want {
            let act_t: Vec<_> = active
                .iter()
                .copied()
                .filter(|w| norm_eq(&w.name, wt))
                .collect();
            let by_t: Vec<_> = allowed
                .iter()
                .copied()
                .filter(|w| norm_eq(&w.name, wt))
                .collect();
            if !act_t.is_empty() {
                act_t.into_iter().take(1).collect()
            } else if by_t.len() == 1 {
                by_t
            } else if active.len() == 1 {
                active
            } else if toplevels.len() == 1 {
                allowed
            } else {
                Vec::new()
            }
        } else if !active.is_empty() {
            active.into_iter().take(1).collect()
        } else if toplevels.len() == 1 {
            allowed
        } else {
            Vec::new()
        };
        chosen.into_iter().map(|w| &w.obj).collect()
    } else {
        allowed.into_iter().map(|w| &w.obj).collect()
    };
    let mut dropped: BTreeSet<&AtspiObjectRef> = BTreeSet::new();
    let mut stack: Vec<&AtspiObjectRef> = Vec::new();
    for item in items {
        let is_win = is_toplevel_window_role(item.role) || is_secondary_toplevel_role(item.role);
        let deny = (seen_top.contains(&item.obj) && !kept_tops.contains(&item.obj))
            || (is_win && filter.is_denied_window(opt_title(&item.name)));
        if deny && dropped.insert(&item.obj) {
            stack.push(&item.obj);
        }
    }
    while let Some(cur) = stack.pop() {
        if let Some(&item) = by_ref.get(cur) {
            for ch in &item.children {
                if let Some((&k, _)) = by_ref.get_key_value(ch) {
                    if dropped.insert(k) {
                        stack.push(k);
                    }
                }
            }
        }
    }
    let has_dropped_ancestor = |obj: &AtspiObjectRef| {
        let mut cur = obj;
        for _ in 0..64 {
            if dropped.contains(cur) {
                return true;
            }
            let Some(&next) = parent_map.get(cur) else {
                break;
            };
            cur = next;
        }
        false
    };
    let kept_refs: BTreeSet<&AtspiObjectRef> = items
        .iter()
        .filter(|i| {
            i.role == ROLE_APPLICATION
                || (!has_dropped_ancestor(&i.obj)
                    && enclosing.get(&i.obj).is_some_and(|t| kept_tops.contains(t)))
        })
        .map(|i| &i.obj)
        .collect();
    items
        .iter()
        .filter(|i| kept_refs.contains(&i.obj))
        .map(|i| {
            let mut copy = i.clone();
            copy.children.retain(|ch| kept_refs.contains(ch));
            copy
        })
        .collect()
}
