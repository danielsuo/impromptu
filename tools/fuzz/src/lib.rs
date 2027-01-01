//! Shared boundary fuzz harnesses, deterministic PRNG mutator, and seed-corpus smoke runner.
//!
//! Every target in [`targets::TARGETS`] is exposed both as a `fuzz_targets/fuzz_<name>.rs` binary
//! (supporting `cargo fuzz run --fuzz-dir tools/fuzz --features libfuzzer <target>` as well as
//! standalone stable-Rust corpus replay) and as a deterministic `#[test]` that replays every
//! `corpus/fuzz_<name>/*.seed` file plus [`DEFAULT_SMOKE_MUTATIONS`] (1,000, overridable via
//! `IMP_FUZZ_MUTATIONS`) deterministic PRNG mutations.

pub mod targets;

use std::fmt::Write as _;
use std::fs;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};

/// Default number of deterministic PRNG mutations executed per target in smoke tests.
pub const DEFAULT_SMOKE_MUTATIONS: usize = 1_000;

/// Maximum mutated input length produced by the deterministic smoke mutator.
pub const MAX_MUTATED_BYTES: usize = 4_096;

/// Environment variable overriding the per-target smoke mutation count (e.g. CI escalation).
pub const ENV_FUZZ_MUTATIONS: &str = "IMP_FUZZ_MUTATIONS";

/// Deterministic SplitMix64 PRNG (zero external dependencies, reproducible across platforms).
#[derive(Debug, Clone)]
pub struct Rng {
    state: u64,
}

