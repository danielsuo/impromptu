//! Command Palette UI widget (`omni`) and `window.IMP_COMMANDS` composition.

use std::path::Path;

pub(crate) const COMMAND_PALETTE_JS: &str = concat!(
    include_str!("../assets/command_palette/dist/registry.js"),
    "\n",
    include_str!("../assets/command_palette/dist/builtin_commands.js"),
    "\n",
    include_str!("../assets/command_palette/dist/llm_fallback.js"),
    "\n",
    include_str!("../assets/command_palette/dist/palette.js"),
    "\n",
    include_str!("../assets/command_palette/dist/index.js"),
);

const COMMAND_PALETTE_PARTS: &[&str] = &[
    "registry.js",
    "builtin_commands.js",
    "llm_fallback.js",
    "palette.js",
    "index.js",
];

pub(crate) fn read_command_palette_js(fe: Option<&Path>) -> String {
    if let Some(dir) = fe {
        for base in [
            "command_palette/dist",
            "assets/command_palette/dist",
            "dist/command_palette",
            "command_palette",
        ] {
            let base_dir = dir.join(base);
            let mut combined = String::new();
            let mut complete = true;
            for part in COMMAND_PALETTE_PARTS {
                match std::fs::read_to_string(base_dir.join(part)) {
                    Ok(s) if !s.is_empty() => {
                        combined.push_str(&s);
                        combined.push('\n');
                    }
                    _ => {
                        complete = false;
                        break;
                    }
                }
            }
            if complete {
                return combined;
            }
        }
    }
    COMMAND_PALETTE_JS.to_string()
}
