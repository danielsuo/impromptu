//! Composes `ui/tmux` layout engine + plugin-shipped widgets.

mod assets;
mod layouts;
mod sync;

pub(crate) use assets::*;
pub(crate) use layouts::*;
pub(crate) use sync::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models_widget::{MODELS_BRIDGE_JS, MODELS_BRIDGE_PARTS};
    use impromptu_tmux::{Event, TmuxCmd, TmuxEngine};
    use serde_json::{json, Value};
    use std::path::Path;

    #[test]
    fn components_bundle_exposes_emoji_catalog_and_rich_markdown() {
        let html = impromptu_index_html();
        assert!(html.contains("<meta name=\"mobile-web-app-capable\" content=\"yes\">"));
        assert!(html.contains("<meta name=\"apple-mobile-web-app-capable\" content=\"yes\">"));
        let bundle = combined_components_js(None);
        assert!(bundle.contains("CMP_EMOJI_CATALOG"));
        assert!(bundle.contains("cmpSearchEmojis"));
        assert!(bundle.contains("serializeRichToMarkdown"));
        assert!(bundle.contains("renderMarkdownToRichDom"));
        assert!(component_module_js(None, "emoji_data.js").is_some());
        assert!(component_module_js(None, "composer_rich.js").is_some());
    }

    #[test]
    fn default_layout_starts_on_channels_and_preset_scripts_override_cleanly() {
        let def_eng = TmuxEngine::from_script(DEFAULT_LAYOUT_TMUX).unwrap();
        let def_st = def_eng.state();
        let def_sess = &def_st.sessions[0];
        assert_eq!(def_sess.active_window.as_deref(), Some("w7"));
        let channels_win = def_sess.windows.iter().find(|w| w.id == "w7").unwrap();
        assert_eq!(channels_win.name, "Channels");
        assert_eq!(channels_win.active_pane, "p16");

        let imp_eng = TmuxEngine::from_script(&impromptu_project_layout_script()).unwrap();
        let imp_sess = &imp_eng.state().sessions[0];
        assert_eq!(imp_sess.active_window.as_deref(), Some("w3"));
        assert_eq!(
            imp_sess.windows.iter().find(|w| w.id == "w3").unwrap().active_pane,
            "p4"
        );

        let work_eng = TmuxEngine::from_script(&project_work_layout_script()).unwrap();
        let work_sess = &work_eng.state().sessions[0];
        assert_eq!(work_sess.active_window.as_deref(), Some("w4"));
        assert_eq!(
            work_sess.windows.iter().find(|w| w.id == "w4").unwrap().active_pane,
            "p9"
        );
    }

    #[test]
    fn layout_chrome_modes_default_pane_for_inspectors_and_preserve_spec_across_hooks() {
        let mut def_eng =
            build_impromptu_engine_from_script_with_store(DEFAULT_LAYOUT_TMUX, None).unwrap();
        let modes: Vec<(String, ChromeMode)> = def_eng.state().sessions[0]
            .windows
            .iter()
            .map(|w| (w.name.clone(), ChromeMode::resolve_window(w)))
            .collect();
        assert_eq!(
            modes,
            vec![
                ("Projects".into(), ChromeMode::Pane),
                ("Impromptu".into(), ChromeMode::Pane),
                ("Project Work".into(), ChromeMode::Pane),
                ("Agents".into(), ChromeMode::Window),
                ("Models".into(), ChromeMode::Window),
                ("Channels".into(), ChromeMode::None),
                ("Usage".into(), ChromeMode::Window),
            ]
        );

        for (preset, expected) in [
            (CHANNELS_LAYOUT_TMUX, ChromeMode::None),
            (AGENTS_LAYOUT_TMUX, ChromeMode::Window),
            (MODELS_LAYOUT_TMUX, ChromeMode::Window),
            (USAGE_LAYOUT_TMUX, ChromeMode::Window),
            (SETTINGS_LAYOUT_TMUX, ChromeMode::Window),
            (COMPONENTS_LAYOUT_TMUX, ChromeMode::Window),
        ] {
            let eng = build_impromptu_engine_from_script_with_store(preset, None).unwrap();
            let win = &eng.state().sessions[0].windows[0];
            assert_eq!(ChromeMode::resolve_window(win), expected);
        }

        // Verify Channels tonal surface cascade (canvas -> base -> high).
        let ch_eng = build_impromptu_engine_from_script_with_store(CHANNELS_LAYOUT_TMUX, None).unwrap();
        let ch_surfs: Vec<(&str, Option<&str>)> = ch_eng.state().sessions[0].windows[0]
            .root
            .panes()
            .into_iter()
            .map(|p| (p.kind.as_str(), p.spec.get("surface").and_then(Value::as_str)))
            .collect();
        assert_eq!(
            ch_surfs,
            vec![
                ("channels", Some("canvas")),
                ("channel-feed", Some("base")),
                ("thread", Some("high")),
            ]
        );

        // Verify pane.select merges selection keys without wiping declarative chrome/surface.
        def_eng
            .emit(Event::new("pane.select", json!({ "agent_id": "worker1", "project_id": "proj-1" })))
            .unwrap();
        let agents_win = def_eng.state().sessions[0]
            .windows
            .iter()
            .find(|w| w.name == "Agents")
            .unwrap();
        assert_eq!(ChromeMode::resolve_window(agents_win), ChromeMode::Window);
        for p in agents_win.root.panes() {
            assert_eq!(p.spec.get("chrome").and_then(Value::as_str), Some("window"));
            assert_eq!(p.spec.get("agent_id").and_then(Value::as_str), Some("worker1"));
            assert!(p.spec.get("surface").and_then(Value::as_str).is_some());
        }

        // Verify pane.split inherits non-'pane' chrome across bare and domain-spec splits,
        // preserves window-level resolve_window, and honors explicit per-pane overrides.
        let ag_detail_id = agents_win
            .root
            .panes()
            .iter()
            .find(|p| p.kind == "agent-detail")
            .unwrap()
            .id
            .clone();
        def_eng
            .run(TmuxCmd::SplitWindow {
                target: Some(ag_detail_id.clone()),
                dir: impromptu_tmux::SplitDir::Horizontal,
                ratio: None,
                pane_kind: Some("nodes".into()),
                pane_title: Some("Split".into()),
                pane_spec: None,
            })
            .unwrap();
        def_eng
            .run(TmuxCmd::SplitWindow {
                target: Some(ag_detail_id),
                dir: impromptu_tmux::SplitDir::Vertical,
                ratio: None,
                pane_kind: Some("conversation".into()),
                pane_title: Some("Thread".into()),
                pane_spec: Some(json!({ "agent_id": "worker1" })),
            })
            .unwrap();
        let agents_after = def_eng.state().sessions[0]
            .windows
            .iter()
            .find(|w| w.name == "Agents")
            .unwrap();
        assert_eq!(agents_after.root.panes().len(), 4);
        assert_eq!(ChromeMode::resolve_window(agents_after), ChromeMode::Window);
        let conv_split = agents_after
            .root
            .panes()
            .into_iter()
            .find(|p| p.kind == "conversation")
            .unwrap();
        assert_eq!(conv_split.spec.get("agent_id").and_then(Value::as_str), Some("worker1"));
        assert_eq!(conv_split.spec.get("chrome").and_then(Value::as_str), Some("window"));

        let ch_feed_id = def_eng.state().sessions[0]
            .windows
            .iter()
            .find(|w| w.name == "Channels")
            .unwrap()
            .root
            .panes()
            .iter()
            .find(|p| p.kind == "channel-feed")
            .unwrap()
            .id
            .clone();
        def_eng
            .run(TmuxCmd::SplitWindow {
                target: Some(ch_feed_id.clone()),
                dir: impromptu_tmux::SplitDir::Horizontal,
                ratio: None,
                pane_kind: Some("nodes".into()),
                pane_title: Some("Scratch".into()),
                pane_spec: None,
            })
            .unwrap();
        let ch_after = def_eng.state().sessions[0]
            .windows
            .iter()
            .find(|w| w.name == "Channels")
            .unwrap();
        assert_eq!(ch_after.root.panes().len(), 4);
        assert_eq!(ChromeMode::resolve_window(ch_after), ChromeMode::None);
        def_eng
            .run(TmuxCmd::SplitWindow {
                target: Some(ch_feed_id),
                dir: impromptu_tmux::SplitDir::Horizontal,
                ratio: None,
                pane_kind: Some("health".into()),
                pane_title: Some("Explicit Pane".into()),
                pane_spec: Some(json!({ "chrome": "pane" })),
            })
            .unwrap();
        let ch_override = def_eng.state().sessions[0]
            .windows
            .iter()
            .find(|w| w.name == "Channels")
            .unwrap();
        let explicit_p = ch_override
            .root
            .panes()
            .into_iter()
            .find(|p| p.kind == "health")
            .unwrap();
        assert_eq!(ChromeMode::resolve_pane(explicit_p, ch_override), ChromeMode::Pane);

        // Verify invalid chrome/surface specs fail closed.
        assert!(validate_pane_chrome_spec(&json!({ "chrome": "floating" })).is_err());
        assert!(validate_pane_chrome_spec(&json!({ "surface": "neon" })).is_err());
    }

    #[test]
    fn dedup_settings_windows_prunes_stale_and_split_duplicates() {
        let script = "\
new-session -n impromptu\n\
new-window -t s1 -n Settings -k skills -T Skills\n\
new-window -t s1 -n Settings -k settings -T Settings\n\
split-window -h -k skills -T Skills\n\
new-window -t s1 -n Settings -k settings -T Settings\n\
split-window -h -k skills -T Skills\n";
        let mut eng = build_impromptu_engine_from_script_with_store(script, None).unwrap();
        let wins: Vec<_> = eng.state().sessions[0].windows.iter().filter(|w| is_settings_window(w)).collect();
        assert_eq!(wins.len(), 1, "startup/restore must prune duplicate Settings windows");
        assert!(wins[0].root.panes().iter().any(|p| p.kind == "settings"), "must keep window with settings pane");
        let wid = wins[0].id.clone();
        eng.run(TmuxCmd::CloneWindow { source: wid.clone(), name: Some("Settings".into()), params: Default::default() }).unwrap();
        eng.run(TmuxCmd::NewWindow { session: None, name: Some("settings".into()), pane_kind: Some("settings".into()), pane_title: None, pane_spec: None }).unwrap();
        let after: Vec<_> = eng.state().sessions[0].windows.iter().filter(|w| is_settings_window(w)).collect();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].id, wid);
    }

    #[test]
    fn window_created_hook_prefers_window_with_settings_pane() {
        let script = "\
new-session -n impromptu\n\
new-window -t s1 -n Settings -k skills -T Skills\n";
        let mut eng = build_impromptu_engine_from_script_with_store(script, None).unwrap();
        let old_wid = eng.state().sessions[0]
            .windows
            .iter()
            .find(|w| is_settings_window(w))
            .expect("old settings window")
            .id
            .clone();
        eng.run(TmuxCmd::NewWindow {
            session: None,
            name: Some("Settings".into()),
            pane_kind: Some("settings".into()),
            pane_title: Some("Settings".into()),
            pane_spec: None,
        })
        .unwrap();
        let wins: Vec<_> = eng.state().sessions[0]
            .windows
            .iter()
            .filter(|w| is_settings_window(w))
            .collect();
        assert_eq!(wins.len(), 1, "must keep only 1 Settings window");
        assert_ne!(wins[0].id, old_wid, "must replace pane-less Settings window with new window");
        assert!(
            wins[0].root.panes().iter().any(|p| p.kind == "settings"),
            "kept window must contain settings pane"
        );
    }

    #[test]
    fn hot_reload_widgets_bundle_preserves_all_models_modules() {
        let tmp = tempfile::tempdir().unwrap();
        let ui_assets = tmp.path().join("ui/assets");
        let models_dist = ui_assets.join("dist");
        std::fs::create_dir_all(&models_dist).unwrap();
        for name in MODELS_BRIDGE_PARTS {
            std::fs::write(
                models_dist.join(name),
                format!("// Code generated by tsc from ui/assets/{name}\n"),
            )
            .unwrap();
        }
        let disk_bundle = combined_widgets_js(Some(&ui_assets), &[]);
        assert!(
            disk_bundle.contains("ui/assets/models_widget.js"),
            "hot-reload bundle dropped models_widget.js"
        );
        assert!(
            disk_bundle.contains("ui/assets/usage_quota_widget.js"),
            "hot-reload bundle dropped usage_quota_widget.js"
        );

        std::fs::remove_file(models_dist.join("usage_quota_widget.js")).unwrap();
        let partial_fallback = combined_widgets_js(Some(&ui_assets), &[]);
        assert!(
            partial_fallback.contains(MODELS_BRIDGE_JS),
            "incomplete on-disk models bridge dist must atomically fall back to embedded MODELS_BRIDGE_JS"
        );

        let real_ui_assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
        if real_ui_assets.join("dist/models_widget.js").is_file() {
            let embedded = combined_widgets_js(None, &[]);
            let live_disk = combined_widgets_js(Some(&real_ui_assets), &[]);
            let tsc_headers = |src: &str| -> Vec<String> {
                src.lines()
                    .filter(|l| l.starts_with("// Code generated by tsc from "))
                    .map(str::to_string)
                    .collect()
            };
            assert_eq!(tsc_headers(&live_disk), tsc_headers(&embedded));
        }
    }

    #[test]
    fn tmux_state_persister_deduplicates_unchanged_saves() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("persister_dedup.db");
        let store = impromptu_store::open_store_path(&db).unwrap();
        let eng = TmuxEngine::from_script(DEFAULT_LAYOUT_TMUX).unwrap();
        let (persister, _rx) = TmuxStatePersister::new();

        let seq0 = store.head_seq().unwrap();
        assert!(persister.save_if_changed(0, &store, eng.state()).unwrap());
        let seq1 = store.head_seq().unwrap();
        assert_eq!(seq1, seq0 + 1);

        // Identical state on same store generation must NOT commit again.
        assert!(!persister.save_if_changed(0, &store, eng.state()).unwrap());
        assert_eq!(store.head_seq().unwrap(), seq1);

        // Different store generation must commit once.
        assert!(persister.save_if_changed(1, &store, eng.state()).unwrap());
        assert_eq!(store.head_seq().unwrap(), seq1 + 1);

        // Mutated state on same generation must commit.
        let mut eng2 = eng;
        eng2.run(impromptu_tmux::TmuxCmd::SelectWindow { target: "w2".into() }).unwrap();
        assert!(persister.save_if_changed(1, &store, eng2.state()).unwrap());
        assert_eq!(store.head_seq().unwrap(), seq1 + 2);
    }
}