impl Rng {
    pub fn from_label(label: &str) -> Self {
        // FNV-1a 64-bit hash so each target gets a distinct, deterministic stream.
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in label.as_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        Self { state: h }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn next_usize(&mut self, upper: usize) -> usize {
        if upper <= 1 {
            return 0;
        }
        (self.next_u64() as usize) % upper
    }

    pub fn next_u8(&mut self) -> u8 {
        self.next_u64() as u8
    }
}

const INTERESTING_TOKENS: &[&[u8]] = &[
    b"\0",
    b"\xff",
    b"\r\n",
    b"\n\n",
    b"../",
    b"..\\",
    b"/etc/passwd",
    b"\xc3\xa9",         // valid 2-byte UTF-8
    b"\xf0\x9f\xa6\x80", // valid 4-byte UTF-8
    b"\xef\xbb\xbf",     // UTF-8 BOM
    b"\xc3",             // truncated 2-byte UTF-8
    b"\xf0\x9f",         // truncated 4-byte UTF-8
    b"\xed\xa0\x80",     // invalid UTF-8 surrogate
    b"[[[[[[[[",
    b"}}}}}}}}",
    b"\"\"\"\"",
    b"\\",
    b"```",
    b"---",
    b"-1",
    b"0",
    b"99999999999999999999",
    b"-9223372036854775808",
    b"NaN",
    b"Infinity",
    b"__proto__",
    b"javascript:alert(1)",
    b"file:///etc/hosts",
    b"http://169.254.169.254/",
    b"DROP TABLE nodes;",
    b"<script>",
    b"&#x10ffff;",
    b"%00%2e%2e",
];

/// Apply 1..=4 deterministic byte-level mutations to `base`, optionally splicing from `other`.
pub fn mutate(base: &[u8], other: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut buf = base[..base.len().min(MAX_MUTATED_BYTES)].to_vec();
    let ops = 1 + rng.next_usize(4);
    for _ in 0..ops {
        match rng.next_usize(9) {
            0 if !buf.is_empty() => {
                // Bit flip.
                let i = rng.next_usize(buf.len());
                buf[i] ^= 1u8 << rng.next_usize(8);
            }
            1 if !buf.is_empty() => {
                // Replace byte with arbitrary value.
                let i = rng.next_usize(buf.len());
                buf[i] = rng.next_u8();
            }
            2 if !buf.is_empty() => {
                // Delete a short span.
                let start = rng.next_usize(buf.len());
                let len = 1 + rng.next_usize((buf.len() - start).min(32));
                buf.drain(start..start + len);
            }
            3 => {
                // Insert an interesting boundary token.
                let tok = INTERESTING_TOKENS[rng.next_usize(INTERESTING_TOKENS.len())];
                let pos = rng.next_usize(buf.len() + 1);
                if buf.len() + tok.len() <= MAX_MUTATED_BYTES {
                    buf.splice(pos..pos, tok.iter().copied());
                }
            }
            4 if !buf.is_empty() => {
                // Truncate (exercises partial frames and mid-codepoint UTF-8 cuts).
                let new_len = rng.next_usize(buf.len());
                buf.truncate(new_len);
            }
            5 if !buf.is_empty() => {
                // Duplicate a slice.
                let start = rng.next_usize(buf.len());
                let len = 1 + rng.next_usize((buf.len() - start).min(64));
                let pos = rng.next_usize(buf.len() + 1);
                if buf.len() + len <= MAX_MUTATED_BYTES {
                    let chunk = buf[start..start + len].to_vec();
                    buf.splice(pos..pos, chunk);
                }
            }
            6 if !other.is_empty() => {
                // Cross-seed splice.
                let cut_a = rng.next_usize(buf.len() + 1);
                let cut_b = rng.next_usize(other.len());
                let take = (other.len() - cut_b).min(MAX_MUTATED_BYTES.saturating_sub(cut_a));
                buf.truncate(cut_a);
                buf.extend_from_slice(&other[cut_b..cut_b + take]);
            }
            7 => {
                // Insert random bytes.
                let len = 1 + rng.next_usize(16);
                let pos = rng.next_usize(buf.len() + 1);
                if buf.len() + len <= MAX_MUTATED_BYTES {
                    let extra: Vec<u8> = (0..len).map(|_| rng.next_u8()).collect();
                    buf.splice(pos..pos, extra);
                }
            }
            _ => {
                // Overwrite with an interesting token or empty out.
                if rng.next_usize(4) == 0 {
                    buf.clear();
                } else {
                    let tok = INTERESTING_TOKENS[rng.next_usize(INTERESTING_TOKENS.len())];
                    let pos = rng.next_usize(buf.len() + 1);
                    let end = (pos + tok.len()).min(buf.len());
                    if buf.len() - (end - pos) + tok.len() <= MAX_MUTATED_BYTES {
                        buf.splice(pos..end, tok.iter().copied());
                    }
                }
            }
        }
    }
    buf
}

/// Locate the `tools/fuzz/corpus` directory under Cargo (`CARGO_MANIFEST_DIR`) or test runfiles
/// (`TEST_SRCDIR`). Fails closed if not found.
pub fn find_corpus_root() -> Result<PathBuf, String> {
    if let Some(dir) = option_env!("CARGO_MANIFEST_DIR") {
        let p = Path::new(dir).join("corpus");
        if p.is_dir() {
            return Ok(p);
        }
    }
    if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
        let mut stack = vec![(PathBuf::from(srcdir), 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            if depth > 10 {
                continue;
            }
            if dir.file_name().and_then(|s| s.to_str()) == Some("corpus")
                && dir.join("fuzz_core").is_dir()
            {
                return Ok(dir);
            }
            if let Ok(entries) = fs::read_dir(&dir) {
                for p in entries.flatten().map(|e| e.path()) {
                    if p.is_dir() {
                        stack.push((p, depth + 1));
                    }
                }
            }
        }
    }
    Err("tools/fuzz/corpus directory not found".to_string())
}

/// Load all seed files from `corpus_dir` in sorted filename order. Fails closed when the
/// directory is missing or contains zero files.
pub fn load_seed_corpus(corpus_dir: &Path) -> Result<Vec<(String, Vec<u8>)>, String> {
    let entries = fs::read_dir(corpus_dir)
        .map_err(|e| format!("failed to read corpus dir {}: {e}", corpus_dir.display()))?;
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| {
            format!(
                "failed to read entry in corpus dir {}: {e}",
                corpus_dir.display()
            )
        })?;
        let p = entry.path();
        if p.is_file() {
            paths.push(p);
        }
    }
    paths.sort();
    if paths.is_empty() {
        return Err(format!(
            "corpus dir {} contains zero seed files",
            corpus_dir.display()
        ));
    }
    let mut out = Vec::with_capacity(paths.len());
    for p in paths {
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let bytes = fs::read(&p).map_err(|e| format!("failed to read seed {}: {e}", p.display()))?;
        out.push((name, bytes));
    }
    Ok(out)
}

