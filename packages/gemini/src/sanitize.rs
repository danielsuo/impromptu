//! Cross-model thought-signature sanitization and canonical provider model ID helpers.

use impromptu_core::agent::Message;

/// Standard base64 encoding of the Gemini `skip_thought_signature_validator` `bytes` sentinel
/// used on cross-model `functionCall` parts whose original producer signature cannot be verified
/// by a different target model.
pub const SKIP_THOUGHT_SIGNATURE_VALIDATOR_B64: &str =
    "c2tpcF90aG91Z2h0X3NpZ25hdHVyZV92YWxpZGF0b3I=";

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &s[prefix.len()..])
}

/// Strips standard REST resource path prefixes (`projects/*/locations/*/publishers/*/models/`,
/// `projects/*/locations/*/models/`, `publishers/*/models/`, `models/`) down to the bare model id.
fn strip_model_resource_prefix(raw: &str) -> &str {
    let mut s = raw.trim().trim_start_matches('/');
    if let Some(rest) = strip_prefix_ci(s, "projects/") {
        if let Some((_, after_proj)) = rest.split_once('/') {
            if let Some(loc_rest) = strip_prefix_ci(after_proj, "locations/") {
                if let Some((_, after_loc)) = loc_rest.split_once('/') {
                    s = after_loc.trim();
                }
            }
        }
    }
    if let Some(rest) = strip_prefix_ci(s, "publishers/") {
        if let Some((_, after_pub)) = rest.split_once('/') {
            if let Some(after_models) = strip_prefix_ci(after_pub, "models/") {
                return after_models.trim();
            }
        }
    }
    if let Some(after_models) = strip_prefix_ci(s, "models/") {
        return after_models.trim();
    }
    s
}

fn is_resource_path(s: &str) -> bool {
    let s = s.trim_start_matches('/');
    strip_prefix_ci(s, "models/").is_some()
        || strip_prefix_ci(s, "publishers/").is_some()
        || strip_prefix_ci(s, "projects/").is_some()
}

fn is_env_qualifier(s: &str) -> bool {
    matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "prod"
            | "production"
            | "staging"
            | "stage"
            | "daily"
            | "dev"
            | "canary"
            | "preprod"
            | "sandbox"
    )
}

fn normalize_env_tag(env: Option<&str>) -> Option<&str> {
    let e = env.map(str::trim).filter(|s| !s.is_empty())?;
    (!e.eq_ignore_ascii_case("prod") && !e.eq_ignore_ascii_case("production")).then_some(e)
}

fn split_trailing_env_tag(slug: &str) -> (&str, Option<&str>) {
    if let Some((base, suffix)) = slug.rsplit_once('@') {
        let base = base.trim();
        let suffix = suffix.trim();
        if !base.is_empty() && is_env_qualifier(suffix) {
            return (base, Some(suffix));
        }
    }
    (slug, None)
}

fn normalize_slug_under_scheme<'a>(
    raw: &'a str,
    scheme: &str,
    env: &mut Option<&'a str>,
) -> &'a str {
    let mut s = raw.trim();
    loop {
        if let Some(rest) = strip_prefix_ci(s, scheme) {
            if let Some(after_colon) = rest.strip_prefix(':') {
                let after_colon = after_colon.trim();
                if let Some((maybe_env, after_slash)) = after_colon.split_once('/') {
                    let me = maybe_env.trim();
                    if is_env_qualifier(me) && !me.eq_ignore_ascii_case(scheme) {
                        if env.is_none() {
                            *env = Some(me);
                        }
                        s = after_slash.trim();
                        continue;
                    }
                }
                s = after_colon;
                continue;
            }
            if let Some(after_slash) = rest.strip_prefix('/') {
                s = after_slash.trim();
                continue;
            }
        }
        let stripped = strip_model_resource_prefix(s);
        if stripped.len() != s.len() {
            s = stripped;
            continue;
        }
        break;
    }
    let (base, trailing_env) = split_trailing_env_tag(s);
    if env.is_none() {
        *env = trailing_env;
    }
    base
}

