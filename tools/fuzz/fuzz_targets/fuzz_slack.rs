#![cfg_attr(feature = "libfuzzer", no_main)]
// fuzz-crate: impromptu_slack

#[cfg(feature = "libfuzzer")]
libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    impromptu_fuzz::targets::fuzz_slack(data);
});

#[cfg(not(feature = "libfuzzer"))]
fn main() {
    impromptu_fuzz::run_target_cli("fuzz_slack", impromptu_fuzz::targets::fuzz_slack);
}