fn hex_preview(data: &[u8]) -> String {
    let mut s = String::with_capacity(data.len().min(256) * 2);
    for &b in data.iter().take(256) {
        let _ = write!(s, "{b:02x}");
    }
    if data.len() > 256 {
        s.push_str("...");
    }
    s
}

fn run_one(target: &str, label: &str, input: &[u8], f: fn(&[u8])) {
    if let Err(payload) = catch_unwind(AssertUnwindSafe(|| f(input))) {
        eprintln!(
            "[fuzz-crash] target={target} case={label} len={} hex={}",
            input.len(),
            hex_preview(input)
        );
        resume_unwind(payload);
    }
}

/// Resolve the configured smoke mutation count, failing closed on invalid `IMP_FUZZ_MUTATIONS`.
pub fn configured_mutation_count() -> usize {
    match std::env::var(ENV_FUZZ_MUTATIONS) {
        Err(std::env::VarError::NotPresent) => DEFAULT_SMOKE_MUTATIONS,
        Ok(raw) => {
            let trimmed = raw.trim();
            let n = trimmed
                .parse::<usize>()
                .unwrap_or_else(|e| panic!("invalid {ENV_FUZZ_MUTATIONS}={raw:?}: {e}"));
            assert!(n > 0, "{ENV_FUZZ_MUTATIONS} must be > 0");
            n
        }
        Err(e) => panic!("invalid {ENV_FUZZ_MUTATIONS}: {e}"),
    }
}

/// Execute `f` against every seed in `corpus/<target>/`, fixed degenerate inputs, and `mutations`
/// deterministic PRNG mutations. Returns total inputs executed.
pub fn run_target_smoke(target: &str, f: fn(&[u8]), mutations: usize) -> usize {
    let root = find_corpus_root().unwrap_or_else(|e| panic!("{e}"));
    let seeds = load_seed_corpus(&root.join(target)).unwrap_or_else(|e| panic!("{e}"));

    let mut count = 0usize;
    for (name, bytes) in &seeds {
        run_one(target, &format!("seed:{name}"), bytes, f);
        count += 1;
    }

    // Always exercise canonical degenerate byte inputs.
    const DEGENERATE: &[(&str, &[u8])] = &[
        ("empty", b""),
        ("nul", b"\0"),
        ("invalid_utf8", b"\xff\xfe\xf0\x9f\xc3"),
        ("multibyte", "é🦀\u{feff}\u{0}日本語".as_bytes()),
    ];
    for (name, bytes) in DEGENERATE {
        run_one(target, &format!("edge:{name}"), bytes, f);
        count += 1;
    }

    let mut rng = Rng::from_label(target);
    for i in 0..mutations {
        let base = &seeds[rng.next_usize(seeds.len())].1;
        let other = &seeds[rng.next_usize(seeds.len())].1;
        let mutated = mutate(base, other, &mut rng);
        run_one(target, &format!("mut:{i}"), &mutated, f);
        count += 1;
    }
    count
}

