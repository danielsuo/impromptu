//! Widget plugin bundle scaffolding (`imp ui init-widget`).

use impromptu_core::config::{default_config_path, write_file_atomic};
use impromptu_core::plugin::{is_reserved_core_table, is_valid_plugin_ident, validate_plugin_name};
use serde_json::json;
use std::path::{Path, PathBuf};

fn title_from_ident(ident: &str) -> String {
    ident
        .split(['-', '_'])
        .filter(|s| !s.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_widget_table_name(raw_table: Option<&str>) -> Result<Option<String>, String> {
    let Some(t) = raw_table.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if !is_valid_plugin_ident(t) {
        return Err(format!("invalid table name '{t}'"));
    }
    if is_reserved_core_table(t) {
        return Err(format!(
            "table '{t}' is a reserved core Store table; choose a plugin-owned table name"
        ));
    }
    Ok(Some(t.to_string()))
}

fn render_widget_manifest(name: &str, title: &str, table: Option<&str>) -> String {
    match table {
        Some(tbl) => format!(
            "name = \"{name}\"\n\
             version = \"0.1.0\"\n\
             rpc_version = 1\n\
             \n\
             [capabilities]\n\
             allow = [\"widgets\", \"tables\"]\n\
             tables_allow = [\"{tbl}\"]\n\
             \n\
             [[tables]]\n\
             name = \"{tbl}\"\n\
             primary_key = \"id\"\n\
             \n\
             [[tables.columns]]\n\
             name = \"id\"\n\
             type = \"text\"\n\
             \n\
             [[tables.columns]]\n\
             name = \"label\"\n\
             type = \"text\"\n\
             \n\
             [[tables.columns]]\n\
             name = \"value\"\n\
             type = \"text\"\n\
             \n\
             [[widgets]]\n\
             kind = \"{name}\"\n\
             title = \"{title}\"\n\
             mode = \"iframe\"\n\
             entry = \"assets/widget.html\"\n\
             subscribes = [\"store.table.{tbl}\"]\n\
             tables = [\"{tbl}\"]\n"
        ),
        None => format!(
            "name = \"{name}\"\n\
             version = \"0.1.0\"\n\
             rpc_version = 1\n\
             \n\
             [capabilities]\n\
             allow = [\"widgets\"]\n\
             \n\
             [[widgets]]\n\
             kind = \"{name}\"\n\
             title = \"{title}\"\n\
             mode = \"iframe\"\n\
             entry = \"assets/widget.html\"\n"
        ),
    }
}

fn render_widget_html(name: &str, title: &str, table: Option<&str>) -> Result<String, String> {
    let table_js = table.unwrap_or("");
    Ok(format!(
        "<!doctype html>\n\
<html lang=\"en\">\n\
<head>\n\
  <meta charset=\"utf-8\">\n\
  <style>\n\
    :root {{ color-scheme: light dark; }}\n\
    body {{\n\
      margin: 0;\n\
      padding: 12px;\n\
      font-family: var(--imp-font-sans, system-ui, sans-serif);\n\
      font-size: var(--imp-fs-sm, 13px);\n\
      color: var(--sd-fg, var(--fg));\n\
      background: var(--sd-bg, transparent);\n\
    }}\n\
    .card {{\n\
      background: var(--sd-card, var(--imp-surface-base, var(--surface)));\n\
      border: 1px solid var(--sd-bd, var(--bd));\n\
      border-radius: var(--imp-radius-md, 8px);\n\
      padding: 12px;\n\
    }}\n\
    .hdr {{\n\
      display: flex;\n\
      align-items: center;\n\
      justify-content: space-between;\n\
      gap: 8px;\n\
      margin-bottom: 8px;\n\
    }}\n\
    .title {{ font-weight: 600; margin: 0; }}\n\
    .pill {{\n\
      font-size: var(--imp-fs-xs, 12px);\n\
      padding: 2px 8px;\n\
      border-radius: var(--imp-radius-pill, 999px);\n\
      background: var(--sd-soft, var(--soft));\n\
      color: var(--sd-accent, var(--accent));\n\
      border: 1px solid var(--sd-bd, var(--bd));\n\
    }}\n\
    .meta {{ color: var(--sd-muted, var(--muted)); font-size: var(--imp-fs-xs, 12px); }}\n\
    .rows {{ list-style: none; margin: 8px 0 0; padding: 0; display: grid; gap: 6px; }}\n\
    .row {{\n\
      display: flex;\n\
      justify-content: space-between;\n\
      padding: 6px 8px;\n\
      border-radius: var(--imp-radius-sm, 6px);\n\
      background: var(--sd-soft, var(--soft));\n\
    }}\n\
    .btn {{\n\
      margin-top: 8px;\n\
      padding: 4px 10px;\n\
      border-radius: var(--imp-radius-sm, 6px);\n\
      border: 1px solid var(--sd-bd, var(--bd));\n\
      background: var(--sd-soft, var(--soft));\n\
      color: var(--sd-fg, var(--fg));\n\
      cursor: pointer;\n\
    }}\n\
  </style>\n\
</head>\n\
<body>\n\
  <section class=\"card\">\n\
    <div class=\"hdr\">\n\
      <h3 class=\"title\">{title}</h3>\n\
      <span id=\"theme-pill\" class=\"pill\">light</span>\n\
    </div>\n\
    <div id=\"status\" class=\"meta\">Waiting for widget bridge...</div>\n\
    <ul id=\"rows\" class=\"rows\"></ul>\n\
    <button id=\"ping-btn\" class=\"btn\" type=\"button\">Refresh</button>\n\
  </section>\n\
  <script>\n\
    (() => {{\n\
      const TABLE_NAME = {table_json};\n\
      const pillEl = document.getElementById('theme-pill');\n\
      const statusEl = document.getElementById('status');\n\
      const rowsEl = document.getElementById('rows');\n\
      const btnEl = document.getElementById('ping-btn');\n\
      const bridge = window.IMP_WIDGET;\n\
      if (!bridge) return;\n\
\n\
      const render = () => {{\n\
        const st = bridge.getState();\n\
        if (TABLE_NAME) {{\n\
          const items = bridge.table(TABLE_NAME);\n\
          statusEl.textContent = TABLE_NAME + ': ' + items.length + ' row(s)';\n\
          rowsEl.textContent = '';\n\
          for (const row of items.slice(0, 20)) {{\n\
            const li = document.createElement('li');\n\
            li.className = 'row';\n\
            const k = document.createElement('span');\n\
            k.textContent = String((row && (row.label || row.id)) || 'item');\n\
            const v = document.createElement('span');\n\
            v.textContent = String((row && row.value) || '');\n\
            li.appendChild(k);\n\
            li.appendChild(v);\n\
            rowsEl.appendChild(li);\n\
          }}\n\
        }} else {{\n\
          const count = Number(st.ticks || 0);\n\
          statusEl.textContent = 'Widget ready (ticks: ' + count + ')';\n\
        }}\n\
      }};\n\
\n\
      bridge.onTheme((theme) => {{\n\
        if (pillEl) pillEl.textContent = theme;\n\
      }});\n\
      bridge.onUpdate(() => render());\n\
      if (btnEl) {{\n\
        btnEl.addEventListener('click', () => {{\n\
          const next = Number(bridge.getState().ticks || 0) + 1;\n\
          bridge.setState({{ ticks: next }});\n\
          bridge.emit('widget.tick', {{ widget: {name_json}, ticks: next }});\n\
          render();\n\
        }});\n\
      }}\n\
      render();\n\
    }})();\n\
  </script>\n\
</body>\n\
</html>\n",
        table_json = serde_json::to_string(table_js).map_err(|e| e.to_string())?,
        name_json = serde_json::to_string(name).map_err(|e| e.to_string())?,
    ))
}

pub(super) fn default_user_ui_dir() -> PathBuf {
    default_config_path()
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join("ui")
}

fn render_v2_widget_json(name: &str, title: &str, mode: &str, table: Option<&str>) -> Result<String, String> {
    let kind = format!("user.{}", name.to_ascii_lowercase());
    let caps = match table {
        Some(tbl) => json!({ "capabilities": ["ui.read", "state.read"], "reads": [format!("local.{name}"), format!("remote.{tbl}")] }),
        None => json!({ "capabilities": ["ui.read", "state.read"], "reads": [format!("local.{name}")] }),
    };
    let doc = if mode == "spec" {
        json!({
            "schemaVersion": 1,
            "kind": kind,
            "title": title,
            "trust": "sandboxed",
            "mode": "spec",
            "capabilities": caps,
            "spec": {
                "schemaVersion": 1,
                "id": kind,
                "title": title,
                "root": { "id": name, "tag": "imp-card", "props": { "title": title }, "children": [] }
            }
        })
    } else {
        json!({
            "schemaVersion": 1,
            "kind": kind,
            "title": title,
            "trust": "sandboxed",
            "mode": "frame",
            "entry": "assets/widget.html",
            "capabilities": caps
        })
    };
    serde_json::to_string_pretty(&doc).map(|s| format!("{s}\n")).map_err(|e| e.to_string())
}

pub(super) fn cmd_init_widget(
    raw_name: &str,
    dir: Option<&Path>,
    raw_table: Option<&str>,
    raw_mode: Option<&str>,
    force: bool,
) -> Result<(), String> {
    if raw_name.contains('/') || raw_name.contains('\\') || raw_name.contains("..")
        || super::drive::is_proto_key(raw_name.trim())
    {
        return Err(format!("[E_INVALID_NAME] invalid widget name '{raw_name}'"));
    }
    let name = validate_plugin_name(raw_name)?;
    if !name.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) {
        return Err(format!("[E_INVALID_NAME] widget name '{name}' must start with an ASCII letter"));
    }
    let mode = match raw_mode.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("frame") {
        "frame" | "iframe" => "frame",
        "spec" => "spec",
        other => return Err(format!("[E_INVALID_ARGS] unsupported --mode '{other}' (expected 'frame' or 'spec')")),
    };
    let table = parse_widget_table_name(raw_table)?;
    let root = dir.map(Path::to_path_buf).unwrap_or_else(|| default_user_ui_dir().join("widgets").join(&name));
    if std::fs::symlink_metadata(&root).is_ok_and(|m| m.file_type().is_symlink())
        || std::fs::symlink_metadata(root.join("assets")).is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err(format!("[E_PATH_TRAVERSAL] refusing symlink target directory: {}", root.display()));
    }
    let widget_json_path = root.join("widget.json");
    let manifest_path = root.join("plugin.toml");
    let html_path = root.join("assets").join("widget.html");
    if !force {
        for p in [&widget_json_path, &manifest_path, &html_path] {
            if std::fs::symlink_metadata(p).is_ok() {
                return Err(format!(
                    "[E_ALREADY_EXISTS] widget file already exists (pass --force to overwrite): {}",
                    p.display()
                ));
            }
        }
    }
    let title = title_from_ident(&name);
    let widget_json = render_v2_widget_json(&name, &title, mode, table.as_deref())?;
    if mode == "spec" {
        std::fs::create_dir_all(&root)
            .map_err(|e| format!("failed to create widget directory {}: {e}", root.display()))?;
        write_file_atomic(&widget_json_path, widget_json.as_bytes())?;
    } else {
        std::fs::create_dir_all(root.join("assets"))
            .map_err(|e| format!("failed to create widget directory {}: {e}", root.display()))?;
        let manifest = render_widget_manifest(&name, &title, table.as_deref());
        let html = render_widget_html(&name, &title, table.as_deref())?;
        write_file_atomic(&widget_json_path, widget_json.as_bytes())?;
        write_file_atomic(&manifest_path, manifest.as_bytes())?;
        write_file_atomic(&html_path, html.as_bytes())?;
    }
    println!("Initialized sandboxed widget '{name}' ({mode}) in {}", root.display());
    println!("Next: imp ui check {}", root.display());
    Ok(())
}