fn split_model_domain(raw: &str) -> (Option<&str>, Option<&str>, &str) {
    let t = raw.trim();
    if t.is_empty() {
        return (None, None, "");
    }
    if is_resource_path(t) {
        let (slug, env) = split_trailing_env_tag(strip_model_resource_prefix(t));
        return (None, normalize_env_tag(env), slug);
    }
    let colon = t.find(':');
    let slash = t.find('/');
    if let (Some(c), Some(sl)) = (colon, slash) {
        if c < sl {
            let scheme = t[..c].trim();
            let after_colon = t[c + 1..].trim();
            let mid = t[c + 1..sl].trim();
            let mut env =
                (is_env_qualifier(mid) && !mid.eq_ignore_ascii_case(scheme)).then_some(mid);
            let rest = if env.is_some() { &t[sl + 1..] } else { after_colon };
            let slug = normalize_slug_under_scheme(rest, scheme, &mut env);
            return ((!scheme.is_empty()).then_some(scheme), normalize_env_tag(env), slug);
        }
    }
    if let Some(idx) = t.find([':', '/']) {
        let scheme = t[..idx].trim();
        let mut env = None;
        let slug = normalize_slug_under_scheme(&t[idx + 1..], scheme, &mut env);
        return ((!scheme.is_empty()).then_some(scheme), normalize_env_tag(env), slug);
    }
    let (slug, env) = split_trailing_env_tag(t);
    (None, normalize_env_tag(env), slug)
}

/// Formats a canonical `<provider>/<slug>` (or `<provider>:<env>/<slug>` for non-default
/// environments) identifier, stripping redundant `<provider>:`/`<provider>/` and REST `models/` /
/// `publishers/*/models/` resource prefixes.
pub fn canonical_provider_model_id(
    provider: &str,
    env: Option<&str>,
    raw_model: &str,
) -> Option<String> {
    let prov = provider.trim().to_ascii_lowercase();
    if prov.is_empty() {
        return None;
    }
    let mut resolved_env = env;
    let slug = normalize_slug_under_scheme(raw_model, &prov, &mut resolved_env);
    if slug.is_empty() {
        return None;
    }
    match normalize_env_tag(resolved_env) {
        Some(e) => Some(format!("{prov}:{}/{slug}", e.to_ascii_lowercase())),
        None => Some(format!("{prov}/{slug}")),
    }
}

/// Returns `true` when `producer_model` and `target_model` share the same provider, deployment
/// environment (treating omitted and `prod` as equivalent while keeping non-default environments
/// distinct), and model slug (normalizing redundant provider and REST `models/` /
/// `publishers/*/models/` prefixes). Scheme comparison is fail-closed when only one side carries a
/// provider prefix so cross-provider turns never appear same-model.
pub fn models_share_signature_domain(producer_model: &str, target_model: &str) -> bool {
    let (ps, pe, pm) = split_model_domain(producer_model);
    let (ts, te, tm) = split_model_domain(target_model);
    if pm.is_empty() || tm.is_empty() || !pm.eq_ignore_ascii_case(tm) {
        return false;
    }
    let env_ok = match (pe, te) {
        (None, None) => true,
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => false,
    };
    if !env_ok {
        return false;
    }
    match (ps, ts) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        (None, None) => true,
        (Some(_), None) | (None, Some(_)) => false,
    }
}

/// Returns `true` when `msg` is an assistant/model turn stamped with a producer `model` that
/// differs from `target_model`. Messages with `model == None` return `false`.
pub fn message_is_cross_model(msg: &Message, target_model: &str) -> bool {
    let target = target_model.trim();
    if target.is_empty() || !matches!(msg.role.as_str(), "model" | "assistant") {
        return false;
    }
    msg.model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some_and(|m| !models_share_signature_domain(m, target))
}

/// Rewrites a copy of `msg` when crossing models to `target_model`, stripping foreign non-tool
/// thought signatures and replacing foreign tool-call signatures with
/// [`SKIP_THOUGHT_SIGNATURE_VALIDATOR_B64`] (or `None` when `use_fc_skip_sentinel` is `false`).
pub fn sanitize_cross_model_message(
    msg: &Message,
    target_model: &str,
    use_fc_skip_sentinel: bool,
) -> (Message, bool) {
    if !message_is_cross_model(msg, target_model) {
        return (msg.clone(), false);
    }
    let mut out = msg.clone();
    out.signature = None;
    for (idx, call) in out.calls.iter_mut().enumerate() {
        if use_fc_skip_sentinel {
            if call.signature.is_some() || idx == 0 {
                call.signature = Some(SKIP_THOUGHT_SIGNATURE_VALIDATOR_B64.to_string());
            }
        } else {
            call.signature = None;
        }
    }
    (out, true)
}
