//! Models-owned UI widgets (`models`, `model-agents`, `usage-quota`).

pub(crate) const MODELS_BRIDGE_PARTS: &[&str] = &["models_widget.js", "usage_quota_widget.js"];

pub(crate) const MODELS_BRIDGE_JS: &str = concat!(
    include_str!("../assets/dist/models_widget.js"),
    "\n",
    include_str!("../assets/dist/usage_quota_widget.js"),
);

pub const MODELS_WIDGET_JS: &str = concat!(
    include_str!("../widgets/models/dist/obs_types.js"),
    "\n",
    include_str!("../widgets/models/dist/obs_styles.js"),
    "\n",
    include_str!("../widgets/models/dist/obs_data.js"),
    "\n",
    include_str!("../widgets/models/dist/obs_query.js"),
    "\n",
    include_str!("../widgets/models/dist/obs_sparkline.js"),
    "\n",
    include_str!("../widgets/models/dist/obs_advisor.js"),
    "\n",
    include_str!("../widgets/models/dist/obs_explorer.js"),
    "\n",
    include_str!("../widgets/models/dist/obs_detail.js"),
    "\n",
    include_str!("../widgets/models/dist/obs_widget.js"),
    "\n",
    include_str!("../assets/dist/models_widget.js"),
    "\n",
    include_str!("../assets/dist/usage_quota_widget.js"),
);