/// Standalone stable-Rust CLI entrypoint used by `fuzz_targets/fuzz_*.rs` when compiled without
/// `--features libfuzzer`. Replays explicit file/directory arguments, or runs the deterministic
/// corpus smoke suite when invoked with no arguments.
pub fn run_target_cli(target: &str, f: fn(&[u8])) {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        let n = run_target_smoke(target, f, configured_mutation_count());
        println!("{target}: ok ({n} inputs)");
        return;
    }
    let mut count = 0usize;
    for arg in args {
        let path = PathBuf::from(&arg);
        if path.is_dir() {
            let seeds = load_seed_corpus(&path).unwrap_or_else(|e| panic!("{e}"));
            for (name, bytes) in seeds {
                run_one(target, &format!("{arg}/{name}"), &bytes, f);
                count += 1;
            }
        } else {
            let bytes = fs::read(&path)
                .unwrap_or_else(|e| panic!("failed to read input {}: {e}", path.display()));
            run_one(target, &arg, &bytes, f);
            count += 1;
        }
    }
    println!("{target}: ok ({count} inputs)");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corpus_loader_fails_closed_on_missing_and_empty_dirs() {
        let tmp = tempfile::tempdir().expect("tempdir");
        assert!(load_seed_corpus(&tmp.path().join("missing")).is_err());
        let empty = tmp.path().join("empty");
        fs::create_dir_all(&empty).expect("mkdir empty");
        assert!(load_seed_corpus(&empty).is_err());
    }

    #[test]
    fn mutator_is_deterministic_and_bounded() {
        let mut a = Rng::from_label("determinism");
        let mut b = Rng::from_label("determinism");
        let seed = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}";
        for _ in 0..100 {
            let ma = mutate(seed, b"../\0\xff", &mut a);
            let mb = mutate(seed, b"../\0\xff", &mut b);
            assert_eq!(ma, mb);
            assert!(ma.len() <= MAX_MUTATED_BYTES);
        }
    }

    #[test]
    fn fuzz_impromptu_does_not_read_arbitrary_host_paths() {
        // Non-`{` inputs must never be passed directly to `parse_output_schema` as host paths
        // (which would read `/dev/zero` until OOM or block on a FIFO).
        targets::fuzz_impromptu(b"/dev/zero");
        targets::fuzz_impromptu(b"/etc/passwd");
        targets::fuzz_impromptu(b"  /dev/zero  \n");
    }

    #[test]
    fn fuzz_agents_does_not_read_arbitrary_host_paths() {
        targets::fuzz_agents(b"/dev/zero");
        targets::fuzz_agents(b"cat /dev/zero");
        targets::fuzz_agents(b"/etc/passwd");
        targets::fuzz_agents(b"touch /dev/zero\0/dev/zero");
    }

    #[test]
    fn all_registered_targets_have_unique_names_and_corpora() {
        let root = find_corpus_root().expect("corpus root");
        let mut names = std::collections::BTreeSet::new();
        let mut crates = std::collections::BTreeSet::new();
        for &(name, krate, _) in targets::TARGETS {
            assert!(names.insert(name), "duplicate target name: {name}");
            assert!(crates.insert(krate), "duplicate target crate: {krate}");
            let seeds = load_seed_corpus(&root.join(name)).expect("non-empty corpus");
            assert!(!seeds.is_empty());
        }
        assert_eq!(targets::TARGETS.len(), 30);
    }

    macro_rules! smoke_test {
        ($name:ident) => {
            #[test]
            fn $name() {
                let mutations = configured_mutation_count();
                let ran = run_target_smoke(stringify!($name), targets::$name, mutations);
                assert!(ran > mutations);
            }
        };
    }

    smoke_test!(fuzz_impromptu);
    smoke_test!(fuzz_acp);
    smoke_test!(fuzz_agents);
    smoke_test!(fuzz_claude);
    smoke_test!(fuzz_codemode);
    smoke_test!(fuzz_codex);
    smoke_test!(fuzz_computer);
    smoke_test!(fuzz_core);
    smoke_test!(fuzz_cos);
    smoke_test!(fuzz_eval);
    smoke_test!(fuzz_flywheel);
    smoke_test!(fuzz_gemini);
    smoke_test!(fuzz_github);
    smoke_test!(fuzz_grok);
    smoke_test!(fuzz_mcp);
    smoke_test!(fuzz_media);
    smoke_test!(fuzz_net);
    smoke_test!(fuzz_permissions);
    smoke_test!(fuzz_postgres_store);
    smoke_test!(fuzz_services);
    smoke_test!(fuzz_shell);
    smoke_test!(fuzz_skills);
    smoke_test!(fuzz_slack);
    smoke_test!(fuzz_speech2text);
    smoke_test!(fuzz_store);
    smoke_test!(fuzz_store_http);
    smoke_test!(fuzz_swarm);
    smoke_test!(fuzz_tape);
    smoke_test!(fuzz_ui);
    smoke_test!(fuzz_ui_manifest);
}
