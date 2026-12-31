#![no_main]

use std::time::Instant;

use impromptu_grok::discover::parse_models_response;
use impromptu_grok::wire::{
    extract_error_message, parse_chat_response, supports_implicit_reasoning_effort,
    SseStreamDecoder,
};
use impromptu_grok::{
    normalize_model_id, redact_grok_text, redact_grok_with_secret, validate_model_name,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let secret = concat!("xai-", "fuzz-sentinel-0123456789");

    // Exercise incremental SSE decoding with arbitrary chunk splits and invalid UTF-8.
    let split = data.first().map_or(0, |&b| (b as usize) % data.len().max(1));
    let mut noop = |_| {};
    let mut sink: &mut (dyn FnMut(_) + Send) = &mut noop;
    let mut dec = SseStreamDecoder::new("grok-4.7", Some(secret), Instant::now());
    let (head, tail) = data.split_at(split);
    match dec.feed_bytes(head, &mut sink).and_then(|()| dec.feed_bytes(tail, &mut sink)) {
        Ok(()) => {
            if let Err(err) = dec.finish(&mut sink) {
                assert!(!err.to_string().contains(secret));
            }
        }
        Err(err) => assert!(!err.to_string().contains(secret)),
    }

    // Exercise UTF-8 boundary parsers, model-ID validation, and secret redaction invariants.
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = normalize_model_id(text);
        let _ = supports_implicit_reasoning_effort(text);
        if let Ok(bare) = validate_model_name(text) {
            assert!(!bare.is_empty() && !bare.starts_with('-'));
            assert!(!bare.split('/').any(|seg| seg.is_empty() || seg == "." || seg == ".."));
        }
        let scrubbed = redact_grok_with_secret(text, Some(secret));
        assert!(!scrubbed.contains(secret));
        let _ = redact_grok_text(text);
        let err_msg = extract_error_message(text, Some(secret));
        assert!(!err_msg.contains(secret));
        if let Err(err) = parse_chat_response("grok-4.7", text, Some(secret)) {
            assert!(!err.to_string().contains(secret));
        }
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(text) {
            let _ = parse_models_response(&val);
        }
    }
});
